use super::*;
use crate::input::{
    InputDelivery::Reliable,
    InputDirection::{HostToViewer, ViewerToHost},
};
use fr_core::{
    audio::{AudioChannels, AudioDirection},
    ids::AudioGeneration,
};

fn parent() -> ControlBinding {
    ControlBinding {
        id: 1,
        host_boot: HostBootId::from_raw(11),
        os_session: OsSessionId::from_raw(22),
        remote_session: RemoteSessionId::from_raw(33),
    }
}
fn grant() -> Grant {
    Grant {
        parent: parent(),
        channel_binding: 3,
        ticket: Ticket([7; 32]),
        deadline_us: 3_000_000,
        byte_allowance: MAX_CREDIT_BYTES,
        packet_allowance: MAX_PACKETS,
        credit_epoch: 1,
    }
}
fn config() -> native::AudioConfiguration {
    native::AudioConfiguration {
        direction: AudioDirection::Downlink,
        generation: AudioGeneration::from_raw(1),
        channels: AudioChannels::Stereo,
        sample_rate: 48_000,
        frame_duration_ms: 20,
        max_packet_bytes: 1000,
        max_decoded_samples: 960,
        jitter_target_ms: 40,
    }
}
#[test]
fn playback_requires_exact_optional_selection_at_both_original_peers() {
    let plain = super::super::offer(ProtocolLimits::ABSOLUTE);
    assert!(!selected(&super::super::select(&plain).unwrap()));
    let audio = with_playback(plain.clone()).unwrap();
    assert!(selected(&super::super::select(&audio).unwrap()));
    assert!(!selected(
        &super::super::select(&super::super::intersect(&audio, &plain).unwrap()).unwrap()
    ));
    assert!(with_playback(audio.clone()).is_err());
    let mut control = plain;
    control.role = Role::RequestControl;
    assert!(with_playback(control).is_err());
    let mut wrong_version = super::super::select(&audio).unwrap();
    wrong_version
        .capabilities
        .iter_mut()
        .find(|c| c.name == CAPABILITY)
        .unwrap()
        .version += 1;
    assert!(!selected(&wrong_version));
}
#[test]
fn one_use_attachment_echoes_the_exact_parent_role_and_all_grant_bounds() {
    let limits = super::super::limits();
    for (message, binding, direction) in [
        (Attachment::Ticket(grant()), parent().id, HostToViewer),
        (
            Attachment::Attach(grant()),
            grant().channel_binding,
            ViewerToHost,
        ),
        (
            Attachment::Attached(grant()),
            grant().channel_binding,
            HostToViewer,
        ),
    ] {
        let mut bytes = [0; GRANT_RECORD_BYTES];
        let n =
            encode_attachment(message, parent(), &limits, &mut bytes, direction, Reliable).unwrap();
        assert_eq!(n, GRANT_RECORD_BYTES);
        assert_eq!(
            decode_attachment(&bytes[..n], parent(), binding, &limits, direction, Reliable)
                .unwrap(),
            message
        );
        for end in 0..n {
            assert!(
                decode_attachment(
                    &bytes[..end],
                    parent(),
                    binding,
                    &limits,
                    direction,
                    Reliable
                )
                .is_err()
            );
        }
        let mut changed = parent();
        changed.remote_session = RemoteSessionId::from_raw(34);
        assert!(decode_attachment(&bytes, changed, binding, &limits, direction, Reliable).is_err());
        let mut bad_role = bytes;
        bad_role[HEADER_BYTES + 56] = 3;
        assert_eq!(
            decode_attachment(&bad_role, parent(), binding, &limits, direction, Reliable),
            Err(WireError::WrongRole)
        );
    }
}
#[test]
fn audio_and_video_bindings_and_credit_cannot_be_fabricated() {
    let limits = super::super::limits();
    for bad in [
        Grant {
            channel_binding: 0,
            ..grant()
        },
        Grant {
            channel_binding: parent().id,
            ..grant()
        },
        Grant {
            ticket: Ticket([0; 32]),
            ..grant()
        },
        Grant {
            credit_epoch: 0,
            ..grant()
        },
        Grant {
            packet_allowance: MAX_PACKETS + 1,
            ..grant()
        },
        Grant {
            byte_allowance: PACKET_CHARGE - 1,
            ..grant()
        },
        Grant {
            byte_allowance: MAX_CREDIT_BYTES + 1,
            ..grant()
        },
        Grant {
            deadline_us: 0,
            ..grant()
        },
    ] {
        assert!(bad.validate(parent(), &limits).is_err());
    }
}
#[test]
fn configuration_refuses_unbounded_or_unimplemented_native_shapes() {
    validate_configuration(&config()).unwrap();
    let mono = native::AudioConfiguration {
        channels: AudioChannels::Mono,
        frame_duration_ms: 10,
        max_decoded_samples: 480,
        ..config()
    };
    validate_configuration(&mono).unwrap();
    for bad in [
        native::AudioConfiguration {
            direction: AudioDirection::Uplink,
            ..config()
        },
        native::AudioConfiguration {
            generation: AudioGeneration::from_raw(0),
            ..config()
        },
        native::AudioConfiguration {
            sample_rate: 44_100,
            ..config()
        },
        native::AudioConfiguration {
            frame_duration_ms: 60,
            ..config()
        },
        native::AudioConfiguration {
            max_decoded_samples: 959,
            ..config()
        },
        native::AudioConfiguration {
            max_decoded_samples: MAX_FRAMES + 1,
            ..config()
        },
        native::AudioConfiguration {
            max_packet_bytes: 1276,
            ..config()
        },
    ] {
        assert!(validate_configuration(&bad).is_err());
    }
}
#[test]
fn timed_opus_preserves_sample_time_separately_from_original_host_deadline() {
    let payload = [0xf8, 0xff, 0xfe];
    let packet = native::AudioPacket {
        direction: AudioDirection::Downlink,
        generation: AudioGeneration::from_raw(1),
        sequence: 0,
        timestamp_samples: 0,
        duration_samples: 960,
        payload: &payload,
    };
    let mut bytes = [0; MAX_RECORD_BYTES];
    let n = encode_packet(&packet, 3, 0, MAX_PLAYOUT_AGE_US, &mut bytes).unwrap();
    let decoded = decode_packet(&bytes[..n], 3).unwrap();
    assert_eq!(decoded.packet, packet);
    assert_eq!(decoded.captured_host_us, 0);
    assert_eq!(decoded.playout_deadline_us, MAX_PLAYOUT_AGE_US);
    assert!(decode_packet(&bytes[..n], 2).is_err());
    for end in 0..n {
        assert!(decode_packet(&bytes[..end], 3).is_err());
    }
    assert!(encode_packet(&packet, 3, 0, MAX_PLAYOUT_AGE_US + 1, &mut bytes).is_err());
    assert!(encode_packet(&packet, 3, 10, 10, &mut bytes).is_err());
    let mut raw = [0; native::AUDIO_PACKET_OVERHEAD + MAX_PACKET_BYTES];
    let raw_len = native::encode_packet(&packet, 3, &mut raw).unwrap();
    assert!(decode_packet(&raw[..raw_len], 3).is_err());
}
#[test]
fn attachment_debug_never_reveals_the_one_use_ticket() {
    let debug = format!("{:?}", Attachment::Ticket(grant()));
    assert!(debug.contains("redacted"));
    assert!(!debug.contains("deadline_us"));
    assert!(!debug.contains("7, 7"));
}

#[test]
fn browser_audio_reserved_fields_are_rejected_without_changing_native_codec() {
    let mut bytes = [0; native::AUDIO_CONFIGURATION_RECORD_BYTES];
    let n = native::encode_configuration(&config(), 3, &mut bytes).unwrap();
    bytes[HEADER_BYTES + 6] = 1;
    assert!(native::decode_configuration(&bytes[..n], 3).is_ok());
    assert_eq!(
        decode_configuration(&bytes[..n], 3),
        Err(WireError::InvalidValue)
    );
    let packet = native::AudioPacket {
        direction: AudioDirection::Downlink,
        generation: AudioGeneration::from_raw(1),
        sequence: 0,
        timestamp_samples: 0,
        duration_samples: 960,
        payload: &[0xf8, 0xff, 0xfe],
    };
    let mut bytes = [0; MAX_RECORD_BYTES];
    let n = encode_packet(&packet, 3, 0, MAX_PLAYOUT_AGE_US, &mut bytes).unwrap();
    bytes[HEADER_BYTES + 16 + HEADER_BYTES + 1] = 1;
    assert_eq!(decode_packet(&bytes[..n], 3), Err(WireError::InvalidValue));
    let mut bytes = [0; native::AUDIO_STOP_RECORD_BYTES];
    let n = native::encode_stop(
        &native::AudioStop {
            direction: AudioDirection::Downlink,
            generation: AudioGeneration::from_raw(1),
            reason: fr_core::audio::AudioStopReason::UserMute,
        },
        3,
        &mut bytes,
    )
    .unwrap();
    bytes[HEADER_BYTES + 2] = 1;
    assert_eq!(decode_stop(&bytes[..n], 3), Err(WireError::InvalidValue));
}

#[test]
fn actual_opus_duration_must_fit_the_declared_native_output_reservation() {
    // Standard 20ms silence, single 10ms CELT frame, two 5ms frames and
    // four 2.5ms frames all fit their exact declared reservation.
    for (payload, expected) in [
        (&[0xf8, 0xff, 0xfe][..], 960),
        (&[0xf0, 0xff, 0xfe][..], 480),
        (&[0xe9, 0, 0][..], 480),
        (&[0xe3, 4, 0, 0, 0, 0][..], 480),
    ] {
        assert_eq!(opus_duration_samples(payload), Ok(expected));
    }
    for payload in [
        &[][..],
        &[0xfb][..],
        &[0xfb, 0][..],
        &[0xfb, 6][..],
        &[0x18, 0][..],
        &[0xe3, 49][..],
    ] {
        assert!(opus_duration_samples(payload).is_err());
    }
    let packet = native::AudioPacket {
        direction: AudioDirection::Downlink,
        generation: AudioGeneration::from_raw(1),
        sequence: 0,
        timestamp_samples: 0,
        duration_samples: 960,
        payload: &[0xfb, 6, 0, 0, 0, 0, 0, 0],
    };
    let mut out = [0; MAX_RECORD_BYTES];
    assert_eq!(
        encode_packet(&packet, 3, 0, MAX_PLAYOUT_AGE_US, &mut out),
        Err(WireError::InvalidValue)
    );
    let claimed_20ms = native::AudioPacket {
        payload: &[0xf0, 0xff, 0xfe],
        ..packet
    };
    assert_eq!(
        encode_packet(&claimed_20ms, 3, 0, MAX_PLAYOUT_AGE_US, &mut out),
        Err(WireError::InvalidValue)
    );
}
