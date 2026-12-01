//! The original session's published observation fence for retained native
//! callbacks. Only the session updates it after confirmed protocol evidence;
//! readers can end that same lifetime, never extend or replace it.
use super::streaming::NativeObservationFence;
use super::{Error, clock_synchronization, now, observation_deadline, observation_error};
use crate::media::clock::ClockRead;
use asupersync::{cx::Cx, types::CancelKind};
use fr_client::{
    authority::{ObservationResponder, observation::ConfirmedObservation},
    input::ClientInstant,
};
use fr_media::freshness::ClockCorrelation;
use fr_transport::quic::Disposition;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
};

/// Cancellation wakes this original, nonblocking native stop even when no
/// session/UI turn can run. It never calls back into the session or its locks.
struct StopSignal {
    fired: AtomicBool,
    fence: Arc<dyn NativeObservationFence>,
}
impl StopSignal {
    fn fire(&self) {
        if !self.fired.swap(true, Ordering::AcqRel) {
            self.fence.stop();
        }
    }
}
impl Wake for StopSignal {
    fn wake(self: Arc<Self>) {
        self.fire();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.fire();
    }
}
struct StopRegistration {
    signal: Arc<StopSignal>,
    // Retain the owned Cx::cancelled registration. It is polled once to register,
    // never scheduled as a new task, and dropped with this original lifetime.
    _cancellation: Mutex<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

/// Temporary loans for one serialized receive turn. The transport retains
/// unread/backpressured records; this helper owns no queue or replacement state.
pub(super) struct ObservationReceive<'a> {
    pub(super) cx: &'a Cx,
    pub(super) responder: &'a mut ObservationResponder,
    pub(super) response_nonce: &'a mut Option<u128>,
    pub(super) observation: &'a mut ConfirmedObservation,
    pub(super) lifetime: &'a ObservationLifetime,
    pub(super) startup_until: u64,
    pub(super) clock: Option<&'a ClockRead>,
    pub(super) heard_until: &'a mut u64,
}
impl ObservationReceive<'_> {
    fn correlation(&self) -> Result<Option<ClockCorrelation>, Error> {
        self.clock
            .map(ClockRead::correlation)
            .transpose()
            .map(Option::flatten)
            .map_err(clock_synchronization)
    }

    pub(super) fn check(&mut self) -> Result<(), Error> {
        self.lifetime.check()?;
        let clock = self.correlation()?;
        self.observation
            .check(clock, now(self.cx)?)
            .map_err(observation_error)?;
        self.lifetime.publish(observation_deadline(
            self.observation,
            self.responder,
            self.startup_until,
            *self.heard_until,
        ))
    }

    pub(super) fn challenge(
        &mut self,
        bytes: &[u8],
        nonce: u128,
        host_until: u64,
    ) -> Result<Disposition, Error> {
        let clock = self.correlation()?;
        let at = now(self.cx)?;
        match self.responder.accept(bytes, ClientInstant(at)) {
            Ok(()) => {
                self.observation
                    .challenge(nonce, host_until, clock, at)
                    .map_err(observation_error)?;
                *self.response_nonce = Some(nonce);
                *self.heard_until = at.checked_add(super::SILENCE_US).ok_or(Error::Clock)?;
                Ok(Disposition::Consumed)
            }
            Err(fr_client::authority::Error::Backpressure) => Ok(Disposition::Blocked),
            Err(error) => Err(Error::ClientRenewal(error)),
        }
    }
}

pub(super) struct ObservationLifetime {
    cx: Cx,
    until: AtomicU64,
    checked_at: AtomicU64,
    failure: AtomicU8,
    stop: OnceLock<StopRegistration>,
    publication: Mutex<()>,
}
impl ObservationLifetime {
    pub(super) fn new(cx: Cx, until: u64, at: u64) -> Self {
        Self {
            cx,
            until: AtomicU64::new(until),
            checked_at: AtomicU64::new(at),
            failure: AtomicU8::new(0),
            stop: OnceLock::new(),
            publication: Mutex::new(()),
        }
    }

    fn failure(&self) -> Option<Error> {
        match self.failure.load(Ordering::Acquire) {
            0 => None,
            1 => Some(Error::Clock),
            2 => Some(Error::Expired),
            _ => Some(Error::Closed),
        }
    }

    fn fail<T>(&self, error: Error) -> Result<T, Error> {
        let code = match error {
            Error::Clock => 1,
            Error::Expired => 2,
            _ => 3,
        };
        let _ = self
            .failure
            .compare_exchange(0, code, Ordering::AcqRel, Ordering::Acquire);
        if let Some(stop) = self.stop.get() {
            stop.signal.fire();
        }
        self.cx.cancel_fast(CancelKind::User);
        Err(self.failure().unwrap_or(error))
    }

    /// Sample the retained native clock at the final consumer boundary. This
    /// needs neither the session task nor a transport/mutex borrow to progress.
    pub(super) fn check(&self) -> Result<u64, Error> {
        self.bounds().map(|(current, _)| current)
    }

    /// The original sampled clock and confirmed exclusive deadline, never a
    /// relative timeout restarted at decode, enqueue, repaint or transport use.
    pub(super) fn bounds(&self) -> Result<(u64, u64), Error> {
        if self.cx.is_cancel_requested() {
            return self.fail(self.failure().unwrap_or(Error::Closed));
        }
        if let Some(error) = self.failure() {
            return Err(error);
        }
        // Read the owner's earlier sample before sampling this thread's clock;
        // concurrent readers do not write timestamps and cannot invent rollback
        // merely by being scheduled in the opposite order.
        let lower = self.checked_at.load(Ordering::Acquire);
        let current = match now(&self.cx) {
            Ok(current) => current,
            Err(error) => return self.fail(error),
        };
        if current < lower {
            return self.fail(Error::Clock);
        }
        // A session turn may narrow the bound while this callback is sampling
        // time. Read its published deadline afterwards, not a cached wider one.
        let until = self.until.load(Ordering::Acquire);
        if current >= until {
            return self.fail(Error::Expired);
        }
        if self.cx.is_cancel_requested() {
            return self.fail(self.failure().unwrap_or(Error::Closed));
        }
        self.failure().map_or(Ok((current, until)), Err)
    }

    fn project(&self, ceiling: u64) -> Result<(), Error> {
        if let Some(stop) = self.stop.get()
            && !stop.signal.fence.publish(&|| {
                self.bounds()
                    .ok()
                    .map(|(current, until)| (current, until.min(ceiling)))
            })
        {
            return self.fail(Error::Closed);
        }
        self.failure().map_or(Ok(()), Err)
    }

    pub(super) fn publish(&self, until: u64) -> Result<(), Error> {
        // Only the original session publishes. Serialize binding with it so a
        // concurrent native registration cannot miss a narrowed original bound.
        // Final readers and terminal cancellation never acquire this lock.
        let Ok(_publication) = self.publication.lock() else {
            return self.fail(Error::Closed);
        };
        let current = self.check()?;
        if current >= until {
            return self.fail(Error::Expired);
        }
        let previous = self.until.load(Ordering::Acquire);
        if until <= previous {
            // A native consumer must never retain a wider deadline than the
            // original publisher. Narrow its projection before publishing here.
            self.project(until)?;
        }
        self.checked_at.store(current, Ordering::Release);
        self.until.store(until, Ordering::Release);
        if until > previous {
            // Confirm an extension here before exposing it to a native reader.
            // Its own expired projection still cannot be revived by this call.
            self.project(until)?;
        }
        self.failure().map_or(Ok(()), Err)
    }

    /// Bind one native stop to the ORIGINAL Cx, including cancellation requested
    /// directly through any other retained control or runtime owner. Cx owns
    /// auxiliary waker registration and rechecks cancellation while installing it.
    pub(super) fn bind_fence(&self, fence: Arc<dyn NativeObservationFence>) -> bool {
        let Ok(_publication) = self.publication.lock() else {
            fence.stop();
            return false;
        };
        if self.stop.get().is_some() {
            return false;
        }
        let signal = Arc::new(StopSignal {
            fired: AtomicBool::new(false),
            fence,
        });
        let cx = self.cx.clone();
        let mut cancellation: Pin<Box<dyn Future<Output = ()> + Send>> =
            Box::pin(async move { cx.cancelled().await });
        let waker = Waker::from(signal.clone());
        if matches!(
            cancellation.as_mut().poll(&mut Context::from_waker(&waker)),
            Poll::Ready(())
        ) {
            signal.fire();
        }
        if self
            .stop
            .set(StopRegistration {
                signal: signal.clone(),
                _cancellation: Mutex::new(cancellation),
            })
            .is_err()
        {
            // A racing attempt cannot replace the original registered stop.
            signal.fire();
            return false;
        }
        if self.project(u64::MAX).is_err() {
            signal.fire();
            return false;
        }
        true
    }

    pub(super) fn stop(&self) {
        let _ = self.fail::<()>(Error::Closed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use asupersync::{
        runtime::RuntimeBuilder,
        time::{TimeSource, TimerDriver, TimerDriverHandle, VirtualClock},
        types::{Budget, Time},
    };
    use std::sync::{Arc, Mutex, Weak};

    /// Reenter the real publication path while a retained reader is sampling
    /// its clock. Taking the hook first permits the publisher's own clock read.
    struct NarrowOnSample {
        clock: VirtualClock,
        lifetime: Mutex<Option<Weak<ObservationLifetime>>>,
    }
    impl std::fmt::Debug for NarrowOnSample {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("NarrowOnSample").finish_non_exhaustive()
        }
    }
    impl TimeSource for NarrowOnSample {
        fn now(&self) -> Time {
            let lifetime = self.lifetime.lock().unwrap().take();
            if let Some(lifetime) = lifetime {
                lifetime.upgrade().unwrap().publish(2_000).unwrap();
                self.clock.advance_to(Time::from_nanos(2_100_000));
            }
            self.clock.now()
        }
    }

    #[derive(Default)]
    struct NativeFence {
        owner: Mutex<Option<Weak<ObservationLifetime>>>,
        samples: Mutex<Vec<(u64, u64)>>,
        stopped: std::sync::atomic::AtomicUsize,
    }
    impl NativeObservationFence for NativeFence {
        fn publish(&self, original: &dyn Fn() -> Option<(u64, u64)>) -> bool {
            let Some((_, projected)) = original() else {
                return false;
            };
            let owner = self
                .owner
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .upgrade()
                .unwrap();
            self.samples
                .lock()
                .unwrap()
                .push((owner.until.load(Ordering::Acquire), projected));
            true
        }
        fn stop(&self) {
            self.stopped.fetch_add(1, Ordering::AcqRel);
        }
    }
    fn native_fence(owner: &Arc<ObservationLifetime>) -> Arc<NativeFence> {
        Arc::new(NativeFence {
            owner: Mutex::new(Some(Arc::downgrade(owner))),
            ..NativeFence::default()
        })
    }

    #[test]
    fn native_projection_receives_every_bound_in_conservative_order() {
        let clock = Arc::new(VirtualClock::new());
        let runtime = RuntimeBuilder::current_thread()
            .with_timer_driver(TimerDriverHandle::with_virtual_clock(clock.clone()))
            .build()
            .unwrap();
        let cx = runtime.request_cx_with_budget(Budget::INFINITE);
        let lifetime = Arc::new(ObservationLifetime::new(cx, 3_000, 0));
        let fence = native_fence(&lifetime);
        assert!(lifetime.bind_fence(fence.clone()));
        clock.advance_to(Time::from_nanos(500_000));
        lifetime.publish(2_000).unwrap();
        lifetime.publish(4_000).unwrap();
        lifetime.publish(4_000).unwrap();
        assert_eq!(
            *fence.samples.lock().unwrap(),
            [
                (3_000, 3_000),
                (3_000, 2_000),
                (4_000, 4_000),
                (4_000, 4_000)
            ]
        );
        assert_eq!(fence.stopped.load(Ordering::Acquire), 0);
    }

    #[test]
    fn direct_original_cancellation_stops_native_without_any_owner_or_ui_turn() {
        let clock = Arc::new(VirtualClock::new());
        let runtime = RuntimeBuilder::current_thread()
            .with_timer_driver(TimerDriverHandle::with_virtual_clock(clock))
            .build()
            .unwrap();
        let cx = runtime.request_cx_with_budget(Budget::INFINITE);
        let lifetime = Arc::new(ObservationLifetime::new(cx.clone(), 3_000, 0));
        let fence = native_fence(&lifetime);
        assert!(lifetime.bind_fence(fence.clone()));
        // No check(), bounds(), session/UI turn or future poll after cancel.
        cx.cancel_fast(CancelKind::User);
        assert_eq!(fence.stopped.load(Ordering::Acquire), 1);
        lifetime.stop();
        cx.cancel_fast(CancelKind::User);
        assert_eq!(fence.stopped.load(Ordering::Acquire), 1);
        assert_eq!(lifetime.publish(9_000), Err(Error::Closed));
    }

    #[test]
    fn native_registration_is_single_use_and_already_cancelled_binding_stops() {
        let clock = Arc::new(VirtualClock::new());
        let runtime = RuntimeBuilder::current_thread()
            .with_timer_driver(TimerDriverHandle::with_virtual_clock(clock))
            .build()
            .unwrap();
        let cx = runtime.request_cx_with_budget(Budget::INFINITE);
        let lifetime = Arc::new(ObservationLifetime::new(cx.clone(), 3_000, 0));
        let original = native_fence(&lifetime);
        let replacement = native_fence(&lifetime);
        assert!(lifetime.bind_fence(original.clone()));
        assert!(!lifetime.bind_fence(replacement.clone()));
        lifetime.stop();
        assert_eq!(original.stopped.load(Ordering::Acquire), 1);
        assert_eq!(replacement.stopped.load(Ordering::Acquire), 0);

        let stopped = Arc::new(ObservationLifetime::new(cx, 4_000, 0));
        let late = native_fence(&stopped);
        assert!(!stopped.bind_fence(late.clone()));
        assert_eq!(late.stopped.load(Ordering::Acquire), 1);
        assert!(late.samples.lock().unwrap().is_empty());
    }

    #[test]
    fn retained_callback_observes_deadline_narrowed_during_its_clock_sample() {
        let clock = Arc::new(NarrowOnSample {
            clock: VirtualClock::new(),
            lifetime: Mutex::new(None),
        });
        let runtime = RuntimeBuilder::current_thread()
            .with_timer_driver(TimerDriverHandle::new(Arc::new(TimerDriver::with_clock(
                clock.clone(),
            ))))
            .build()
            .unwrap();
        let cx = runtime.request_cx_with_budget(Budget::INFINITE);
        let lifetime = Arc::new(ObservationLifetime::new(cx.clone(), 3_000, 0));
        let control = super::super::streaming::StreamingViewerControl::observing(
            cx.clone(),
            lifetime.clone(),
        );
        clock.clock.advance_to(Time::from_nanos(1_900_000));
        assert!(!control.is_stopped());
        *clock.lifetime.lock().unwrap() = Some(Arc::downgrade(&lifetime));

        // Publication completes inside this original callback's clock sample;
        // caching the old 3_000us bound beforehand would incorrectly admit it.
        assert!(control.is_stopped());
        assert_eq!(lifetime.until.load(Ordering::Acquire), 2_000);
        assert_eq!(lifetime.checked_at.load(Ordering::Acquire), 1_900);
        assert_eq!(lifetime.check(), Err(Error::Expired));
        assert!(cx.checkpoint().is_err());
    }

    #[test]
    fn retained_native_handle_expires_without_an_owner_or_network_turn() {
        let clock = Arc::new(VirtualClock::new());
        let runtime = RuntimeBuilder::current_thread()
            .with_timer_driver(TimerDriverHandle::with_virtual_clock(clock.clone()))
            .build()
            .unwrap();
        let cx = runtime.request_cx_with_budget(Budget::INFINITE);
        let lifetime = Arc::new(ObservationLifetime::new(cx.clone(), 1_000, 0));
        let control = super::super::streaming::StreamingViewerControl::observing(
            cx.clone(),
            lifetime.clone(),
        );
        clock.advance_to(Time::from_nanos(999_000));
        assert!(!control.is_stopped());
        clock.advance_to(Time::from_nanos(1_000_000));
        assert!(control.is_stopped());
        assert!(cx.checkpoint().is_err());
        assert_eq!(lifetime.check(), Err(Error::Expired));
        assert_eq!(lifetime.publish(2_000), Err(Error::Expired));
    }

    #[test]
    fn confirmed_extension_is_visible_to_existing_handles_without_replacing_them() {
        let clock = Arc::new(VirtualClock::new());
        let runtime = RuntimeBuilder::current_thread()
            .with_timer_driver(TimerDriverHandle::with_virtual_clock(clock.clone()))
            .build()
            .unwrap();
        let cx = runtime.request_cx_with_budget(Budget::INFINITE);
        let lifetime = Arc::new(ObservationLifetime::new(cx.clone(), 1_000, 0));
        let control =
            super::super::streaming::StreamingViewerControl::observing(cx, lifetime.clone());
        clock.advance_to(Time::from_nanos(500_000));
        lifetime.publish(2_000).unwrap();
        clock.advance_to(Time::from_nanos(1_000_000));
        assert!(!control.is_stopped());
        clock.advance_to(Time::from_nanos(2_000_000));
        assert!(control.is_stopped());
        assert_eq!(lifetime.check(), Err(Error::Expired));
    }

    #[test]
    fn late_deadline_publication_cannot_resurrect_or_stop_another_session() {
        let clock = Arc::new(VirtualClock::new());
        let runtime = RuntimeBuilder::current_thread()
            .with_timer_driver(TimerDriverHandle::with_virtual_clock(clock.clone()))
            .build()
            .unwrap();
        let old = runtime.request_cx_with_budget(Budget::INFINITE);
        let fresh = runtime.request_cx_with_budget(Budget::INFINITE);
        let old_lifetime = ObservationLifetime::new(old.clone(), 1_000, 0);
        let fresh_lifetime = ObservationLifetime::new(fresh.clone(), 3_000, 0);
        clock.advance_to(Time::from_nanos(1_000_000));
        assert_eq!(old_lifetime.publish(5_000), Err(Error::Expired));
        assert!(old.checkpoint().is_err());
        assert!(fresh_lifetime.check().is_ok());
        assert!(fresh.checkpoint().is_ok());
    }
}
