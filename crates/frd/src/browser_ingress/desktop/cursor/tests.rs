use super::*;
use fr_core::{
    ids::{
        CodecConfigurationGeneration, DisplayGeometryGeneration, HostBootId, OsSessionId,
        RecoveryGeneration, RemoteSessionId, ViewportMappingGeneration,
    },
    limits::{LimitOverrides, ProtocolLimits},
};
use fr_media::worker::cursor::Snapshot;
use fr_wire::negotiation::browser;

const PIXELS: [u8; 16] = [255; 16];

fn binding() -> (ControlBinding, decoder::Binding) {
    let parent = ControlBinding {
        id: 1,
        host_boot: HostBootId::from_raw(11),
        os_session: OsSessionId::from_raw(12),
        remote_session: RemoteSessionId::from_raw(13),
    };
    let view = decoder::Binding {
        parent: ControlBinding { id: 2, ..parent },
        display: 14,
        geometry: DisplayGeometryGeneration::INITIAL,
        configuration: CodecConfigurationGeneration::INITIAL,
        recovery: RecoveryGeneration::INITIAL,
        viewport: ViewportMappingGeneration::INITIAL,
    };
    (parent, view)
}

fn inside(x: i32, y: i32) -> Observation<'static> {
    Observation::Inside(Snapshot {
        native_serial: 1,
        x,
        y,
        width: 2,
        height: 2,
        hotspot_x: 0,
        hotspot_y: 1,
        rgba: &PIXELS,
    })
}

#[test]
fn one_flight_bounds_browser_backlog_and_newer_motion_only_replaces_unsent_state() {
    let (parent, view) = binding();
    let limits = browser::limits();
    let mut lane = Lane::new(true);
    lane.observe(&inside(2, 3), 1_000, 1_000);
    let first = lane.take(1_000, parent, view, &limits).unwrap().unwrap();
    assert!(first.shape.is_some());
    assert_eq!(first.position.sequence, 1);
    assert!(lane.viewer.delivered().is_empty());
    for i in 0..100 {
        let sampled = 1_001 + u64::try_from(i).unwrap();
        lane.observe(&inside(i + 10, 7), sampled, sampled);
        assert!(lane.take(sampled, parent, view, &limits).unwrap().is_none());
    }
    assert_eq!(lane.host.usage(), (1, PIXELS.len()));
    lane.written(&first).unwrap();
    assert_eq!(lane.viewer.delivered().len(), 1);
    lane.acknowledge(first.position.sequence, 1_101).unwrap();
    let latest = lane.take(1_101, parent, view, &limits).unwrap().unwrap();
    assert_eq!((latest.position.x, latest.position.y), (109, 7));
    assert_eq!(latest.position.sequence, 2);
    assert!(latest.shape.is_none());
    assert_eq!(latest.sampled_us, 1_100);
    assert_eq!(
        wire::decode_position(&latest.bytes, parent, view, &limits)
            .unwrap()
            .sampled_host_us,
        1_100,
    );
}

#[test]
fn an_early_ack_never_releases_an_unfinished_original_write() {
    let (parent, view) = binding();
    let limits = browser::limits();
    let mut lane = Lane::new(true);
    lane.observe(&inside(2, 3), 100, 100);
    let update = lane.take(100, parent, view, &limits).unwrap().unwrap();
    assert!(lane.acknowledge(update.position.sequence + 1, 101).is_err());
    lane.acknowledge(update.position.sequence, 101).unwrap();
    assert!(lane.acknowledge(update.position.sequence, 102).is_err());
    lane.observe(&inside(8, 9), 103, 103);
    assert!(lane.take(103, parent, view, &limits).unwrap().is_none());
    assert!(lane.viewer.delivered().is_empty());
    assert!(lane.discard_unwritten(&update).is_err());
    lane.written(&update).unwrap();
    assert!(lane.flight.is_none());
    assert!(lane.written(&update).is_err());
    let next = lane.take(104, parent, view, &limits).unwrap().unwrap();
    assert_eq!(next.position.sequence, 2);
    assert_eq!((next.position.x, next.position.y), (8, 9));
    assert!(next.shape.is_none());
}

#[test]
fn recovery_keeps_old_cursor_ack_bound_until_its_exact_flight_retires() {
    let (parent, view) = binding();
    let successor = browser::recovery::next_binding(view).unwrap();
    let limits = browser::limits();
    let mut lane = Lane::new(true);
    lane.observe(&inside(2, 3), 100, 100);
    let original = lane.take(100, parent, view, &limits).unwrap().unwrap();
    lane.written(&original).unwrap();
    assert_eq!(lane.acknowledgment_view(), Some(view));
    lane.observe(&inside(8, 9), 101, 101);
    assert!(
        lane.take(101, parent, successor, &limits)
            .unwrap()
            .is_none()
    );
    lane.acknowledge(original.position.sequence, 102).unwrap();
    assert_eq!(lane.acknowledgment_view(), None);
    let next = lane.take(103, parent, successor, &limits).unwrap().unwrap();
    assert_eq!(lane.acknowledgment_view(), Some(successor));
    assert_eq!(next.position.sequence, original.position.sequence + 1);
    assert!(wire::decode_position(&next.bytes, parent, view, &limits).is_err());
    assert!(wire::decode_position(&next.bytes, parent, successor, &limits).is_ok());
}

#[test]
fn moving_and_writer_delay_never_renew_the_original_sample() {
    let (parent, view) = binding();
    let limits = browser::limits();
    let mut lane = Lane::new(true);
    lane.observe(&inside(2, 3), 1_000, 1_000);
    lane.observe(&Observation::Moving, 30_000, 30_000);
    let update = lane.take(30_000, parent, view, &limits).unwrap().unwrap();
    assert_eq!(update.sampled_us, 1_000);
    assert_eq!(update.until_us, 1_000 + wire::WRITE_AGE_US);
    // The writer owns no record yet, so expiry can discard this exact slot.
    lane.discard_unwritten(&update).unwrap();
    assert!(lane.viewer.delivered().is_empty());
    assert!(
        lane.take(update.until_us, parent, view, &limits)
            .unwrap()
            .is_none()
    );
    lane.observe(&Observation::Moving, update.until_us, update.until_us);
    assert!(
        lane.take(update.until_us, parent, view, &limits)
            .unwrap()
            .is_none()
    );

    let fresh = update.until_us + 1;
    lane.observe(&inside(2, 3), fresh, fresh);
    let replacement = lane.take(fresh, parent, view, &limits).unwrap().unwrap();
    assert_eq!(replacement.position.sequence, 2);
    assert!(replacement.shape.is_some());
    assert_eq!(replacement.sampled_us, fresh);
    assert_eq!(replacement.until_us, fresh + wire::WRITE_AGE_US);
}

#[test]
fn an_unanswered_original_flight_stops_the_lane_and_a_late_ack_cannot_restart_it() {
    let (parent, view) = binding();
    let limits = browser::limits();
    let mut lane = Lane::new(true);
    lane.observe(&inside(2, 3), 1_000, 1_000);
    let update = lane.take(1_000, parent, view, &limits).unwrap().unwrap();
    lane.written(&update).unwrap();
    let deadline = 1_000 + ACK_WAIT_US;
    assert!(!lane.begin_sample(deadline));
    assert!(!lane.enabled);
    lane.acknowledge(update.position.sequence, deadline + 1)
        .unwrap();
    assert!(lane.flight.is_none());
    lane.observe(&inside(8, 9), deadline + 2, deadline + 2);
    assert!(!lane.begin_sample(deadline + 2));
    assert!(
        lane.take(deadline + 2, parent, view, &limits)
            .unwrap()
            .is_none()
    );
    assert!(
        lane.acknowledge(update.position.sequence, deadline + 3)
            .is_err()
    );
}

#[test]
fn sampling_requires_the_capability_and_supported_source_and_keeps_a_twenty_hz_bound() {
    let mut absent = Lane::new(false);
    assert!(!absent.begin_sample(1));
    absent.observe(&inside(2, 3), 1, 1);
    assert!(absent.sampled_us.is_none());

    let mut lane = Lane::new(true);
    assert!(lane.begin_sample(1));
    assert!(!lane.begin_sample(SAMPLE_US));
    assert!(lane.begin_sample(SAMPLE_US + 1));
    lane.observe(&Observation::Unsupported, SAMPLE_US + 1, SAMPLE_US + 1);
    assert!(!lane.begin_sample(2 * SAMPLE_US + 1));
    assert_eq!(lane.host.state(), SourceState::Unsupported);
    assert!(lane.host.target().is_none());
}

#[test]
fn an_oversized_shape_uses_fallback_and_outside_hides_without_inventing_a_position() {
    let (parent, view) = binding();
    let limits = ProtocolLimits::with_overrides(LimitOverrides {
        max_control_message_bytes: Some(4_096),
        ..Default::default()
    })
    .unwrap();
    let pixels = vec![255; 32 * 32 * 4];
    let mut lane = Lane::new(true);
    lane.observe(
        &Observation::Inside(Snapshot {
            native_serial: 1,
            x: 10,
            y: 20,
            width: 32,
            height: 32,
            hotspot_x: 3,
            hotspot_y: 4,
            rgba: &pixels,
        }),
        100,
        100,
    );
    let fallback = lane.take(100, parent, view, &limits).unwrap().unwrap();
    assert!(fallback.shape.is_none());
    assert_eq!(
        fallback.position.shape_id,
        fr_media::cursor::FALLBACK_SHAPE_ID
    );
    assert!(fallback.position.is_visible());
    lane.written(&fallback).unwrap();
    lane.acknowledge(fallback.position.sequence, 101).unwrap();

    lane.observe(&Observation::Outside, 102, 102);
    let hidden = lane.take(102, parent, view, &limits).unwrap().unwrap();
    assert!(hidden.shape.is_none());
    assert!(!hidden.position.is_visible());
    assert_eq!((hidden.position.x, hidden.position.y), (10, 20));
    assert_eq!(hidden.sampled_us, 102);
}
