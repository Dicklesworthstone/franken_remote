//! Production source-adapter transitions, with explicit synthetic compressed
//! payloads. These are ownership/chronology tests, not Opus/device qualification.
use super::*;
use crate::media::host_now;
use asupersync::{cx::Cx, runtime::RuntimeBuilder};
use fr_core::{
    audio::{AudioChannels, AudioDirection, AudioGeneration},
    authority::{AuthorityPolicy, SessionAuthority},
    ids::RemoteSessionId,
};
use fr_media::{audio::AudioAccessUnit, audio_delivery::SourceStream};

fn run(test: impl FnOnce(ObservationControl, AudioFeed)) {
    let runtime = RuntimeBuilder::current_thread()
        .enable_platform_reactor(true)
        .build()
        .unwrap();
    runtime.block_on(async {
        let cx = Cx::current().unwrap();
        let mut authority = SessionAuthority::new(
            RemoteSessionId::from_raw(71),
            AuthorityPolicy::plan_defaults(),
        );
        authority.mark_capabilities_checked().unwrap();
        authority
            .authorize_observation(host_now(&cx).unwrap())
            .unwrap();
        let owner = ObservationControl::new(cx, authority).unwrap();
        let feed = AudioFeed::browser(owner.clone(), 3).unwrap();
        feed.with_ring(|ring| {
            ring.start(SourceStream {
                generation: AudioGeneration::from_raw(17),
                channels: AudioChannels::Stereo,
                frame_duration_ms: 20,
                max_packet_bytes: 1000,
                jitter_target_ms: 20,
            })
            .unwrap()
        })
        .unwrap();
        test(owner, feed);
    });
}
fn ack(generation: u64, binding: u32) -> Vec<u8> {
    let mut bytes = vec![0; wire::AUDIO_CONFIGURED_RECORD_BYTES];
    wire::encode_configured(
        &wire::AudioConfigured {
            direction: AudioDirection::Downlink,
            generation: AudioGeneration::from_raw(generation),
            accepted: true,
            actual_channels: AudioChannels::Stereo,
            actual_sample_rate: 48_000,
            actual_frame_duration_ms: 20,
        },
        binding,
        &mut bytes,
    )
    .unwrap();
    bytes
}
fn push(feed: &AudioFeed, sequence: u64) -> u64 {
    let now = feed.owner().unwrap().check().unwrap().as_micros();
    feed.with_ring(|ring| {
        ring.push(
            AudioAccessUnit::new(
                AudioDirection::Downlink,
                AudioGeneration::from_raw(17),
                sequence,
                sequence * 960,
                960,
                false,
                &[0x42; 40],
            )
            .unwrap(),
            now,
        )
        .unwrap()
    })
    .unwrap();
    now
}
fn configured(feed: &AudioFeed) {
    let offer = feed.browser_offer(false).unwrap().unwrap();
    assert_eq!(
        wire::decode_configuration(offer.bytes(), 3)
            .unwrap()
            .generation
            .as_raw(),
        1
    );
    assert!(offer.captured_us().is_none());
    feed.browser_record_sent(offer.id()).unwrap();
    feed.browser_reply(&ack(1, 3)).unwrap();
}

#[test]
fn configuration_requires_original_ack_and_discards_pre_ack_sound() {
    run(|_, feed| {
        let record = feed.browser_offer(false).unwrap().unwrap();
        push(&feed, 0);
        assert!(
            feed.browser_offer(true).is_err(),
            "one retained record only"
        );
        feed.browser_record_sent(record.id()).unwrap();
        assert!(feed.browser_offer(true).unwrap().is_none());
        assert!(
            feed.browser_reply(&ack(2, 3)).is_err(),
            "another epoch cannot enable sound"
        );
        assert!(feed.browser_offer(true).unwrap().is_none());
        feed.browser_reply(&ack(1, 3)).unwrap();
        assert!(
            feed.browser_offer(true).unwrap().is_none(),
            "pre-ack audio cannot be replayed"
        );
        let captured = push(&feed, 1);
        let packet = feed.browser_offer(true).unwrap().unwrap();
        assert_eq!(packet.captured_us(), Some(captured));
        assert_eq!(
            packet.deadline_us(),
            captured + fr_media::audio_delivery::MAX_PACKET_AGE_US
        );
        let decoded = wire::decode_packet(packet.bytes(), 3).unwrap();
        assert_eq!(decoded.sequence, 1);
        assert_eq!(
            decoded.generation.as_raw(),
            1,
            "wire epoch belongs to the viewer lane"
        );
        feed.browser_record_sent(packet.id()).unwrap();
        assert!(
            feed.browser_record_sent(packet.id()).is_err(),
            "a flushed record never commits twice"
        );
    });
}

#[test]
fn receiver_starvation_creates_no_second_queue_or_fresh_packet_deadline() {
    run(|_, feed| {
        configured(&feed);
        for sequence in 0..100 {
            push(&feed, sequence);
            assert!(feed.browser_offer(false).unwrap().is_none());
        }
        feed.with_ring(|ring| {
            assert!(ring.len() <= fr_media::audio_delivery::RING_PACKETS);
            assert!(ring.bytes() <= fr_media::audio_delivery::RING_BYTES);
        })
        .unwrap();
        let packet = feed.browser_offer(true).unwrap().unwrap();
        assert_eq!(
            packet.deadline_us(),
            packet.captured_us().unwrap() + fr_media::audio_delivery::MAX_PACKET_AGE_US
        );
        let decoded = wire::decode_packet(packet.bytes(), 3).unwrap();
        assert!(
            decoded.sequence >= 92,
            "evicted sound cannot reappear after credit returns"
        );
    });
}

#[test]
fn source_end_and_revocation_fence_a_retained_packet_before_next_submission() {
    for revoke in [false, true] {
        run(|owner, feed| {
            configured(&feed);
            push(&feed, 0);
            let packet = feed.browser_offer(true).unwrap().unwrap();
            feed.browser_record_authorized(packet.id()).unwrap();
            if revoke {
                owner.revoke();
            } else {
                feed.with_ring(|ring| ring.end(AudioStopReason::DeviceChanged))
                    .unwrap();
            }
            assert!(feed.browser_record_authorized(packet.id()).is_err());
            assert!(feed.browser_record_sent(packet.id()).is_err());
            if !revoke {
                assert!(
                    owner.check().is_ok(),
                    "audio source failure does not revoke observation"
                );
            }
        });
    }
}

#[test]
fn explicit_mute_is_terminal_only_for_the_audio_feed() {
    run(|owner, feed| {
        configured(&feed);
        let mut stop = [0; wire::AUDIO_STOP_RECORD_BYTES];
        wire::encode_stop(
            &wire::AudioStop {
                direction: AudioDirection::Downlink,
                generation: AudioGeneration::from_raw(1),
                reason: AudioStopReason::UserMute,
            },
            3,
            &mut stop,
        )
        .unwrap();
        feed.browser_reply(&stop).unwrap();
        assert!(feed.browser_stopped());
        assert!(!feed.demand().unwrap());
        assert!(owner.check().is_ok());
        feed.close_browser();
        assert!(owner.check().is_ok());
        assert!(feed.browser_offer(true).is_err());
    });
}

#[test]
fn wrong_socket_binding_cannot_acknowledge_a_configuration() {
    run(|owner, feed| {
        let configuration = feed.browser_offer(true).unwrap().unwrap();
        feed.browser_record_sent(configuration.id()).unwrap();
        assert!(feed.browser_reply(&ack(1, 2)).is_err());
        assert!(feed.browser_offer(true).unwrap().is_none());
        assert!(owner.check().is_ok());
    });
}

#[test]
fn noncanonical_audio_reply_cannot_activate_the_browser_source_lane() {
    run(|owner, feed| {
        let configuration = feed.browser_offer(true).unwrap().unwrap();
        feed.browser_record_sent(configuration.id()).unwrap();
        let mut malformed = ack(1, 3);
        malformed[fr_wire::HEADER_BYTES + 3] = 1;
        assert!(feed.browser_reply(&malformed).is_err());
        assert!(feed.browser_offer(true).unwrap().is_none());
        assert!(owner.check().is_ok());
    });
}
