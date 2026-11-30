//! Original-owner policy tests. Readback fields model the already validated
//! capture IPC boundary; these tests do not claim a native encoder ran.
use super::*;
use fr_core::ids::CodecConfigurationGeneration;
use fr_media::{pacing::Mode, worker::Backend};

fn configuration(backend: Backend) -> Configuration {
    Configuration {
        width: 1920,
        height: 1080,
        fps: 50,
        backend,
        bitrate: 8_000_000,
        max_access_unit_bytes: 500_000,
        generation: CodecConfigurationGeneration::INITIAL,
    }
}

fn pacing(profile: WorkstationProfile) -> CapturePacing {
    CapturePacing::new(configuration(Backend::SoftwareExplicit), profile).unwrap()
}

fn applied(owner: &CapturePacing) -> u32 {
    owner.bitrate.as_ref().unwrap().applied_bitrate()
}

fn pending(owner: &CapturePacing) -> Option<bitrate::Change> {
    owner.bitrate.as_ref().unwrap().pending()
}

fn block(owner: &mut CapturePacing, start: u64, until: u64) {
    for now in (start..=until).step_by(50_000) {
        owner.note_send(now, Availability::Blocked).unwrap();
        owner.sample(now, Availability::Ready).unwrap();
    }
}

fn output(owner: &mut CapturePacing, completed: u64, actual: u32, is_idr: bool, changed: bool) {
    let started = owner.in_flight.unwrap();
    owner
        .finish(
            completed,
            Some(Observation {
                at_us: started,
                changed,
            }),
            Some(actual),
            None,
            is_idr,
        )
        .unwrap();
}

fn cut(owner: &mut CapturePacing) {
    block(owner, 0, 100_000);
    assert_eq!(owner.start_capture(101_000).unwrap(), Some(4_000_000));
    output(owner, 102_000, 4_000_000, true, true);
    assert_eq!(applied(owner), 4_000_000);
}

#[test]
fn native_rate_transactions_are_selected_only_for_existing_capable_backends() {
    for backend in [
        Backend::SoftwareExplicit,
        Backend::Nvenc,
        Backend::VideoToolbox,
        Backend::MediaFoundation,
    ] {
        let mut owner =
            CapturePacing::new(configuration(backend), WorkstationProfile::Auto).unwrap();
        assert_eq!(owner.start_capture(0).unwrap(), Some(8_000_000));
        output(&mut owner, 1000, 8_000_000, false, true);
    }
    let mut owner =
        CapturePacing::new(configuration(Backend::Vaapi), WorkstationProfile::Auto).unwrap();
    assert_eq!(owner.start_capture(0).unwrap(), None);
    owner
        .finish(
            1000,
            Some(Observation {
                at_us: 0,
                changed: true,
            }),
            None,
            None,
            false,
        )
        .unwrap();
    block(&mut owner, 50_000, 200_000);
    assert_eq!(owner.start_capture(201_000).unwrap(), None);
    assert!(owner.bitrate.is_none());
    assert!(owner.interval_us() > 40_000);
}

#[test]
fn pending_writes_cut_rate_after_the_selected_profile_dwell() {
    for (profile, dwell) in [
        (WorkstationProfile::Auto, 100_000),
        (WorkstationProfile::Motion, 100_000),
        (WorkstationProfile::Text, 250_000),
    ] {
        let mut owner = pacing(profile);
        block(&mut owner, 0, dwell - 50_000);
        assert!(pending(&owner).is_none());
        block(&mut owner, dwell, dwell);
        let change = pending(&owner).unwrap();
        assert_eq!(change.bitrate(), 4_000_000);
        assert_eq!(change.reason(), bitrate::Reason::SendPressure);
        assert_eq!(applied(&owner), 8_000_000);
        assert_eq!(owner.start_capture(dwell + 1000).unwrap(), Some(4_000_000));
        assert_eq!(applied(&owner), 8_000_000);
        output(&mut owner, dwell + 2000, 4_000_000, true, true);
        assert_eq!(applied(&owner), 4_000_000);
        assert!(pending(&owner).is_none());
    }
}

#[test]
fn resource_and_source_pressure_cannot_manufacture_a_bitrate_cut() {
    let mut owner = pacing(WorkstationProfile::Auto);
    for now in (0..=500_000).step_by(50_000) {
        owner.note_send(now, Availability::Ready).unwrap();
        owner.sample(now, Availability::Blocked).unwrap();
        assert!(pending(&owner).is_none());
    }
    assert_eq!(owner.start_capture(501_000).unwrap(), Some(8_000_000));
    for now in (551_000..=901_000).step_by(50_000) {
        owner.sample(now, Availability::Blocked).unwrap();
        assert!(pending(&owner).is_none());
    }
    output(&mut owner, 902_000, 8_000_000, false, true);
    assert_eq!(applied(&owner), 8_000_000);
}

#[test]
fn stale_write_samples_cannot_accumulate_pressure_across_an_unobserved_gap() {
    let mut owner = pacing(WorkstationProfile::Auto);
    block(&mut owner, 0, 50_000);
    owner.sample(150_001, Availability::Ready).unwrap();
    assert!(pending(&owner).is_none());
    block(&mut owner, 200_000, 250_000);
    assert!(pending(&owner).is_none());
    block(&mut owner, 300_000, 300_000);
    assert_eq!(pending(&owner).unwrap().bitrate(), 4_000_000);
}

#[test]
fn unchanged_native_readback_defers_the_same_target_until_a_real_idr() {
    let mut owner = pacing(WorkstationProfile::Auto);
    block(&mut owner, 0, 100_000);
    let original = pending(&owner).unwrap();
    assert_eq!(owner.start_capture(101_000).unwrap(), Some(4_000_000));
    output(&mut owner, 102_000, 8_000_000, false, false);
    assert_eq!(pending(&owner), Some(original));
    assert_eq!(applied(&owner), 8_000_000);
    assert_eq!(owner.start_capture(103_000).unwrap(), Some(4_000_000));
    output(&mut owner, 104_000, 4_000_000, true, true);
    assert!(pending(&owner).is_none());
    assert_eq!(applied(&owner), 4_000_000);
}

#[test]
fn a_rate_change_without_idr_or_an_unrequested_readback_fails_closed() {
    for (actual, is_idr) in [(4_000_000, false), (3_000_000, true), (9_000_000, true)] {
        let mut owner = pacing(WorkstationProfile::Auto);
        block(&mut owner, 0, 100_000);
        let _ = owner.start_capture(101_000).unwrap();
        assert!(
            owner
                .finish(
                    102_000,
                    Some(Observation {
                        at_us: 101_000,
                        changed: true,
                    }),
                    Some(actual),
                    None,
                    is_idr,
                )
                .is_err()
        );
        assert_eq!(applied(&owner), 8_000_000);
        assert!(owner.start_capture(103_000).is_err());
        assert!(owner.sample(103_000, Availability::Ready).is_err());
        assert!(owner.reset_recovery().is_err());
    }
}

#[test]
fn skipped_native_installation_retains_the_target_without_claiming_output_or_source() {
    for next_is_idr in [false, true] {
        let mut owner = pacing(WorkstationProfile::Auto);
        block(&mut owner, 0, 100_000);
        let original = pending(&owner).unwrap();
        let _ = owner.start_capture(101_000).unwrap();
        owner
            .finish(102_000, None, None, Some(4_000_000), false)
            .unwrap();
        assert_eq!(pending(&owner), Some(original));
        assert_eq!(applied(&owner), 8_000_000);
        owner.sample(103_000, Availability::Ready).unwrap();
        assert!(
            owner
                .controller
                .report()
                .unwrap()
                .sample
                .observation
                .is_none()
        );
        assert_eq!(owner.start_capture(104_000).unwrap(), Some(4_000_000));
        let result = owner.finish(
            105_000,
            Some(Observation {
                at_us: 104_000,
                changed: true,
            }),
            Some(4_000_000),
            None,
            next_is_idr,
        );
        assert_eq!(result.is_ok(), next_is_idr);
        assert_eq!(
            applied(&owner),
            if next_is_idr { 4_000_000 } else { 8_000_000 }
        );
    }
}

#[test]
fn recovery_keeps_the_original_pending_cut_and_confirmed_applied_rate() {
    let mut owner = pacing(WorkstationProfile::Auto);
    block(&mut owner, 0, 100_000);
    let original = pending(&owner).unwrap();
    owner.reset_recovery().unwrap();
    assert_eq!(pending(&owner), Some(original));
    assert_eq!(owner.start_capture(101_000).unwrap(), Some(4_000_000));
    output(&mut owner, 102_000, 4_000_000, true, true);
    assert_eq!(applied(&owner), 4_000_000);

    let mut owner = pacing(WorkstationProfile::Auto);
    cut(&mut owner);
    owner.reset_recovery().unwrap();
    assert_eq!(owner.start_capture(103_000).unwrap(), Some(4_000_000));
    output(&mut owner, 104_000, 4_000_000, true, true);
    block(&mut owner, 1_900_000, 2_100_000);
    assert!(pending(&owner).is_none());
    block(&mut owner, 2_150_000, 2_150_000);
    assert_eq!(pending(&owner).unwrap().bitrate(), 2_000_000);
}

#[test]
fn recovery_keeps_the_skipped_native_cut_until_its_original_idr() {
    for installed in [4_000_000, 8_000_000] {
        let mut owner = pacing(WorkstationProfile::Auto);
        block(&mut owner, 0, 100_000);
        let original = pending(&owner).unwrap();
        let _ = owner.start_capture(101_000).unwrap();
        owner
            .finish(102_000, None, None, Some(installed), false)
            .unwrap();
        owner.reset_recovery().unwrap();
        assert_eq!(pending(&owner), Some(original));
        assert_eq!(applied(&owner), 8_000_000);
        owner.reset_recovery().unwrap();
        assert_eq!(pending(&owner), Some(original));
        assert_eq!(owner.start_capture(103_000).unwrap(), Some(4_000_000));
        output(
            &mut owner,
            104_000,
            installed,
            installed != 8_000_000,
            installed != 8_000_000,
        );
        if installed == 8_000_000 {
            assert_eq!(applied(&owner), installed);
            assert_eq!(pending(&owner), Some(original));
            assert_eq!(owner.start_capture(105_000).unwrap(), Some(4_000_000));
            output(&mut owner, 106_000, 4_000_000, true, true);
        }
        assert_eq!(applied(&owner), 4_000_000);
        assert!(pending(&owner).is_none());
    }
}

#[test]
fn recovery_cannot_replace_an_original_pending_native_request() {
    let mut owner = pacing(WorkstationProfile::Auto);
    block(&mut owner, 0, 100_000);
    let original = pending(&owner).unwrap();
    assert_eq!(owner.start_capture(101_000).unwrap(), Some(4_000_000));
    let capture = owner.bitrate_capture.unwrap();
    assert!(owner.reset_recovery().is_err());
    assert!(owner.start_capture(102_000).is_err());
    assert_eq!(owner.bitrate_capture, Some(capture));
    output(&mut owner, 103_000, 8_000_000, false, false);
    owner.reset_recovery().unwrap();
    assert_eq!(pending(&owner), Some(original));
    assert_eq!(owner.start_capture(104_000).unwrap(), Some(4_000_000));
    output(&mut owner, 105_000, 4_000_000, true, true);
}

#[test]
fn successful_writes_and_free_credit_never_claim_path_capacity_even_during_motion() {
    let mut owner = pacing(WorkstationProfile::Auto);
    cut(&mut owner);
    for now in (150_000..=10_150_000).step_by(50_000) {
        assert_eq!(owner.start_capture(now).unwrap(), Some(4_000_000));
        output(&mut owner, now + 1000, 4_000_000, false, true);
        owner.note_send(now + 1000, Availability::Ready).unwrap();
        owner.sample(now + 1000, Availability::Ready).unwrap();
        assert_eq!(owner.controller.report().unwrap().mode, Mode::Active);
        assert!(pending(&owner).is_none());
        assert_eq!(applied(&owner), 4_000_000);
    }
    for now in (10_200_000..=12_200_000).step_by(50_000) {
        let _ = owner.start_capture(now).unwrap();
        output(&mut owner, now + 1000, 4_000_000, false, false);
        owner.note_send(now + 1000, Availability::Ready).unwrap();
        owner.sample(now + 1000, Availability::Ready).unwrap();
        assert!(pending(&owner).is_none());
        assert_eq!(applied(&owner), 4_000_000);
    }
    assert_eq!(owner.controller.report().unwrap().mode, Mode::Idle);
}

#[test]
fn repeated_pressure_cuts_obey_the_native_dwell_and_original_floor() {
    let mut owner = pacing(WorkstationProfile::Auto);
    let mut now = 0;
    for expected in [4_000_000, 2_000_000, 1_000_000, 1_000_000] {
        block(&mut owner, now, now + 150_000);
        assert_eq!(owner.start_capture(now + 151_000).unwrap(), Some(expected));
        output(&mut owner, now + 152_000, expected, true, true);
        assert_eq!(applied(&owner), expected);
        assert!(pending(&owner).is_none());
        block(&mut owner, now + 200_000, now + 1_950_000);
        assert!(pending(&owner).is_none());
        now += 2_200_000;
    }
}

#[test]
fn missing_or_conflicting_native_completion_cannot_release_a_capture_token() {
    for (actual, skipped, observed) in [
        (None, None, true),
        (Some(8_000_000), Some(8_000_000), false),
        (None, Some(8_000_000), true),
    ] {
        let mut owner = pacing(WorkstationProfile::Auto);
        let _ = owner.start_capture(0).unwrap();
        assert!(
            owner
                .finish(
                    1000,
                    observed.then_some(Observation {
                        at_us: 0,
                        changed: true,
                    }),
                    actual,
                    skipped,
                    false,
                )
                .is_err()
        );
        assert!(owner.bitrate_capture.is_some());
        assert!(owner.start_capture(2000).is_err());
    }
}
