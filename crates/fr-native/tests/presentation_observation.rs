#![cfg(all(target_os = "linux", feature = "linux-media"))]
//! Real confined X11 submission/readback with a parent-owned sealed deadline.
//! This isolates the production native boundary; it is not network/scanout evidence.
#[allow(dead_code)]
#[path = "presentation_support/mod.rs"]
mod support;
use fr_core::limits::ProtocolLimits;
use fr_native::{NativeError, X11Surface};
use std::{
    ffi::{c_int, c_void},
    io::{BufRead, BufReader, Read, Write},
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
    process::{Child, Command, Stdio},
    ptr::NonNull,
    sync::mpsc,
    time::{Duration, Instant},
};
use support::{Server, picture};

unsafe extern "C" {
    fn fr_observation_owner_new(out: *mut *mut c_void) -> c_int;
    fn fr_observation_owner_free(owner: *mut c_void);
    fn fr_observation_sample(out: *mut u64) -> c_int;
    fn fr_observation_publish(owner: *mut c_void, before: u64, at: u64, until: u64) -> c_int;
    fn fr_observation_stop(owner: *mut c_void);
    fn fr_observation_duplicate(owner: *const c_void) -> c_int;
}
struct Observation {
    owner: NonNull<c_void>,
    descriptor: OwnedFd,
    clock: Instant,
}
impl Observation {
    fn new() -> Self {
        let mut owner = std::ptr::null_mut();
        // SAFETY: one writable output receives ownership of the production C owner.
        assert_eq!(unsafe { fr_observation_owner_new(&raw mut owner) }, 1);
        let owner = NonNull::new(owner).unwrap();
        // SAFETY: live C owner returns a new independently owned descriptor.
        let descriptor = unsafe { fr_observation_duplicate(owner.as_ptr()) };
        assert!(descriptor >= 0);
        Self {
            owner,
            // SAFETY: successful native duplication transfers this exact fd.
            descriptor: unsafe { OwnedFd::from_raw_fd(descriptor) },
            clock: Instant::now(),
        }
    }
    fn publish(&self, remaining: Duration) -> bool {
        let mut before = 0;
        // SAFETY: valid scalar output, sampled before the test's original clock.
        assert_eq!(unsafe { fr_observation_sample(&raw mut before) }, 1);
        let at = u64::try_from(self.clock.elapsed().as_micros()).unwrap();
        let until = at
            .checked_add(u64::try_from(remaining.as_micros()).unwrap())
            .unwrap();
        // SAFETY: the test serializes publication on its unique original owner.
        unsafe { fr_observation_publish(self.owner.as_ptr(), before, at, until) != 0 }
    }
    fn stop(&self) {
        // SAFETY: live owner, production terminal atomic stop.
        unsafe { fr_observation_stop(self.owner.as_ptr()) };
    }
}
impl Drop for Observation {
    fn drop(&mut self) {
        // SAFETY: unique owner; C stops before releasing mapping/descriptor.
        unsafe { fr_observation_owner_free(self.owner.as_ptr()) };
    }
}
struct ChildOwner(Child);
impl Drop for ChildOwner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn wait_marker(receive: &mpsc::Receiver<String>, marker: &str) {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let line = receive
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .unwrap();
        if line.ends_with(marker) {
            break;
        }
    }
}
fn observation_child() {
    let display = std::env::var("DISPLAY").unwrap();
    let target = fr_media::worker::presentation::X11Target::new(
        std::env::var("FR_OBSERVATION_WINDOW")
            .unwrap()
            .parse()
            .unwrap(),
        64,
        64,
    )
    .unwrap();
    let parent = std::env::var("FR_OBSERVATION_PARENT")
        .unwrap()
        .parse()
        .unwrap();
    let descriptor = std::env::var("FR_OBSERVATION_FD").unwrap().parse().unwrap();
    let mut renderer =
        X11Surface::present_in(Some(&display), target, ProtocolLimits::ABSOLUTE).unwrap();
    renderer.bind_observation(parent, descriptor).unwrap();
    let (stdin, stdout, stderr) = (std::io::stdin(), std::io::stdout(), std::io::stderr());
    renderer
        .confine_decoder_process(stdin.as_fd(), stdout.as_fd(), stderr.as_fd())
        .unwrap();
    // Mapping was bound before confinement; no file opening permission is added.
    assert_eq!(
        std::fs::File::open("/etc/passwd")
            .err()
            .unwrap()
            .raw_os_error(),
        Some(1)
    );
    let frame = picture(137);
    renderer.present(&frame).unwrap();
    println!("OBS:ready");
    stdout.lock().flush().unwrap();
    loop {
        match renderer.wait_for_presentation_input(stdin.as_fd()) {
            Ok(false) => {
                if renderer.maintain_presentation().unwrap().repainted {
                    println!("OBS:repainted");
                    stdout.lock().flush().unwrap();
                }
            }
            Err(NativeError::ObservationEnded) => break,
            other => panic!("unexpected idle result: {other:?}"),
        }
    }
    let retired = renderer.transfer_statistics().unwrap();
    assert_eq!(retired.retained_bytes, 0);
    assert_eq!(renderer.present(&frame), Err(NativeError::ObservationEnded));
    assert_eq!(
        renderer.present_regions(&frame, &[[0, 0, 32, 64], [32, 0, 32, 64]]),
        Err(NativeError::ObservationEnded)
    );
    assert_eq!(
        renderer.maintain_presentation(),
        Err(NativeError::ObservationEnded)
    );
    assert_eq!(
        renderer.snapshot().err(),
        Some(NativeError::ObservationEnded)
    );
    assert_eq!(renderer.transfer_statistics().unwrap(), retired);
    drop(renderer);
    println!("OBS:stopped");
    stdout.lock().flush().unwrap();
}

#[test]
fn original_observation_retires_confined_idle_canvas_without_parent_progress() {
    if std::env::var("FR_OBSERVATION_WINDOW").is_ok() {
        observation_child();
        return;
    }
    for revoke in [false, true] {
        let server = Server::start();
        let mut window = server.window();
        let target = window.presentation_target().unwrap();
        let observation = Observation::new();
        assert!(observation.publish(Duration::from_secs(10)));
        let mut child = ChildOwner(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "original_observation_retires_confined_idle_canvas_without_parent_progress",
                    "--nocapture",
                ])
                .env("DISPLAY", &server.name)
                .env("FR_OBSERVATION_WINDOW", target.window().to_string())
                .env("FR_OBSERVATION_PARENT", std::process::id().to_string())
                .env(
                    "FR_OBSERVATION_FD",
                    observation.descriptor.as_raw_fd().to_string(),
                )
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        );
        let stdout = child.0.stdout.take().unwrap();
        let (send, receive) = mpsc::sync_channel(16);
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        wait_marker(&receive, "OBS:ready");
        assert_eq!(window.snapshot().unwrap().pixels(), picture(137).pixels());
        // Live Expose still repairs the exact retained image.
        server.clear(target.window(), 2);
        wait_marker(&receive, "OBS:repainted");
        assert_eq!(window.snapshot().unwrap().pixels(), picture(137).pixels());
        if revoke {
            observation.stop();
        } else {
            assert!(observation.publish(Duration::from_millis(75)));
            // No original-owner/UI tick, command byte, or X event during expiry.
            std::thread::sleep(Duration::from_millis(150));
        }
        wait_marker(&receive, "OBS:stopped");
        assert!(!observation.publish(Duration::from_secs(10)));
        // The frozen UI parent can remain mapped: the decoder's own child canvas
        // has been destroyed and cannot repaint stale pixels on a later Expose.
        server.clear(target.window(), 2);
        assert_eq!(window.snapshot().unwrap().pixels(), picture(0).pixels());
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(receive);
        reader.join().unwrap();
    }
}

#[test]
fn actual_worker_retires_on_partial_command_and_blocked_snapshot_reply() {
    use fr_core::ids::{CodecConfigurationGeneration, RecoveryGeneration};
    use fr_media::{
        access_unit::{EncodedAccessUnit, FrameId, FrameKind},
        hevc::HevcGuard,
        worker::{
            Backend, Configuration, HEADER_BYTES, Header, Identity, Kind, Record,
            presentation_snapshot::Stamp, unit_payload,
        },
    };
    use fr_native::{EncodeBackend, HevcEncoder};
    unsafe extern "C" {
        fn fcntl(descriptor: c_int, command: c_int, ...) -> c_int;
    }
    const F_SETPIPE_SZ: c_int = 1031;
    let limits = ProtocolLimits::ABSOLUTE;
    for partial_command in [false, true] {
        let server = Server::start();
        let mut ui = server.window();
        let target = ui.presentation_target().unwrap();
        let configuration = Configuration {
            width: 64,
            height: 64,
            fps: 30,
            backend: Backend::SoftwareExplicit,
            bitrate: 1_000_000,
            max_access_unit_bytes: 1_048_576,
            generation: CodecConfigurationGeneration::INITIAL,
        };
        let mut encoder = HevcEncoder::new(
            configuration.codec().unwrap(),
            limits,
            EncodeBackend::SoftwareExplicit,
            u32::from(configuration.fps),
            configuration.bitrate,
        )
        .unwrap();
        encoder
            .submit(&picture(137), FrameId::FIRST, 0, true)
            .unwrap();
        let encoded = encoder.poll_output().unwrap();
        let recovery = RecoveryGeneration::from_raw(7);
        let unit = EncodedAccessUnit::new(
            &limits,
            encoded.frame(),
            FrameKind::Idr { recovery },
            encoded.config_generation(),
            encoded.capture_micros(),
            encoded.into_bytes(),
        )
        .unwrap();
        let mut admission = HevcGuard::new(configuration.codec().unwrap(), limits, 4).unwrap();
        admission
            .validate_length_prefixed(unit.bytes(), true)
            .unwrap();
        let record = admission.decoder_record().unwrap();
        let observation = Observation::new();
        assert!(observation.publish(Duration::from_secs(10)));
        let mut child = ChildOwner(
            Command::new(env!("CARGO_BIN_EXE_fr-media-worker"))
                .env_clear()
                .env("DISPLAY", &server.name)
                .arg("--present")
                .arg("--parent-pid")
                .arg(std::process::id().to_string())
                .arg("--observation-fd")
                .arg(observation.descriptor.as_raw_fd().to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        );
        let mut input = child.0.stdin.take().unwrap();
        let mut output = child.0.stdout.take().unwrap();
        // SAFETY: this is the test's exact anonymous reply pipe. A 16KiB snapshot
        // must backpressure its 4KiB capacity; no fd or payload is substituted.
        assert_eq!(
            unsafe { fcntl(output.as_raw_fd(), F_SETPIPE_SZ, 4096) },
            4096
        );
        for (sequence, kind, body, expected) in [
            (
                0,
                Kind::ConfigurePresentation,
                target.encode_decoder(configuration, &record).unwrap(),
                Kind::PresentationReady,
            ),
            (
                1,
                Kind::Present,
                unit_payload(&unit).unwrap(),
                Kind::Presented,
            ),
        ] {
            let identity = Identity { epoch: 9, sequence };
            Record::new(kind, identity, body, &limits)
                .unwrap()
                .write(&mut input, &limits)
                .unwrap();
            let reply = Record::read(&mut output, &limits).unwrap().unwrap();
            assert_eq!(reply.header.identity, identity);
            assert_eq!(reply.header.kind, expected);
        }
        assert_ne!(ui.snapshot().unwrap().pixels(), picture(0).pixels());
        let expected = Stamp {
            frame: unit.frame(),
            configuration: unit.config_generation(),
            recovery,
        };
        let request = Record::new(
            Kind::ReadPresentation,
            Identity {
                epoch: 9,
                sequence: 2,
            },
            expected.encode().to_vec(),
            &limits,
        )
        .unwrap();
        if partial_command {
            // Keep the writer alive after only one header byte. The worker must
            // re-enter original admission while Record::read waits for the rest.
            input
                .write_all(&request.header.encode(&limits).unwrap()[..1])
                .unwrap();
        } else {
            request.write(&mut input, &limits).unwrap();
            let mut header = [0; HEADER_BYTES];
            output.read_exact(&mut header).unwrap();
            let header = Header::decode(&header, &limits).unwrap();
            assert_eq!(header.kind, Kind::PresentationPixels);
            assert!(header.length > 4096);
            // Stop reading after its header. The genuine production reply must
            // fill this pipe and reach the guarded nonblocking partial-write path.
        }
        assert!(observation.publish(Duration::from_millis(75)));
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert_eq!(status.code(), Some(2));
                break;
            }
            assert!(
                Instant::now() < until,
                "blocked private IPC pinned the decoder"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!observation.publish(Duration::from_secs(10)));
        assert_eq!(ui.snapshot().unwrap().pixels(), picture(0).pixels());
    }
}
