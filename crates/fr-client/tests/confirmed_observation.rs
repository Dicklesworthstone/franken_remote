use fr_client::authority::observation::{ConfirmedObservation, Error};
use fr_core::ids::HostBootId;
use fr_media::freshness::{ClockCorrelation, ClockPolicy, ClockSample};

fn correlation(sent: u64, received: u64, host: u64) -> ClockCorrelation {
    ClockCorrelation::new(
        ClockSample {
            host_boot: HostBootId::from_raw(7),
            client_sent_us: sent,
            host_sample_us: host,
            client_received_us: received,
        },
        ClockPolicy {
            max_exchange_us: 1_000,
            valid_for_us: 10_000,
            drift_ppm: 0,
        },
    )
    .unwrap()
}

fn observation() -> (ConfirmedObservation, ClockCorrelation) {
    let clock = correlation(0, 100, 1_000);
    let mut observation = ConfirmedObservation::new(2_000, 100).unwrap();
    observation.check(Some(clock), 100).unwrap();
    assert_eq!(observation.local_deadline_us(), Some(1_000));
    (observation, clock)
}

#[test]
fn a_grant_must_have_a_host_deadline() {
    assert!(matches!(
        ConfirmedObservation::new(0, 500),
        Err(Error::InvalidGrant)
    ));
}

#[test]
fn unrelated_clock_origins_are_never_compared_directly() {
    let clock = correlation(1_000_000, 1_000_100, 100_000);
    let mut observation = ConfirmedObservation::new(101_000, 1_000_000).unwrap();
    observation.check(None, 1_000_050).unwrap();
    assert_eq!(observation.local_deadline_us(), None);
    observation.check(Some(clock), 1_000_100).unwrap();
    assert_eq!(observation.local_deadline_us(), Some(1_001_000));
    observation.check(Some(clock), 1_000_999).unwrap();
    assert_eq!(
        observation.check(Some(clock), 1_001_000),
        Err(Error::Expired)
    );
}

#[test]
fn the_whole_exchange_interval_and_drift_reduce_the_deadline() {
    let clock = ClockCorrelation::new(
        ClockSample {
            host_boot: HostBootId::from_raw(7),
            client_sent_us: 10_000,
            host_sample_us: 1_000_000,
            client_received_us: 11_000,
        },
        ClockPolicy {
            max_exchange_us: 2_000,
            valid_for_us: 20_000,
            drift_ppm: 1_000,
        },
    )
    .unwrap();
    let mut observation = ConfirmedObservation::new(1_010_000, 10_000).unwrap();
    observation.check(Some(clock), 11_000).unwrap();
    // 1,001 us uncertainty already elapsed; future drift also consumes budget.
    assert_eq!(observation.local_deadline_us(), Some(19_990));
    assert_eq!(observation.check(Some(clock), 19_990), Err(Error::Expired));
}

#[test]
fn a_delayed_first_sample_cannot_give_an_expired_host_grant_a_new_lifetime() {
    let clock = correlation(900_000, 900_100, 9_000_000);
    let mut observation = ConfirmedObservation::new(8_999_999, 900_000).unwrap();
    assert_eq!(observation.check(Some(clock), 900_100), Err(Error::Expired));
    assert_eq!(observation.failure(), Some(Error::Expired));
}

#[test]
fn an_offer_and_a_queued_response_do_not_confirm_renewal() {
    for queued in [false, true] {
        let (mut observation, clock) = observation();
        observation.challenge(11, 3_000, Some(clock), 900).unwrap();
        if queued {
            observation.response_queued(11, Some(clock), 950).unwrap();
        }
        assert_eq!(observation.local_deadline_us(), Some(1_000));
        assert_eq!(observation.check(Some(clock), 1_000), Err(Error::Expired));
        // Even a later genuine successor cannot revive the expired owner.
        assert_eq!(
            observation.challenge(12, 4_000, Some(clock), 1_001),
            Err(Error::Expired)
        );
    }
}

#[test]
fn a_successor_confirms_only_the_preceding_queued_offer() {
    let (mut observation, clock) = observation();
    observation.challenge(11, 3_000, Some(clock), 200).unwrap();
    observation.response_queued(11, Some(clock), 201).unwrap();
    observation.challenge(12, 4_000, Some(clock), 600).unwrap();
    observation.response_queued(12, Some(clock), 601).unwrap();
    assert_eq!(observation.local_deadline_us(), Some(2_000));
    observation.check(Some(clock), 1_999).unwrap();
    assert_eq!(observation.check(Some(clock), 2_000), Err(Error::Expired));
}

#[test]
fn multiple_confirmed_renewals_keep_the_original_owner_live() {
    let (mut observation, clock) = observation();
    observation.challenge(11, 3_000, Some(clock), 200).unwrap();
    observation.response_queued(11, Some(clock), 201).unwrap();
    observation.challenge(12, 4_000, Some(clock), 600).unwrap();
    observation.response_queued(12, Some(clock), 601).unwrap();
    observation
        .challenge(13, 5_000, Some(clock), 1_500)
        .unwrap();
    assert_eq!(observation.local_deadline_us(), Some(3_000));
    observation.check(Some(clock), 2_999).unwrap();
    assert_eq!(observation.failure(), None);
}

#[test]
fn refreshed_clock_cannot_lengthen_the_same_confirmed_grant() {
    let (mut observation, _) = observation();
    // Lower uncertainty would project 1,100 instead of the original 1,000.
    let better = correlation(500, 500, 1_400);
    observation.check(Some(better), 500).unwrap();
    assert_eq!(observation.local_deadline_us(), Some(1_000));
    assert_eq!(observation.check(Some(better), 1_000), Err(Error::Expired));
}

#[test]
fn confirming_the_same_host_deadline_preserves_its_original_local_minimum() {
    let (mut observation, clock) = observation();
    observation.challenge(11, 2_000, Some(clock), 200).unwrap();
    observation.response_queued(11, Some(clock), 201).unwrap();
    // Improve the correlation BEFORE receiving the successor; otherwise this
    // regression would not detect resetting the already chosen local fence.
    let better = correlation(500, 500, 1_400);
    observation.check(Some(better), 500).unwrap();
    observation.challenge(12, 3_000, Some(better), 600).unwrap();
    assert_eq!(observation.local_deadline_us(), Some(1_000));
    assert_eq!(observation.check(Some(better), 1_000), Err(Error::Expired));
}

#[test]
fn a_new_measurement_can_only_shorten_an_existing_local_fence() {
    let (mut observation, _) = observation();
    let tighter = correlation(500, 500, 1_600);
    observation.check(Some(tighter), 500).unwrap();
    assert_eq!(observation.local_deadline_us(), Some(900));
    assert_eq!(observation.check(Some(tighter), 900), Err(Error::Expired));
}

#[test]
fn correlation_validity_is_also_an_original_non_sliding_fence() {
    let clock = ClockCorrelation::new(
        ClockSample {
            host_boot: HostBootId::from_raw(7),
            client_sent_us: 0,
            host_sample_us: 1_000,
            client_received_us: 100,
        },
        ClockPolicy {
            max_exchange_us: 1_000,
            valid_for_us: 500,
            drift_ppm: 0,
        },
    )
    .unwrap();
    let mut observation = ConfirmedObservation::new(2_000, 100).unwrap();
    observation.check(Some(clock), 100).unwrap();
    assert_eq!(observation.local_deadline_us(), Some(600));
    let better = correlation(500, 500, 1_500);
    observation.check(Some(better), 500).unwrap();
    assert_eq!(observation.check(Some(better), 600), Err(Error::Expired));
}

#[test]
fn an_unsent_predecessor_cannot_be_confirmed_and_failure_is_terminal() {
    let (mut observation, clock) = observation();
    observation.challenge(11, 3_000, Some(clock), 200).unwrap();
    assert_eq!(
        observation.challenge(12, 4_000, Some(clock), 300),
        Err(Error::InvalidChallenge)
    );
    assert_eq!(
        observation.response_queued(11, Some(clock), 301),
        Err(Error::InvalidChallenge)
    );
    assert_eq!(
        observation.check(Some(clock), 1_000),
        Err(Error::InvalidChallenge)
    );
    assert_eq!(observation.failure(), Some(Error::InvalidChallenge));
}

#[test]
fn replayed_nonce_or_nonadvancing_successor_is_terminal() {
    for (nonce, deadline) in [(11, 4_000), (12, 3_000), (12, 2_500), (0, 4_000)] {
        let (mut observation, clock) = observation();
        observation.challenge(11, 3_000, Some(clock), 200).unwrap();
        observation.response_queued(11, Some(clock), 201).unwrap();
        assert_eq!(
            observation.challenge(nonce, deadline, Some(clock), 300),
            Err(Error::InvalidChallenge)
        );
        assert_eq!(
            observation.check(Some(clock), 301),
            Err(Error::InvalidChallenge)
        );
    }
}

#[test]
fn an_invalid_first_challenge_does_not_replace_the_original_grant() {
    for (nonce, deadline) in [(0, 3_000), (11, 1_999)] {
        let (mut observation, clock) = observation();
        assert_eq!(
            observation.challenge(nonce, deadline, Some(clock), 200),
            Err(Error::InvalidChallenge)
        );
        assert_eq!(observation.local_deadline_us(), Some(1_000));
        assert_eq!(
            observation.challenge(12, 4_000, Some(clock), 201),
            Err(Error::InvalidChallenge)
        );
    }
}

#[test]
fn responses_must_match_one_exact_outstanding_offer_once() {
    for mode in 0..3 {
        let (mut observation, clock) = observation();
        if mode != 0 {
            observation.challenge(11, 3_000, Some(clock), 200).unwrap();
        }
        if mode == 2 {
            observation.response_queued(11, Some(clock), 201).unwrap();
        }
        let nonce = if mode == 1 { 12 } else { 11 };
        assert_eq!(
            observation.response_queued(nonce, Some(clock), 250),
            Err(Error::InvalidState)
        );
        assert_eq!(
            observation.check(Some(clock), 251),
            Err(Error::InvalidState)
        );
    }
}

#[test]
fn a_clock_rollback_latches_before_a_later_forward_tick_or_expiry() {
    let (mut observation, clock) = observation();
    observation.check(Some(clock), 500).unwrap();
    assert_eq!(observation.check(Some(clock), 499), Err(Error::Clock));
    assert_eq!(observation.check(Some(clock), 501), Err(Error::Clock));
    assert_eq!(observation.check(Some(clock), 1_000), Err(Error::Clock));
    assert_eq!(observation.failure(), Some(Error::Clock));
}

#[test]
fn losing_the_measured_clock_is_terminal_after_first_correlation() {
    let (mut observation, clock) = observation();
    assert_eq!(observation.check(None, 200), Err(Error::Clock));
    assert_eq!(observation.check(Some(clock), 201), Err(Error::Clock));
    assert_eq!(observation.local_deadline_us(), Some(1_000));
}

#[test]
fn expired_or_overflowing_clock_evidence_is_never_retried_as_fresh() {
    let expired = correlation(0, 0, 1_000);
    let mut observation = ConfirmedObservation::new(100_000, 10_000).unwrap();
    assert_eq!(observation.check(Some(expired), 10_000), Err(Error::Clock));
    let fresh = correlation(10_000, 10_000, 11_000);
    assert_eq!(observation.check(Some(fresh), 10_001), Err(Error::Clock));

    let overflow = correlation(0, 100, u64::MAX - 50);
    let mut observation = ConfirmedObservation::new(u64::MAX, 100).unwrap();
    assert_eq!(observation.check(Some(overflow), 100), Err(Error::Clock));
    assert_eq!(observation.check(None, 101), Err(Error::Clock));
}

#[test]
fn expiry_remains_the_original_reason_even_if_time_later_regresses() {
    let (mut observation, clock) = observation();
    assert_eq!(observation.check(Some(clock), 1_000), Err(Error::Expired));
    assert_eq!(observation.check(Some(clock), 999), Err(Error::Expired));
    assert_eq!(observation.check(None, 100), Err(Error::Expired));
}
