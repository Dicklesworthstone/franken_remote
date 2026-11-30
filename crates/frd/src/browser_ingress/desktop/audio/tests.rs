//! Audio owner/real TCP/worker-IPC integration. The fixture worker emits
//! synthetic compressed bytes; this is not native device or Opus qualification.
use super::*;
use asupersync::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    runtime::RuntimeBuilder,
};
use fr_core::{
    audio::{AudioDirection, AudioStopReason},
    authority::{AuthorityPolicy, SessionAuthority},
    ids::{HostBootId, OsSessionId},
};
use fr_media::worker::audio::Monitor;
use std::{net::SocketAddr, path::PathBuf, sync::atomic::AtomicUsize};

fn profile(image: PathBuf, launches: Arc<AtomicUsize>) -> AudioPlayback {
    let retirement = Arc::new(Mutex::new(None));
    let profile = AudioProfile::new(
        image,
        ":0".into(),
        "/test-only-audio-monitor".into(),
        Monitor::DefaultSink,
        Arc::new(move || Ok(100 + launches.fetch_add(1, Ordering::SeqCst) as u128)),
        Arc::clone(&retirement),
    )
    .unwrap();
    AudioPlayback {
        profile,
        retirement,
    }
}
fn runtime() -> asupersync::runtime::Runtime {
    RuntimeBuilder::new()
        .worker_threads(1)
        .blocking_threads(1, 2)
        .enable_platform_reactor(true)
        .build()
        .unwrap()
}

#[test]
fn packet_allowance_respects_count_and_negotiated_byte_ceiling_together() {
    assert!(allowance(wire::PACKET_CHARGE - 1).is_err());
    assert_eq!(
        allowance(wire::PACKET_CHARGE).unwrap(),
        (wire::PACKET_CHARGE, 1)
    );
    assert_eq!(
        allowance(wire::PACKET_CHARGE * 3 + 17).unwrap(),
        (wire::PACKET_CHARGE * 3, 3)
    );
    assert_eq!(
        allowance(u64::MAX).unwrap(),
        (wire::MAX_CREDIT_BYTES, wire::MAX_PACKETS)
    );
}

#[test]
fn playback_offer_requires_local_enable_and_two_positive_selections() {
    let factory: Factory = Arc::new(|_| Box::pin(async { Err(Reason::PermissionDenied) }));
    let mut service = Service::new(factory);
    let plain = browser::offer(browser::limits());
    let playback = wire::with_playback(plain.clone()).unwrap();
    let select = |host: &fr_wire::negotiation::Offer, viewer: &fr_wire::negotiation::Offer| {
        browser::select(&browser::intersect(host, viewer).unwrap()).unwrap()
    };
    let disabled = service.offer(browser::limits()).unwrap();
    assert!(!wire::selected(&select(&disabled, &playback)));
    service.enable_audio();
    let host = service.offer(browser::limits()).unwrap();
    assert!(!wire::selected(&select(&host, &plain)));
    assert!(wire::selected(&select(&host, &playback)));
}

#[test]
fn original_audio_grant_cannot_be_rebound_or_rebudgeted() {
    let original = wire::Grant {
        parent: ControlBinding {
            id: 1,
            host_boot: HostBootId::from_raw(4),
            os_session: OsSessionId::from_raw(5),
            remote_session: RemoteSessionId::from_raw(6),
        },
        channel_binding: 3,
        ticket: browser::attachment::Ticket([7; 32]),
        deadline_us: 3_000_001,
        byte_allowance: wire::MAX_CREDIT_BYTES,
        packet_allowance: wire::MAX_PACKETS,
        credit_epoch: 1,
    };
    assert!(same_grant(original, original));
    let changes: [fn(&mut wire::Grant); 9] = [
        |g| g.parent.id += 1,
        |g| g.parent.host_boot = HostBootId::from_raw(8),
        |g| g.parent.os_session = OsSessionId::from_raw(8),
        |g| g.parent.remote_session = RemoteSessionId::from_raw(8),
        |g| g.channel_binding += 1,
        |g| g.ticket.0[0] ^= 1,
        |g| g.deadline_us += 1,
        |g| g.byte_allowance += 1,
        |g| g.credit_epoch += 1,
    ];
    for change in changes {
        let mut foreign = original;
        change(&mut foreign);
        assert!(!same_grant(original, foreign));
    }
    let mut foreign = original;
    foreign.packet_allowance += 1;
    assert!(!same_grant(original, foreign));
}

#[test]
fn unused_audio_profile_never_launches_and_cancellation_preserves_cleanup_custody() {
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let launches = Arc::new(AtomicUsize::new(0));
        let owner = Owner::new(profile(
            PathBuf::from("/unused/audio-worker"),
            launches.clone(),
        ));
        owner.retire(&cx).await.unwrap();
        assert!(owner.reaped.load(Ordering::Acquire));
        assert_eq!(launches.load(Ordering::SeqCst), 0);

        let owner = Owner::new(profile(
            PathBuf::from("/unused/audio-worker"),
            launches.clone(),
        ));
        let (launch, retirement) = Launch::new(
            std::path::Path::new("/unused/audio-worker"),
            ":0",
            None,
            fr_media::worker::Role::Audio,
            77,
        )
        .unwrap()
        .retain_cleanup()
        .unwrap();
        *owner.retirement.lock().unwrap() = Some(retirement);
        {
            let mut cleanup = pin!(owner.retire(&cx));
            poll_fn(|task| {
                assert!(cleanup.as_mut().poll(task).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        assert!(
            owner.retirement.lock().unwrap().is_some(),
            "cancelled reap must restore the exact receipt"
        );
        assert!(!owner.reaped.load(Ordering::Acquire));
        assert!(!owner.reaping.load(Ordering::Acquire));
        drop(launch);
        owner.retire(&cx).await.unwrap();
        assert!(owner.reaped.load(Ordering::Acquire));
        assert!(owner.retirement.lock().unwrap().is_none());
        assert_eq!(launches.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn empty_receipt_during_original_source_startup_is_not_exit_evidence() {
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let owner = Owner::new(profile(
            PathBuf::from("/unused/audio-worker"),
            Arc::default(),
        ));
        owner.active.store(true, Ordering::Release);
        {
            let mut cleanup = pin!(owner.retire(&cx));
            poll_fn(|task| {
                assert!(cleanup.as_mut().poll(task).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        assert!(!owner.reaped.load(Ordering::Acquire));
        owner.active.store(false, Ordering::Release);
        owner.retire(&cx).await.unwrap();
        assert!(owner.reaped.load(Ordering::Acquire));
    });
}

const WORKER: &str = r#"#!/usr/bin/python3
import os, struct, time
def read(n):
    b = b""
    while len(b) < n:
        c = os.read(0, n - len(b))
        if not c: raise SystemExit(0)
        b += c
    return b
def reply(h, kind, body):
    b = h[:6] + struct.pack(">H", kind) + h[8:32] + struct.pack(">I", len(body)) + body
    while b: b = b[os.write(1, b):]
h = read(36)
config = read(struct.unpack(">I", h[32:])[0])
assert struct.unpack(">H", h[6:8])[0] == 18
reply(h, 276, config)
sequence, next_packet = 0, time.monotonic()
while True:
    h = read(36)
    body = read(struct.unpack(">I", h[32:])[0])
    kind = struct.unpack(">H", h[6:8])[0]
    if kind == 5:
        reply(h, 262, b"")
        raise SystemExit(0)
    assert kind == 19 and body == b""
    now = time.monotonic()
    if now < next_packet:
        reply(h, 277, bytes(12))
        continue
    body = struct.pack(">B3xIIQQHH", 1, 0, 0, sequence, sequence * 960, 960, 3) + bytes([0xf8, 0xff, 0xfe])
    reply(h, 277, body)
    sequence += 1
    next_packet = now + 0.02
"#;

fn worker_image() -> PathBuf {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("fr-browser-audio-{}-{stamp}", std::process::id()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .unwrap();
    let image = directory.join("audio-worker");
    std::fs::write(&image, WORKER).unwrap();
    std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o700)).unwrap();
    image
}
async fn join<A, B>(a: impl Future<Output = A>, b: impl Future<Output = B>) -> (A, B) {
    let mut a = pin!(a);
    let mut b = pin!(b);
    let (mut left, mut right) = (None, None);
    poll_fn(|task| {
        if left.is_none()
            && let Poll::Ready(value) = a.as_mut().poll(task)
        {
            left = Some(value);
        }
        if right.is_none()
            && let Poll::Ready(value) = b.as_mut().poll(task)
        {
            right = Some(value);
        }
        if left.is_some() && right.is_some() {
            Poll::Ready((left.take().unwrap(), right.take().unwrap()))
        } else {
            Poll::Pending
        }
    })
    .await
}
async fn next(feed: &AudioFeed, cx: &Cx) -> crate::media::shared_publisher::BrowserAudioRecord {
    let until = host_now(cx).unwrap().as_micros() + 2_000_000;
    loop {
        if let Some(record) = feed.browser_offer(true).unwrap() {
            return record;
        }
        let now = host_now(cx).unwrap().as_micros();
        assert!(
            now < until,
            "original production source did not produce a bounded record"
        );
        sleep_until(Time::from_nanos((now + 5_000) * 1000)).await;
    }
}
async fn binary(stream: &mut TcpStream, masked: bool) -> Vec<u8> {
    let websocket::WsFrame::Binary(bytes) =
        websocket::read_ws_frame(stream, wire::MAX_RECORD_BYTES, masked)
            .await
            .unwrap()
    else {
        panic!("expected audio binary record");
    };
    bytes
}

#[test]
fn production_audio_worker_configuration_and_timed_packet_cross_real_websocket_frames() {
    runtime().block_on(async {
        let cx = Cx::current().unwrap();
        let mut authority = SessionAuthority::new(
            RemoteSessionId::from_raw(72),
            AuthorityPolicy::plan_defaults(),
        );
        authority.mark_capabilities_checked().unwrap();
        authority
            .authorize_observation(host_now(&cx).unwrap())
            .unwrap();
        let observation = ObservationControl::new(cx.clone(), authority).unwrap();
        let feed = AudioFeed::browser(observation.clone(), CHANNEL_BINDING).unwrap();
        let launches = Arc::new(AtomicUsize::new(0));
        let owner = Owner::new(profile(worker_image(), launches.clone()));
        assert_eq!(launches.load(Ordering::SeqCst), 0);
        let profile = owner.state.lock().unwrap().profile.take().unwrap();
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let exchange = async {
            join(
                async {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let configuration = next(&feed, &cx).await;
                    let mut checked = RecordIo {
                        write: &mut socket,
                        feed: &feed,
                        id: configuration.id(),
                    };
                    websocket::write_server_binary(&mut checked, configuration.bytes())
                        .await
                        .unwrap();
                    feed.browser_record_sent(configuration.id()).unwrap();
                    feed.browser_reply(&binary(&mut socket, true).await)
                        .unwrap();
                    let packet = next(&feed, &cx).await;
                    let captured = packet.captured_us().unwrap();
                    let canonical =
                        canonical::decode_packet(packet.bytes(), CHANNEL_BINDING).unwrap();
                    let mut timed = [0; wire::MAX_RECORD_BYTES];
                    let length = wire::encode_packet(
                        &canonical,
                        CHANNEL_BINDING,
                        captured,
                        captured + wire::MAX_PLAYOUT_AGE_US,
                        &mut timed,
                    )
                    .unwrap();
                    let mut checked = RecordIo {
                        write: &mut socket,
                        feed: &feed,
                        id: packet.id(),
                    };
                    websocket::write_server_binary(&mut checked, &timed[..length])
                        .await
                        .unwrap();
                    feed.browser_record_sent(packet.id()).unwrap();
                    feed.browser_reply(&binary(&mut socket, true).await)
                        .unwrap();
                    assert!(feed.browser_stopped());
                },
                async {
                    let mut socket = TcpStream::connect(address).await.unwrap();
                    let configuration = canonical::decode_configuration(
                        &binary(&mut socket, false).await,
                        CHANNEL_BINDING,
                    )
                    .unwrap();
                    assert_eq!(configuration.sample_rate, 48_000);
                    assert_eq!(configuration.frame_duration_ms, 20);
                    let mut ack = [0; canonical::AUDIO_CONFIGURED_RECORD_BYTES];
                    canonical::encode_configured(
                        &canonical::AudioConfigured {
                            direction: configuration.direction,
                            generation: configuration.generation,
                            accepted: true,
                            actual_channels: configuration.channels,
                            actual_sample_rate: configuration.sample_rate,
                            actual_frame_duration_ms: configuration.frame_duration_ms,
                        },
                        CHANNEL_BINDING,
                        &mut ack,
                    )
                    .unwrap();
                    websocket::write_ws_frame(&mut socket, 2, &ack, Some([1, 2, 3, 4]))
                        .await
                        .unwrap();
                    let timed = binary(&mut socket, false).await;
                    let packet = wire::decode_packet(&timed, CHANNEL_BINDING).unwrap();
                    assert_eq!(packet.packet.payload, &[0xf8, 0xff, 0xfe]);
                    assert_eq!(packet.packet.generation, configuration.generation);
                    assert_eq!(
                        packet.playout_deadline_us,
                        packet.captured_host_us + wire::MAX_PLAYOUT_AGE_US
                    );
                    let mut stop = [0; canonical::AUDIO_STOP_RECORD_BYTES];
                    canonical::encode_stop(
                        &canonical::AudioStop {
                            direction: AudioDirection::Downlink,
                            generation: configuration.generation,
                            reason: AudioStopReason::UserMute,
                        },
                        CHANNEL_BINDING,
                        &mut stop,
                    )
                    .unwrap();
                    websocket::write_ws_frame(&mut socket, 2, &stop, Some([4, 3, 2, 1]))
                        .await
                        .unwrap();
                    socket.flush().await.unwrap();
                },
            )
            .await
        };
        {
            let mut exchange = pin!(exchange);
            let mut source = pin!(AudioSource::new(profile, feed.clone()).serve());
            let now = host_now(&cx).unwrap().as_micros();
            let mut until = pin!(sleep_until(Time::from_nanos((now + 5_000_000) * 1000)));
            poll_fn(|task| {
                assert!(
                    until.as_mut().poll(task).is_pending(),
                    "bounded audio socket exchange timed out"
                );
                if let Poll::Ready(()) = exchange.as_mut().poll(task).map(drop) {
                    return Poll::Ready(());
                }
                assert!(source.as_mut().poll(task).is_pending());
                Poll::Pending
            })
            .await;
        }
        assert!(
            observation.check().is_ok(),
            "muting audio must preserve original observation"
        );
        assert_eq!(launches.load(Ordering::SeqCst), 1);
        owner.retire(&cx).await.unwrap();
        assert!(owner.reaped.load(Ordering::Acquire));
        assert!(
            owner.retirement.lock().unwrap().is_none(),
            "actual worker exit receipt was collected"
        );
        observation.revoke();
    });
}
