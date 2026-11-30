use super::*;
use fr_core::ids::CodecConfigurationGeneration;
use fr_media::{
    pacing::{Mode, Reason},
    worker::Backend,
};

fn configuration(fps: u16) -> Configuration {
    Configuration {
        width: 1920,
        height: 1080,
        fps,
        backend: Backend::SoftwareExplicit,
        bitrate: 8_000_000,
        max_access_unit_bytes: 500_000,
        generation: CodecConfigurationGeneration::INITIAL,
    }
}
fn pacing() -> CapturePacing {
    CapturePacing::new(configuration(50), WorkstationProfile::Auto).unwrap()
}
fn complete(owner: &mut CapturePacing, start: u64, completed: u64, changed: Option<bool>) {
    let _ = owner.start_capture(start).unwrap();
    let rate = owner
        .bitrate
        .as_ref()
        .map(bitrate::Controller::applied_bitrate);
    owner
        .finish(
            completed,
            changed.map(|changed| Observation {
                at_us: start,
                changed,
            }),
            changed.and(rate),
            changed
                .is_none()
                .then(|| rate.expect("rate-capable test source")),
            false,
        )
        .unwrap();
}
fn report(owner: &CapturePacing) -> pacing::Report {
    owner.controller.report().unwrap()
}

#[test]
fn cadence_respects_the_original_encoder_limit_including_low_frame_rates() {
    for (fps, initial, maximum) in [
        (1, 1_000_000, 1_000_000),
        (30, 66_668, 200_000),
        (50, 40_000, 200_000),
    ] {
        let owner = CapturePacing::new(configuration(fps), WorkstationProfile::Auto).unwrap();
        assert_eq!(owner.interval_us(), initial);
        assert_eq!(owner.controller.policy().maximum_interval_us, maximum);
    }
    for fps in [0, 1002, u16::MAX] {
        assert!(CapturePacing::new(configuration(fps), WorkstationProfile::Auto).is_err());
    }
}

#[test]
fn socket_and_credit_activity_without_capture_cannot_prove_idle_or_headroom() {
    let mut owner = pacing();
    for now in (0..=5_000_000).step_by(50_000) {
        owner.note_send(now, Availability::Ready).unwrap();
        owner.sample(now, Availability::Ready).unwrap();
        let report = report(&owner);
        assert_eq!(report.mode, Mode::Active);
        assert_eq!(report.sample.observation, None);
        assert_eq!(report.headroom_us, 0);
        assert_eq!(report.interval_us, 40_000);
    }
}

#[test]
fn only_repeated_native_unchanged_observations_slow_capture_and_motion_wakes_it() {
    let mut owner = pacing();
    for now in (0..=1_050_000).step_by(50_000) {
        complete(&mut owner, now, now + 1000, Some(false));
        owner.sample(now + 1000, Availability::Ready).unwrap();
    }
    assert_eq!(report(&owner).mode, Mode::Idle);
    assert_eq!(owner.interval_us(), 200_000);
    complete(&mut owner, 1_100_000, 1_101_000, Some(true));
    owner.sample(1_101_000, Availability::Ready).unwrap();
    assert_eq!(report(&owner).reason, Reason::ChangedAfterIdle);
    assert_eq!(owner.interval_us(), 40_000);
}

#[test]
fn rereading_one_source_observation_does_not_refresh_its_age() {
    let mut owner = pacing();
    complete(&mut owner, 0, 1000, Some(false));
    for now in (50_000..=2_000_000).step_by(50_000) {
        owner.note_send(now, Availability::Ready).unwrap();
        owner.sample(now, Availability::Ready).unwrap();
        assert_eq!(report(&owner).mode, Mode::Active);
        if now > pacing::SOURCE_EVIDENCE_US {
            assert_eq!(report(&owner).headroom_us, 0);
        } else {
            assert_eq!(report(&owner).sample.observation.unwrap().at_us, 0);
        }
    }
    assert_eq!(owner.interval_us(), 40_000);
    assert_eq!(report(&owner).sample.observation, None);
    assert_eq!(report(&owner).sample.source_work_us, None);
}

#[test]
fn send_evidence_expires_without_another_actual_writer_result() {
    for availability in [Availability::Ready, Availability::Blocked] {
        let mut owner = pacing();
        owner.note_send(0, availability).unwrap();
        owner.sample(100_000, Availability::Ready).unwrap();
        assert_eq!(report(&owner).sample.send, availability);
        owner.sample(100_001, Availability::Ready).unwrap();
        assert_eq!(report(&owner).sample.send, Availability::Unknown);
        assert_eq!(report(&owner).pressure_us[1], 0);
    }
}

#[test]
fn receiver_resource_pressure_is_not_sender_pressure_or_a_source_observation() {
    let mut owner = pacing();
    for now in [0, 50_000, 100_000] {
        owner.note_send(now, Availability::Ready).unwrap();
        owner.sample(now, Availability::Blocked).unwrap();
    }
    let report = report(&owner);
    assert_eq!(report.reason, Reason::CaptureCredit);
    assert_eq!(report.pressure_us, [0, 0, 100_000]);
    assert_eq!(report.sample.send, Availability::Ready);
    assert_eq!(report.sample.observation, None);
    assert_eq!(owner.interval_us(), 80_000);
}

#[test]
fn pending_capture_keeps_its_original_age_and_its_reservation_is_not_pressure() {
    let mut owner = pacing();
    let _ = owner.start_capture(10_000).unwrap();
    for now in [60_000, 110_000, 160_000] {
        owner.sample(now, Availability::Blocked).unwrap();
        assert_eq!(report(&owner).sample.source_work_us, Some(now - 10_000));
        assert_eq!(report(&owner).sample.capture_credit, Availability::Unknown);
    }
    assert_eq!(report(&owner).reason, Reason::SourceWork);
    owner
        .finish(210_000, None, None, Some(8_000_000), false)
        .unwrap();
    owner.sample(260_000, Availability::Ready).unwrap();
    assert_eq!(report(&owner).sample.source_work_us, Some(200_000));
    assert_eq!(report(&owner).sample.observation, None);
    owner.sample(460_001, Availability::Ready).unwrap();
    assert_eq!(report(&owner).sample.source_work_us, None);
}

#[test]
fn completed_work_is_not_extended_by_later_network_waiting() {
    let mut owner = pacing();
    complete(&mut owner, 0, 1000, Some(true));
    owner.note_send(100_000, Availability::Blocked).unwrap();
    owner.sample(100_000, Availability::Ready).unwrap();
    assert_eq!(report(&owner).sample.source_work_us, Some(1000));
    assert_eq!(report(&owner).sample.observation.unwrap().at_us, 0);
}

#[test]
fn skipped_native_work_never_becomes_an_unchanged_screen() {
    let mut owner = pacing();
    for now in (0..=2_000_000).step_by(50_000) {
        complete(&mut owner, now, now + 1000, None);
        owner.sample(now + 1000, Availability::Ready).unwrap();
        assert_eq!(report(&owner).sample.observation, None);
        assert_eq!(report(&owner).mode, Mode::Active);
        assert_eq!(report(&owner).headroom_us, 0);
    }
}

#[test]
fn recovery_keeps_cadence_and_cannot_retire_an_original_pending_capture() {
    let mut owner = pacing();
    for now in [0, 50_000, 100_000] {
        owner.note_send(now, Availability::Blocked).unwrap();
        owner.sample(now, Availability::Ready).unwrap();
    }
    assert_eq!(owner.interval_us(), 80_000);
    let _ = owner.start_capture(110_000).unwrap();
    assert!(owner.reset_recovery().is_err());
    assert!(owner.start_capture(115_000).is_err());
    owner
        .finish(120_000, None, None, Some(8_000_000), false)
        .unwrap();
    owner.reset_recovery().unwrap();
    owner.sample(125_000, Availability::Ready).unwrap();
    let report = report(&owner);
    assert_eq!(owner.interval_us(), 80_000);
    assert_eq!(report.sample.send, Availability::Unknown);
    assert_eq!(report.sample.source_work_us, None);
    assert_eq!(report.sample.observation, None);
    assert_eq!(report.pressure_us, [0; 3]);
    assert_eq!(report.headroom_us, 0);
}

#[test]
fn invalid_source_times_and_clock_regression_fail_closed() {
    for observed in [99, 201] {
        let mut owner = pacing();
        let _ = owner.start_capture(100).unwrap();
        assert!(
            owner
                .finish(
                    200,
                    Some(Observation {
                        at_us: observed,
                        changed: true,
                    }),
                    Some(8_000_000),
                    None,
                    false,
                )
                .is_err()
        );
        assert!(owner.sample(201, Availability::Ready).is_err());
        assert!(owner.reset_recovery().is_err());
    }
    let mut owner = pacing();
    owner.sample(100, Availability::Ready).unwrap();
    assert!(owner.note_send(99, Availability::Ready).is_err());
    assert!(owner.sample(101, Availability::Ready).is_err());
}

#[test]
fn completion_requires_one_unconsumed_capture() {
    let mut owner = pacing();
    assert!(owner.finish(1, None, None, Some(8_000_000), false).is_err());
    let _ = owner.start_capture(2).unwrap();
    owner.finish(3, None, None, Some(8_000_000), false).unwrap();
    assert!(owner.finish(4, None, None, Some(8_000_000), false).is_err());
}
