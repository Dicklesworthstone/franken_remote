use super::*;
use fr_core::{ids::*, limits::ProtocolLimits};
use fr_transport::wss::{ReceiverCreditWindow, ReleasedCredit};
use fr_wire::negotiation::ControlBinding;

fn binding() -> decoder::Binding {
    decoder::Binding {
        parent: ControlBinding {
            id: 2,
            host_boot: HostBootId::from_raw(11),
            os_session: OsSessionId::from_raw(12),
            remote_session: RemoteSessionId::from_raw(13),
        },
        display: 14,
        geometry: DisplayGeometryGeneration::INITIAL,
        configuration: CodecConfigurationGeneration::INITIAL,
        recovery: RecoveryGeneration::INITIAL,
        viewport: ViewportMappingGeneration::INITIAL,
    }
}
fn request(binding: decoder::Binding) -> Vec<u8> {
    let mut bytes = vec![0; recovery_request::REQUEST_BYTES];
    recovery_request::encode(
        recovery_request::Request {
            reason: recovery_request::Reason::DecodeFailed,
            last_useful_frame: None,
        },
        binding,
        &ProtocolLimits::ABSOLUTE,
        &mut bytes,
        Direction::ViewerToHost,
        Delivery::Reliable,
    )
    .unwrap();
    bytes
}
fn ack(binding: decoder::Binding, message: decoder::Message<'_>) -> Vec<u8> {
    let mut bytes = vec![0; decoder::FIRST_DECODED_BYTES];
    let n = decoder::encode(
        message,
        binding,
        &ProtocolLimits::ABSOLUTE,
        &mut bytes,
        Direction::ViewerToHost,
        Delivery::Reliable,
    )
    .unwrap();
    bytes.truncate(n);
    bytes
}

#[test]
fn duplicate_requests_keep_one_original_deadline_across_barrier_and_decoder_wait() {
    let original = binding();
    let bytes = request(original);
    let mut lane = Lane::default();
    lane.request(&bytes, original, &ProtocolLimits::ABSOLUTE, 100)
        .unwrap();
    let until = 100 + browser::recovery::MAX_RECOVERY_US;
    for now in [101, 1_000, 2_000] {
        lane.request(&bytes, original, &ProtocolLimits::ABSOLUTE, now)
            .unwrap();
        assert_eq!(lane.deadline(), Some(until));
    }
    let retained = lane.take(3_000).unwrap().unwrap();
    assert_eq!(retained.bytes.as_slice(), bytes);
    assert_eq!(retained.until_us, until);
    let successor = lane.announce(until, 3_001).unwrap();
    lane.request(&bytes, successor, &ProtocolLimits::ABSOLUTE, 4_000)
        .unwrap();
    assert_eq!(lane.deadline(), Some(until));
    assert!(lane.take(4_001).unwrap().is_none());
    assert!(
        lane.request(
            &request(successor),
            successor,
            &ProtocolLimits::ABSOLUTE,
            4_002
        )
        .is_err()
    );
    assert!(
        lane.request(&bytes, successor, &ProtocolLimits::ABSOLUTE, until)
            .is_err()
    );
}

#[test]
fn only_successor_configuration_and_exact_first_frame_complete_recovery() {
    let original = binding();
    let mut lane = Lane::default();
    lane.request(&request(original), original, &ProtocolLimits::ABSOLUTE, 1)
        .unwrap();
    lane.take(2).unwrap().unwrap();
    let successor = browser::recovery::next_binding(original).unwrap();
    let configured = ack(successor, decoder::Message::Configured);
    assert!(
        lane.acknowledge(&configured, &ProtocolLimits::ABSOLUTE, 3)
            .is_err()
    );
    lane.announce(5_000, 4).unwrap();
    assert!(
        lane.acknowledge(
            &ack(original, decoder::Message::Configured),
            &ProtocolLimits::ABSOLUTE,
            5
        )
        .is_err()
    );
    lane.acknowledge(&configured, &ProtocolLimits::ABSOLUTE, 6)
        .unwrap();
    assert!(
        lane.acknowledge(&configured, &ProtocolLimits::ABSOLUTE, 7)
            .is_err()
    );
    lane.expect_frame(99, 8).unwrap();
    assert!(!lane.finish(9).unwrap());
    assert!(
        lane.acknowledge(
            &ack(
                successor,
                decoder::Message::FirstDecoded {
                    frame: 98,
                    decoder_micros: 1
                }
            ),
            &ProtocolLimits::ABSOLUTE,
            10
        )
        .is_err()
    );
    // A client timestamp is not compared with host time or used as a deadline.
    lane.acknowledge(
        &ack(
            successor,
            decoder::Message::FirstDecoded {
                frame: 99,
                decoder_micros: u64::MAX,
            },
        ),
        &ProtocolLimits::ABSOLUTE,
        11,
    )
    .unwrap();
    assert!(lane.finish(12).unwrap());
    assert!(!lane.is_recovering());
    assert_eq!(lane.deadline(), None);
}

#[test]
fn configured_decoder_cannot_refund_old_frames_or_reset_cumulative_credit() {
    let original = binding();
    let mut lane = Lane::default();
    let mut credit = ReceiverCreditWindow::new(7, 1024, 4).unwrap();
    credit.try_reserve(300).unwrap();
    credit.try_reserve(200).unwrap();
    lane.request(&request(original), original, &ProtocolLimits::ABSOLUTE, 1)
        .unwrap();
    lane.take(2).unwrap();
    let successor = lane.announce(5_000, 3).unwrap();
    lane.acknowledge(
        &ack(successor, decoder::Message::Configured),
        &ProtocolLimits::ABSOLUTE,
        4,
    )
    .unwrap();
    assert!(!lane.ready_for_frame(&credit, 5).unwrap());
    credit
        .return_credit(ReleasedCredit {
            credit_epoch: 7,
            released_bytes: 500,
            released_frames: 1,
        })
        .unwrap();
    assert!(!lane.ready_for_frame(&credit, 6).unwrap());
    credit
        .return_credit(ReleasedCredit {
            credit_epoch: 7,
            released_bytes: 500,
            released_frames: 2,
        })
        .unwrap();
    assert!(lane.ready_for_frame(&credit, 7).unwrap());
    credit.try_reserve(400).unwrap();
    assert_eq!(
        (credit.outstanding_bytes(), credit.outstanding_frames()),
        (400, 1)
    );
    credit
        .return_credit(ReleasedCredit {
            credit_epoch: 7,
            released_bytes: 500,
            released_frames: 2,
        })
        .unwrap();
    assert_eq!(
        (credit.outstanding_bytes(), credit.outstanding_frames()),
        (400, 1)
    );
    assert_eq!(credit.credit_epoch(), 7);
    assert!(credit.try_reserve(625).is_err());
}

#[test]
fn malformed_request_and_expired_or_extended_barrier_do_not_create_success() {
    let original = binding();
    let mut lane = Lane::default();
    assert!(
        lane.request(b"bad", original, &ProtocolLimits::ABSOLUTE, 10)
            .is_err()
    );
    assert!(!lane.is_recovering());
    lane.request(&request(original), original, &ProtocolLimits::ABSOLUTE, 10)
        .unwrap();
    let until = lane.deadline().unwrap();
    lane.take(11).unwrap();
    assert!(lane.announce(until + 1, 12).is_err());
    assert!(lane.announce(12, 12).is_err());
    lane.announce(20, 12).unwrap();
    assert_eq!(lane.deadline(), Some(20));
    assert!(lane.finish(20).is_err());
    assert!(lane.configured(20).is_err());
}
