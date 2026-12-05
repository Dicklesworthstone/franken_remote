use super::*;
use fr_core::{
    audio::{AudioChannels, AudioDirection},
    ids::{AudioGeneration, HostBootId, OsSessionId, RemoteSessionId},
};
use fr_media::freshness::{ClockPolicy, ClockSample};
use fr_wire::{negotiation::browser, receiver_pressure};
const NOW: u64 = 2000;
fn authority() -> Authority {
    let parent = ControlBinding {
        id: 1,
        host_boot: HostBootId::from_raw(11),
        os_session: OsSessionId::from_raw(22),
        remote_session: RemoteSessionId::from_raw(33),
    };
    Authority {
        parent,
        limits: browser::limits(),
        video_binding: Some(2),
        observation_until: 1_000_000,
        clock: ClockCorrelation::new(
            ClockSample {
                host_boot: parent.host_boot,
                client_sent_us: 1000,
                host_sample_us: 50_000,
                client_received_us: 2000,
            },
            ClockPolicy {
                max_exchange_us: 1000,
                valid_for_us: 10_000_000,
                drift_ppm: 0,
            },
        )
        .unwrap(),
    }
}
fn offer() -> Selection {
    browser::select(&wire::with_playback(browser::offer(ProtocolLimits::ABSOLUTE)).unwrap())
        .unwrap()
}
fn grant(auth: &Authority) -> wire::Grant {
    wire::Grant {
        parent: auth.parent,
        channel_binding: 3,
        ticket: browser::attachment::Ticket([7; 32]),
        deadline_us: 500_000,
        byte_allowance: wire::MAX_CREDIT_BYTES,
        packet_allowance: wire::MAX_PACKETS,
        credit_epoch: 1,
    }
}
fn attachment(message: wire::Attachment, auth: &Authority) -> Vec<u8> {
    let mut bytes = [0; wire::GRANT_RECORD_BYTES];
    let n = wire::encode_attachment(
        message,
        auth.parent,
        &auth.limits,
        &mut bytes,
        HostToViewer,
        Reliable,
    )
    .unwrap();
    bytes[..n].to_vec()
}
fn configuration() -> native::AudioConfiguration {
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
fn configured_owner(queued: bool) -> AudioOwner {
    let auth = authority();
    let mut owner = AudioOwner::default();
    owner.request(true, 0).unwrap();
    owner.negotiate(&offer());
    let grant = grant(&auth);
    owner
        .grant(
            &attachment(wire::Attachment::Ticket(grant), &auth),
            &auth,
            NOW,
        )
        .unwrap();
    assert!(owner.take_attach(&auth, NOW).unwrap().is_some());
    assert!(owner.take_attach(&auth, NOW).unwrap().is_none());
    owner
        .receive(
            &attachment(wire::Attachment::Attached(grant), &auth),
            &auth,
            NOW,
        )
        .unwrap();
    let mut bytes = [0; native::AUDIO_CONFIGURATION_RECORD_BYTES];
    let n =
        native::encode_configuration(&configuration(), grant.channel_binding, &mut bytes).unwrap();
    owner.receive(&bytes[..n], &auth, NOW).unwrap();
    let config = owner.take_configuration(NOW).unwrap().unwrap();
    assert_eq!(
        (
            config.channels,
            config.sample_rate,
            config.frame_duration_ms
        ),
        (2, 48_000, 20)
    );
    assert_eq!(config.jitter_target_ms, 40);
    assert!(owner.take_configuration(NOW).unwrap().is_none());
    owner.configured(&config.generation, true, NOW).unwrap();
    if queued {
        let bytes = owner.take_control(NOW).unwrap().unwrap();
        let ack = native::decode_configured(&bytes, 3).unwrap();
        assert!(ack.accepted);
        assert_eq!(ack.generation, configuration().generation);
        owner.control_queued(NOW).unwrap();
    }
    owner
}
fn packet(sequence: u64, captured: u64) -> Vec<u8> {
    let mut bytes = [0; wire::MAX_RECORD_BYTES];
    let packet = native::AudioPacket {
        direction: AudioDirection::Downlink,
        generation: AudioGeneration::from_raw(1),
        sequence,
        timestamp_samples: sequence * 960,
        duration_samples: 960,
        payload: &[0xf8, 0xff, 0xfe],
    };
    let n = wire::encode_packet(
        &packet,
        3,
        captured,
        captured + wire::MAX_PLAYOUT_AGE_US,
        &mut bytes,
    )
    .unwrap();
    bytes[..n].to_vec()
}
#[test]
fn audio_is_opt_in_and_an_older_host_cannot_enable_or_retain_it() {
    let mut owner = AudioOwner::default();
    owner.negotiate(&offer());
    assert!(!owner.snapshot().requested);
    assert!(!owner.snapshot().selected);
    assert!(owner.cleanup_complete());
    owner.request(true, 0).unwrap();
    owner.negotiate(&browser::select(&browser::offer(ProtocolLimits::ABSOLUTE)).unwrap());
    assert_eq!(
        owner.snapshot().refusal_code,
        Some("browser_audio_not_offered")
    );
    assert!(
        !owner.cleanup_complete(),
        "the gesture's original AudioContext remains owned"
    );
    owner.disposed();
    assert!(owner.cleanup_complete());
    assert!(
        owner.request(true, 0).is_err(),
        "terminal owner requires a new connection"
    );
}
#[test]
fn packets_wait_for_actual_configuration_transport_acceptance() {
    let auth = authority();
    let mut owner = configured_owner(false);
    assert_eq!(
        owner.receive(&packet(0, 50_000), &auth, NOW),
        Err(AudioError::State)
    );
    assert_eq!(owner.snapshot().inflight_packets, 0);
}
#[test]
fn bounded_opus_roundtrip_returns_credit_only_after_original_native_disposal() {
    let auth = authority();
    let mut owner = configured_owner(true);
    for seq in 0..4 {
        owner.receive(&packet(seq, 50_000), &auth, NOW).unwrap();
    }
    let mut callbacks = Vec::new();
    for seq in 0..4 {
        let chunk = owner.take_packet(NOW).unwrap().unwrap();
        assert_eq!(chunk.timestamp_us, chunk.callback);
        assert_eq!(chunk.timestamp_samples, (seq * 960).to_string());
        assert_eq!(
            (chunk.frames, chunk.duration_us, chunk.channels),
            (960, 20_000, 2)
        );
        callbacks.push(chunk.callback);
    }
    assert_eq!(owner.snapshot().inflight_bytes, wire::MAX_CREDIT_BYTES);
    assert!(owner.take_control(NOW).unwrap().is_none());
    assert!(owner.can_play(callbacks[0], NOW, 20_000, auth.observation_until));
    assert!(
        owner.take_control(NOW).unwrap().is_none(),
        "authorization is not disposal"
    );
    owner.released(callbacks[0]).unwrap();
    let pressure = owner.take_control(NOW).unwrap().unwrap();
    let report =
        receiver_pressure::decode(&pressure, auth.parent, &auth.limits, ViewerToHost, Reliable)
            .unwrap();
    assert_eq!(report.channel_binding, 3);
    assert_eq!(report.channel_role, ChannelRole::AudioDown);
    assert_eq!(report.released_frames, 1);
    assert_eq!(report.released_bytes, wire::PACKET_CHARGE);
    assert_eq!(report.queued_items, 3);
    assert_eq!(report.queued_bytes, 3 * wire::PACKET_CHARGE);
    owner.control_queued(NOW).unwrap();
    assert_eq!(owner.released(callbacks[0]), Err(AudioError::Cancelled));
    owner.receive(&packet(4, 50_000), &auth, NOW).unwrap();
}
#[test]
fn fifth_packet_cannot_exceed_original_count_and_byte_window() {
    let auth = authority();
    let mut owner = configured_owner(true);
    for seq in 0..4 {
        owner.receive(&packet(seq, 50_000), &auth, NOW).unwrap();
        owner.take_packet(NOW).unwrap().unwrap();
    }
    assert_eq!(
        owner.receive(&packet(4, 50_000), &auth, NOW),
        Err(AudioError::Capacity)
    );
    assert_eq!(
        owner.snapshot().inflight_packets,
        4,
        "fence cannot erase native custody"
    );
    assert!(!owner.can_play(1, NOW, 20_000, auth.observation_until));
    owner.disposed();
    assert!(owner.cleanup_complete());
}
#[test]
fn expired_tcp_backlog_releases_only_its_unescaped_receive_allocation() {
    let auth = authority();
    let mut owner = configured_owner(true);
    owner.receive(&packet(0, 0), &auth, 150_000).unwrap();
    assert!(owner.take_packet(150_000).unwrap().is_none());
    assert_eq!(owner.snapshot().inflight_packets, 0);
    let bytes = owner.take_control(150_000).unwrap().unwrap();
    let report =
        receiver_pressure::decode(&bytes, auth.parent, &auth.limits, ViewerToHost, Reliable)
            .unwrap();
    assert_eq!(report.released_frames, 1);
    assert_eq!(report.queued_items, 0);
}
#[test]
fn playback_must_fit_both_original_packet_and_confirmed_observation_deadlines() {
    let auth = authority();
    let mut owner = configured_owner(true);
    owner.receive(&packet(0, 50_000), &auth, NOW).unwrap();
    let chunk = owner.take_packet(NOW).unwrap().unwrap();
    assert!(
        owner.can_play(chunk.callback, NOW, 0, auth.observation_until),
        "immediate decoder admission is separate from full output authorization"
    );
    assert!(owner.can_play(chunk.callback, NOW, 20_000, auth.observation_until));
    assert!(!owner.can_play(chunk.callback, NOW, 20_000, NOW + 20_000));
    assert!(!owner.can_play(chunk.callback, 130_000, 20_000, auth.observation_until));
    assert!(!owner.can_play(chunk.callback, NOW, 100_001, auth.observation_until));
    assert!(!owner.can_play(chunk.callback + 1, NOW, 20_000, auth.observation_until));
    assert_eq!(owner.snapshot().inflight_packets, 1);
    owner.released(chunk.callback).unwrap();
}
#[test]
fn stop_retains_escaped_work_and_cannot_be_reconfigured_or_resurrected() {
    let auth = authority();
    let mut owner = configured_owner(true);
    owner.receive(&packet(0, 50_000), &auth, NOW).unwrap();
    owner.receive(&packet(1, 50_000), &auth, NOW).unwrap();
    let chunk = owner.take_packet(NOW).unwrap().unwrap();
    owner.stop(AudioError::Session);
    assert_eq!(
        owner.snapshot().inflight_packets,
        1,
        "only local queued bytes were dropped"
    );
    assert!(!owner.cleanup_complete());
    assert!(!owner.can_play(chunk.callback, NOW, 20_000, auth.observation_until));
    owner.released(chunk.callback).unwrap();
    assert!(
        !owner.cleanup_complete(),
        "the AudioContext still owns native resources"
    );
    owner.disposed();
    assert!(owner.cleanup_complete());
    assert!(owner.configured("1", true, NOW).is_err());
}
#[test]
fn stale_generation_reordered_sequence_and_sample_time_are_refused() {
    let auth = authority();
    let mut owner = configured_owner(true);
    owner.receive(&packet(2, 50_000), &auth, NOW).unwrap();
    owner.take_packet(NOW).unwrap().unwrap();
    assert_eq!(
        owner.receive(&packet(1, 50_000), &auth, NOW),
        Err(AudioError::Packet)
    );
    let mut owner = configured_owner(true);
    let mut bytes = packet(0, 50_000);
    // Nested canonical packet generation: outer header + timestamps16 + native
    // header + native direction/reserved/duration/length8.
    let offset = fr_wire::HEADER_BYTES + 16 + fr_wire::HEADER_BYTES + 8;
    bytes[offset..offset + 8].copy_from_slice(&2_u64.to_be_bytes());
    assert_eq!(owner.receive(&bytes, &auth, NOW), Err(AudioError::Packet));
}
#[test]
fn attachment_cannot_reuse_video_binding_or_a_late_original_offer() {
    let auth = authority();
    let mut owner = AudioOwner::default();
    owner.request(true, 0).unwrap();
    owner.negotiate(&offer());
    let bad = wire::Grant {
        channel_binding: 2,
        ..grant(&auth)
    };
    assert_eq!(
        owner.grant(
            &attachment(wire::Attachment::Ticket(bad), &auth),
            &auth,
            NOW
        ),
        Err(AudioError::Binding)
    );
    let mut owner = AudioOwner::default();
    owner.request(true, 0).unwrap();
    owner.negotiate(&offer());
    let late = wire::Grant {
        deadline_us: 51_000,
        ..grant(&auth)
    };
    assert_eq!(
        owner.grant(
            &attachment(wire::Attachment::Ticket(late), &auth),
            &auth,
            NOW
        ),
        Err(AudioError::Expired)
    );
}
#[test]
fn a_second_configuration_is_a_terminal_audio_only_failure() {
    let auth = authority();
    let mut owner = configured_owner(true);
    let mut bytes = [0; native::AUDIO_CONFIGURATION_RECORD_BYTES];
    let n = native::encode_configuration(&configuration(), 3, &mut bytes).unwrap();
    assert_eq!(
        owner.receive(&bytes[..n], &auth, NOW),
        Err(AudioError::Configuration)
    );
    assert!(!owner.cleanup_complete());
}

#[test]
fn audio_read_accessors_have_no_pending_work_before_original_host_selection() {
    let mut owner = AudioOwner::default();
    owner.request(true, 0).unwrap();
    assert!(!owner.configuration_pending());
    assert!(!owner.packet_pending());
    assert!(!owner.feedback_pending());
    assert!(!owner.needs_attach());
    assert!(!owner.owns_callback(1));
}
#[test]
fn audio_grant_requires_a_known_distinct_original_video_binding() {
    let mut auth = authority();
    auth.video_binding = None;
    let mut owner = AudioOwner::default();
    owner.request(true, 0).unwrap();
    owner.negotiate(&offer());
    assert_eq!(
        owner.grant(
            &attachment(wire::Attachment::Ticket(grant(&auth)), &auth),
            &auth,
            NOW
        ),
        Err(AudioError::Binding)
    );
}

#[test]
fn unavailable_host_source_can_stop_before_any_configuration() {
    let auth = authority();
    let mut owner = AudioOwner::default();
    owner.request(true, 0).unwrap();
    owner.negotiate(&offer());
    let grant = grant(&auth);
    owner
        .grant(
            &attachment(wire::Attachment::Ticket(grant), &auth),
            &auth,
            NOW,
        )
        .unwrap();
    owner.take_attach(&auth, NOW).unwrap().unwrap();
    owner
        .receive(
            &attachment(wire::Attachment::Attached(grant), &auth),
            &auth,
            NOW,
        )
        .unwrap();
    let mut bytes = [0; native::AUDIO_STOP_RECORD_BYTES];
    let n = native::encode_stop(
        &native::AudioStop {
            direction: AudioDirection::Downlink,
            generation: AudioGeneration::from_raw(1),
            reason: fr_core::audio::AudioStopReason::HostDisabled,
        },
        3,
        &mut bytes,
    )
    .unwrap();
    owner.receive(&bytes[..n], &auth, NOW).unwrap();
    assert_eq!(owner.snapshot().refusal_code, Some("browser_audio_stopped"));
    assert!(!owner.cleanup_complete());
    owner.disposed();
    owner.disposed();
    assert!(owner.cleanup_complete());
}

#[test]
fn selected_audio_waits_only_until_the_original_attempt_ceiling() {
    let mut owner = AudioOwner::default();
    owner.request(true, 1000).unwrap();
    // A repeated local request cannot move the original ceiling.
    owner.request(true, 1000).unwrap();
    assert_eq!(owner.request(true, 5000), Err(AudioError::State));
    owner.negotiate(&offer());
    owner.tick(10_000_999).unwrap();
    assert_eq!(owner.tick(10_001_000), Err(AudioError::Expired));
    assert_eq!(
        owner.snapshot().refusal_code,
        Some("browser_audio_startup_expired")
    );
    assert!(
        !owner.cleanup_complete(),
        "timing out is not native context disposal"
    );
    assert!(
        owner.awaiting_approval(10_001_000).is_err(),
        "late consent cannot revive audio"
    );
    owner.disposed();
    assert!(owner.cleanup_complete());
}
#[test]
fn validated_approval_uses_the_original_longer_ceiling_without_restarting_it() {
    let mut owner = AudioOwner::default();
    owner.request(true, 1000).unwrap();
    owner.negotiate(&offer());
    owner.awaiting_approval(9_000_000).unwrap();
    owner.tick(20_000_000).unwrap();
    owner.awaiting_approval(29_000_000).unwrap();
    owner.tick(30_000_999).unwrap();
    assert_eq!(owner.tick(30_001_000), Err(AudioError::Expired));
}
#[test]
fn a_late_first_ticket_cannot_restart_expired_audio_startup() {
    let auth = authority();
    let mut owner = AudioOwner::default();
    owner.request(true, 0).unwrap();
    owner.negotiate(&offer());
    assert_eq!(
        owner.grant(
            &attachment(wire::Attachment::Ticket(grant(&auth)), &auth),
            &auth,
            10_000_000
        ),
        Err(AudioError::Expired),
    );
    assert!(!owner.needs_attach());
}
#[test]
fn a_timely_ticket_replaces_the_wait_with_its_exact_attachment_deadline() {
    let mut auth = authority();
    auth.observation_until = 50_000_000;
    auth.clock = ClockCorrelation::new(
        ClockSample {
            host_boot: auth.parent.host_boot,
            client_sent_us: 1000,
            host_sample_us: 50_000,
            client_received_us: NOW,
        },
        ClockPolicy {
            max_exchange_us: 1000,
            valid_for_us: 60_000_000,
            drift_ppm: 0,
        },
    )
    .unwrap();
    let mut owner = AudioOwner::default();
    owner.request(true, 0).unwrap();
    owner.negotiate(&offer());
    let ticket = wire::Grant {
        deadline_us: 10_149_000,
        ..grant(&auth)
    };
    owner
        .grant(
            &attachment(wire::Attachment::Ticket(ticket), &auth),
            &auth,
            9_900_000,
        )
        .unwrap();
    owner.tick(10_000_000).unwrap();
    assert_eq!(owner.tick(10_100_000), Err(AudioError::Expired));
}
