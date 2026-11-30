//! Waiting-consent ownership tests. Transport and authority fixtures are
//! explicit; these do not claim installed-tailnet or physical UI qualification.
use super::*;
use asupersync::{
    io::{AsyncWriteExt, duplex},
    runtime::RuntimeBuilder,
};
use fr_core::{
    authority::{AuthorityPolicy, SessionAuthority},
    ids::RemoteSessionId,
};
use std::sync::atomic::AtomicUsize;

fn authorized(cx: &Cx) -> Authorized {
    let mut authority = SessionAuthority::new(
        RemoteSessionId::from_raw(71),
        AuthorityPolicy::plan_defaults(),
    );
    authority.mark_capabilities_checked().unwrap();
    authority
        .authorize_observation(host_now(cx).unwrap())
        .unwrap();
    Authorized {
        control: ObservationControl::new(cx.clone(), authority).unwrap(),
        launch: Launch::new(
            std::path::Path::new("/unused/browser-capture"),
            ":0",
            None,
            fr_media::worker::Role::Capture,
            1,
        )
        .unwrap(),
        select: Box::new(|_, _| Err(())),
        cleanup: cx.clone(),
        supervise: Box::pin(std::future::pending()),
        adaptive_capture: None,
        audio: None,
    }
}

#[test]
fn close_or_early_application_bytes_prevent_a_pending_factory_poll() {
    for send_bytes in [false, true] {
        let runtime = RuntimeBuilder::current_thread()
            .enable_platform_reactor(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (mut server, mut peer) = duplex(32);
            if send_bytes {
                peer.write_all(&[1]).await.unwrap();
            }
            drop(peer);
            let calls = AtomicUsize::new(0);
            let result = authorize_guarded(&mut server, || Ok(()), async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(Reason::LocalApprovalDenied)
            })
            .await;
            assert!(result.is_err());
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        });
    }
}

struct ClosingRead(Arc<AtomicBool>);
impl AsyncRead for ClosingRead {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.0.load(Ordering::Acquire) {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }
}

#[test]
fn disconnect_or_revocation_during_positive_factory_poll_retires_its_authority() {
    for disconnect in [false, true] {
        let runtime = RuntimeBuilder::current_thread()
            .enable_platform_reactor(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            let cx = Cx::current().unwrap();
            let value = authorized(&cx);
            let original = value.control.clone();
            let closed = Arc::new(AtomicBool::new(false));
            let valid = Arc::new(AtomicBool::new(true));
            let mut stream = ClosingRead(closed.clone());
            let result = authorize_guarded(
                &mut stream,
                || {
                    if valid.load(Ordering::Acquire) {
                        Ok(())
                    } else {
                        Err(failed())
                    }
                },
                async {
                    if disconnect {
                        closed.store(true, Ordering::Release);
                    } else {
                        valid.store(false, Ordering::Release);
                    }
                    Ok(value)
                },
            )
            .await;
            assert!(result.is_err());
            assert!(
                original.check().is_err(),
                "a delivered yes cannot survive a simultaneous terminal condition"
            );
        });
    }
}

#[test]
fn connected_original_can_return_a_positive_factory_result_without_input() {
    let runtime = RuntimeBuilder::current_thread()
        .enable_platform_reactor(true)
        .build()
        .unwrap();
    runtime.block_on(async {
        let cx = Cx::current().unwrap();
        let value = authorized(&cx);
        let original = value.control.clone();
        let mut stream = ClosingRead(Arc::new(AtomicBool::new(false)));
        let result = authorize_guarded(&mut stream, || Ok(()), async { Ok(value) }).await;
        assert!(matches!(result, Ok(Ok(_))));
        assert!(original.check().is_ok());
        original.revoke();
    });
}

fn large_display() -> display_wire::Display {
    display_wire::Display {
        handle: 51,
        geometry: fr_core::ids::DisplayGeometryGeneration::INITIAL,
        x: -5120,
        y: 0,
        pixel_width: 5120,
        pixel_height: 2880,
        logical_width: 2560,
        logical_height: 1440,
        scale_numerator: 2,
        scale_denominator: 1,
        rotation: 0,
    }
}

fn picture_configuration(width: u32, height: u32) -> Configuration {
    Configuration {
        width,
        height,
        fps: 30,
        backend: fr_media::worker::Backend::Nvenc,
        bitrate: 8_000_000,
        max_access_unit_bytes: browser::limits().max_encoded_access_unit_bytes(),
        generation: fr_core::ids::CodecConfigurationGeneration::INITIAL,
    }
}

#[test]
fn private_browser_capture_honors_the_exact_canonical_selected_picture() {
    let offer = browser::with_scaled_picture(browser::offer(browser::limits())).unwrap();
    let selected = browser::select_picture(&offer, Some((1920, 1080))).unwrap();
    let display = large_display();
    assert!(check_configuration(&selected, display, picture_configuration(1920, 1080)).is_ok());
    for (width, height) in [
        (5120, 2880), // A native/shared substitute exceeds the explicit ceiling.
        (1280, 720),  // Even a smaller canonical picture changes the selected box.
        (1920, 1082),
        (1920, 1078),
        (1922, 1080),
    ] {
        assert!(
            check_configuration(&selected, display, picture_configuration(width, height)).is_err(),
            "{width}x{height}"
        );
    }
    let native = browser::select(&offer).unwrap();
    assert!(check_configuration(&native, display, picture_configuration(5120, 2880)).is_ok());
    assert!(check_configuration(&native, display, picture_configuration(1920, 1080)).is_err());
}

#[test]
fn fitted_capture_requires_the_original_display_contract_and_existing_resource_limits() {
    let offer = browser::with_scaled_picture(browser::offer(browser::limits())).unwrap();
    let selected = browser::select_picture(&offer, Some((1920, 1080))).unwrap();
    let display = large_display();
    let configuration = picture_configuration(1920, 1080);
    for missing in [
        display_wire::CAPABILITY,
        fr_wire::display::picture::CAPABILITY,
    ] {
        let mut invalid = selected.clone();
        invalid
            .capabilities
            .retain(|capability| capability.name != missing);
        assert!(check_configuration(&invalid, display, configuration).is_err());
    }
    let mut absent_box = selected.clone();
    absent_box.picture = None;
    assert!(check_configuration(&absent_box, display, configuration).is_err());
    assert!(
        check_configuration(
            &selected,
            display,
            Configuration {
                max_access_unit_bytes: configuration.max_access_unit_bytes + 1,
                ..configuration
            },
        )
        .is_err()
    );
    assert!(
        check_configuration(
            &selected,
            display,
            Configuration {
                fps: 0,
                ..configuration
            },
        )
        .is_err()
    );
    let mut limited = selected;
    limited.limits = limited.limits.negotiated(
        &fr_core::limits::ProtocolLimits::with_overrides(fr_core::limits::LimitOverrides {
            max_coded_pixels: Some(1920 * 1080 - 1),
            ..fr_core::limits::LimitOverrides::default()
        })
        .unwrap(),
    );
    assert!(check_configuration(&limited, display, configuration).is_err());
}
