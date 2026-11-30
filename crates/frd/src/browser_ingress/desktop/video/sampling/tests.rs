//! Exercise the production sampling loop with explicit guard/credit boundaries.
//! These are timer and ownership checks, not installed-tailnet qualification.
use super::*;
use asupersync::runtime::RuntimeBuilder;
use fr_core::ids::CodecConfigurationGeneration;
use fr_media::{quality::WorkstationProfile, worker::Backend};
use std::{cell::Cell, sync::atomic::AtomicUsize};

fn pacing() -> adaptive::CapturePacing {
    adaptive::CapturePacing::new(
        Configuration {
            width: 1920,
            height: 1080,
            fps: 50,
            backend: Backend::SoftwareExplicit,
            bitrate: 8_000_000,
            max_access_unit_bytes: 500_000,
            generation: CodecConfigurationGeneration::INITIAL,
        },
        WorkstationProfile::Auto,
    )
    .unwrap()
}

struct OriginalOperation {
    polls: usize,
    complete_after: usize,
    drops: Arc<AtomicUsize>,
}
impl Future for OriginalOperation {
    type Output = io::Result<usize>;

    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        self.polls += 1;
        if self.polls >= self.complete_after {
            Poll::Ready(Ok(self.polls))
        } else {
            // Only the sampling timer can wake this deliberately parked
            // operation. Recreating it would never reach complete_after.
            Poll::Pending
        }
    }
}
impl Drop for OriginalOperation {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn timer_turns_repoll_one_original_operation_and_drop_it_once() {
    let runtime = RuntimeBuilder::current_thread()
        .enable_platform_reactor(true)
        .build()
        .unwrap();
    runtime.block_on(async {
        let cx = Cx::current().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let mut owner = pacing();
        let polls = run_guarded(
            &mut owner,
            true,
            OriginalOperation {
                polls: 0,
                complete_after: 4,
                drops: drops.clone(),
            },
            |_| Ok(host_now(&cx).unwrap().as_micros()),
            || Ok(host_now(&cx).unwrap().as_micros()),
            || Ok(true),
        )
        .await
        .unwrap();
        assert_eq!(polls, 4);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn revoked_guard_wins_before_another_poll_of_the_original_operation() {
    let runtime = RuntimeBuilder::current_thread()
        .enable_platform_reactor(true)
        .build()
        .unwrap();
    runtime.block_on(async {
        let cx = Cx::current().unwrap();
        let valid = Cell::new(true);
        let polls = Cell::new(0);
        let mut owner = pacing();
        let result = run_guarded(
            &mut owner,
            false,
            poll_fn(|_| {
                polls.set(polls.get() + 1);
                valid.set(false);
                Poll::<io::Result<()>>::Pending
            }),
            |_| {
                if valid.get() {
                    Ok(host_now(&cx).unwrap().as_micros())
                } else {
                    Err(failed())
                }
            },
            || Ok(host_now(&cx).unwrap().as_micros()),
            || Ok(true),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(polls.get(), 1);
    });
}

#[test]
fn pending_native_poll_uses_the_clock_after_that_poll() {
    let runtime = RuntimeBuilder::current_thread()
        .enable_platform_reactor(true)
        .build()
        .unwrap();
    runtime.block_on(async {
        let cx = Cx::current().unwrap();
        let start = host_now(&cx).unwrap().as_micros();
        let now = Cell::new(start);
        let polls = Cell::new(0);
        let mut owner = pacing();
        assert_eq!(owner.start_capture(start).unwrap(), Some(8_000_000));
        run_guarded(
            &mut owner,
            false,
            poll_fn(|_| {
                polls.set(polls.get() + 1);
                if polls.get() == 1 {
                    now.set(start + 20_000);
                    Poll::Pending
                } else {
                    Poll::Ready(Ok(()))
                }
            }),
            |_| Ok(now.get()),
            || Ok(now.get()),
            || Ok(false),
        )
        .await
        .unwrap();
        let report = owner.test_report();
        assert_eq!(report.sample.now_us, start + 20_000);
        assert_eq!(report.sample.source_work_us, Some(20_000));
        assert_eq!(report.sample.capture_credit, Availability::Unknown);
        assert_eq!(report.sample.send, Availability::Unknown);
    });
}

#[test]
fn receiver_hint_preserves_all_four_small_picture_slots_without_granting_credit() {
    let mut credit = ReceiverCreditWindow::new(
        1,
        browser::MAX_VIDEO_CREDIT_BYTES,
        u64::from(browser::MAX_VIDEO_CREDIT_FRAMES),
    )
    .unwrap();
    let charge = browser::frame_charge(1000).unwrap();
    for count in 0..4 {
        assert!(has_room(&credit).unwrap());
        assert_eq!(credit.outstanding_frames(), count);
        credit.try_reserve(charge).unwrap();
        assert!(!credit.can_send(browser::frame_charge(browser::MAX_ACCESS_UNIT_BYTES).unwrap()));
    }
    assert!(!has_room(&credit).unwrap());
    assert_eq!(credit.outstanding_frames(), 4);
    assert_eq!(credit.outstanding_bytes(), charge * 4);
}

#[test]
fn unknown_or_complete_local_work_does_not_report_a_blocked_socket() {
    let runtime = RuntimeBuilder::current_thread()
        .enable_platform_reactor(true)
        .build()
        .unwrap();
    runtime.block_on(async {
        let cx = Cx::current().unwrap();
        let mut owner = pacing();
        run_guarded(
            &mut owner,
            false,
            OriginalOperation {
                polls: 0,
                complete_after: 3,
                drops: Arc::new(AtomicUsize::new(0)),
            },
            |_| Ok(host_now(&cx).unwrap().as_micros()),
            || Ok(host_now(&cx).unwrap().as_micros()),
            || Ok(false),
        )
        .await
        .unwrap();
        let report = owner.test_report();
        assert_eq!(report.sample.send, Availability::Unknown);
        assert_eq!(report.sample.capture_credit, Availability::Blocked);
        assert_eq!(report.sample.observation, None);
    });
}
