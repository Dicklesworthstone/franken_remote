use super::{Loss, Reconnect, Status};

fn lost() -> Reconnect {
    let mut owner = Reconnect::new();
    assert!(owner.viewing(0, 10));
    assert!(owner.loss(0, Loss::AbnormalClose, 100));
    owner
}

#[test]
fn original_cleanup_and_backoff_must_both_finish_before_one_fresh_attempt() {
    let mut owner = lost();
    assert_eq!(owner.poll(true, 250_099), Status::Waiting);
    assert_eq!(owner.poll(false, 250_100), Status::Waiting);
    assert_eq!(owner.retries(), 0);
    assert_eq!(owner.poll(true, 1_000_000), Status::Retry);
    assert_eq!(owner.retries(), 1);
    assert_eq!(owner.serial(), 1);
    assert_eq!(owner.poll(true, 1_000_000), Status::Active);
    assert!(!owner.loss(0, Loss::AbnormalClose, u64::MAX));
    assert!(!owner.viewing(0, 0));
    assert!(owner.viewing(1, 1_000_001));
}

#[test]
fn five_admissions_follow_the_shared_bounded_backoff_and_brief_viewing_never_refills_it() {
    let mut owner = lost();
    let mut now = 100;
    for (i, wait) in [250_000, 500_000, 1_000_000, 2_000_000, 2_000_000]
        .into_iter()
        .enumerate()
    {
        now += wait;
        assert_eq!(owner.poll(true, now - 1), Status::Waiting);
        assert_eq!(owner.poll(true, now), Status::Retry);
        let serial = u32::try_from(i + 1).unwrap();
        assert_eq!(owner.serial(), serial);
        assert_eq!(owner.retries(), serial);
        let reason = if i % 2 == 0 {
            assert!(owner.viewing(serial, now));
            Loss::AbnormalClose
        } else {
            Loss::HostBusy
        };
        assert_eq!(owner.loss(serial, reason, now), i < 4);
    }
    assert_eq!(owner.poll(true, u64::MAX), Status::Exhausted);
    assert_eq!(owner.retries(), 5);
}

#[test]
fn delayed_cleanup_or_fresh_approval_cannot_restart_the_original_episode() {
    for cleaned in [true, false] {
        let mut owner = lost();
        assert_eq!(owner.poll(cleaned, 60_000_100), Status::Expired);
        assert_eq!(owner.retries(), 0);
    }
    let mut owner = lost();
    assert_eq!(owner.poll(true, 59_999_999), Status::Retry);
    assert!(!owner.viewing(1, 60_000_100));
    assert_eq!(owner.poll(true, 60_000_101), Status::Expired);

    let mut owner = lost();
    assert_eq!(owner.poll(true, 250_100), Status::Retry);
    assert!(owner.viewing(1, 59_999_999));
    assert_eq!(owner.poll(true, 60_000_100), Status::Active);
    assert!(!owner.loss(1, Loss::AbnormalClose, 60_000_100));
    assert_eq!(owner.poll(true, 60_000_100), Status::Expired);
}

#[test]
fn fresh_stability_uses_observed_samples_and_retains_nonrepeating_attempt_identity() {
    let mut owner = lost();
    assert_eq!(owner.poll(true, 250_100), Status::Retry);
    assert!(owner.viewing(1, 300_000));
    // Polling, a prolonged gap and a negative view receipt each break evidence.
    assert_eq!(owner.poll(true, 20_000_000), Status::Active);
    assert!(owner.viewing(1, 20_000_000));
    assert_eq!(owner.retries(), 1);
    for t in 21..=26 {
        assert!(owner.viewing(1, t * 1_000_000));
    }
    assert!(owner.unverified(1, 26_500_000));
    for t in 27..=36 {
        assert!(owner.viewing(1, t * 1_000_000));
    }
    assert_eq!(owner.retries(), 1);
    assert!(owner.viewing(1, 37_000_000));
    assert_eq!(owner.retries(), 0);
    assert!(owner.loss(1, Loss::AbnormalClose, 80_000_000));
    assert_eq!(owner.poll(true, 80_250_000), Status::Retry);
    assert_eq!(owner.serial(), 2);
    assert_eq!(owner.retries(), 1);
    assert!(!owner.unverified(1, u64::MAX));
}

#[test]
fn terminal_events_untested_startups_bad_clocks_and_exhausted_serials_never_retry() {
    for reason in [Loss::AbnormalClose, Loss::HostBusy, Loss::Terminal] {
        let mut owner = Reconnect::new();
        assert!(!owner.loss(0, reason, 1));
        assert_eq!(owner.poll(true, 2), Status::Stopped);
    }
    let mut owner = lost();
    owner.cancel();
    assert_eq!(owner.poll(true, 250_100), Status::Stopped);
    let mut owner = lost();
    assert_eq!(owner.poll(true, 99), Status::InvalidClock);
    owner.cancel();
    assert_eq!(owner.poll(true, 250_100), Status::InvalidClock);
    let mut owner = Reconnect::new();
    assert!(owner.viewing(0, u64::MAX - 1));
    assert!(!owner.loss(0, Loss::AbnormalClose, u64::MAX));
    assert_eq!(owner.poll(true, u64::MAX), Status::InvalidClock);
    let mut owner = lost();
    owner.serial = u32::MAX;
    assert_eq!(owner.poll(true, 250_100), Status::Exhausted);
}
