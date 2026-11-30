//! The original session's published observation fence for retained native
//! callbacks. Only the session updates it after confirmed protocol evidence;
//! readers can end that same lifetime, never extend or replace it.
use super::{Error, clock_synchronization, now, observation_deadline, observation_error};
use crate::media::clock::ClockRead;
use asupersync::{cx::Cx, types::CancelKind};
use fr_client::{
    authority::{ObservationResponder, observation::ConfirmedObservation},
    input::ClientInstant,
};
use fr_media::freshness::ClockCorrelation;
use fr_transport::quic::Disposition;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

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
}
impl ObservationLifetime {
    pub(super) fn new(cx: Cx, until: u64, at: u64) -> Self {
        Self {
            cx,
            until: AtomicU64::new(until),
            checked_at: AtomicU64::new(at),
            failure: AtomicU8::new(0),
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
        self.cx.cancel_fast(CancelKind::User);
        Err(self.failure().unwrap_or(error))
    }

    /// Sample the retained native clock at the final consumer boundary. This
    /// needs neither the session task nor a transport/mutex borrow to progress.
    pub(super) fn check(&self) -> Result<u64, Error> {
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
        self.failure().map_or(Ok(current), Err)
    }

    pub(super) fn publish(&self, until: u64) -> Result<(), Error> {
        let current = self.check()?;
        if current >= until {
            return self.fail(Error::Expired);
        }
        self.checked_at.store(current, Ordering::Release);
        self.until.store(until, Ordering::Release);
        self.failure().map_or(Ok(()), Err)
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
