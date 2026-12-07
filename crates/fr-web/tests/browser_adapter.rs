//! Portable canonical negotiation and ownership tests. Synthetic admitted host
//! records exercise client state; these tests do not qualify a live tailnet,
//! browser decoder, capture backend or actual desktop presentation.

use fr_web::adapter::{
    BrowserAdapterError as Error, BrowserAttempt, BrowserConnectionAdapter, MAX_BOOTSTRAP_BYTES,
    MAX_CONTROL_RECORD_BYTES,
};
use fr_wire::{
    input::InputDelivery,
    negotiation::{Role, browser},
    refusal::{self, Reason, Refused},
};

fn bootstrap(role: &str) -> serde_json::Value {
    serde_json::json!({
        "nonce_hex": "a5".repeat(32),
        "expires_in_ms": 15_000,
        "transport_profile": "wss_degraded_tcp_hol_dedicated",
        "profile_id": 3,
        "profile_version": 0,
        "role": role,
        "desktop_available": true,
    })
}

fn awaiting_host() -> (BrowserConnectionAdapter, BrowserAttempt) {
    let mut adapter = BrowserConnectionAdapter::new();
    let attempt = adapter.begin("observer", 1000).unwrap();
    adapter
        .accept_bootstrap(attempt, &bootstrap("observer").to_string(), 2000)
        .unwrap();
    adapter.client_hello(attempt, 3000).unwrap();
    (adapter, attempt)
}

fn refusal(message: Refused, binding: u32) -> Vec<u8> {
    let mut out = [0; 128];
    let length = refusal::encode(
        message,
        binding,
        MAX_CONTROL_RECORD_BYTES,
        &mut out,
        InputDelivery::Reliable,
    )
    .unwrap();
    out[..length].to_vec()
}

fn assert_no_authority(adapter: &BrowserConnectionAdapter) {
    let snapshot = adapter.snapshot();
    assert!(!snapshot.view_fresh);
    assert!(!snapshot.can_request_control);
    assert!(!snapshot.is_controlling);
}

#[test]
fn canonical_hello_uses_the_shared_wire_codec_and_never_opens_a_session() {
    for (role, wire_role) in [
        ("observer", Role::Observe),
        ("controller", Role::RequestControl),
    ] {
        let mut adapter = BrowserConnectionAdapter::new();
        let attempt = adapter.begin(role, 1000).unwrap();
        assert_eq!(attempt.get(), 1);
        let request: serde_json::Value =
            serde_json::from_str(adapter.bootstrap_request(attempt).unwrap()).unwrap();
        assert_eq!(request, serde_json::json!({ "role": role }));
        assert_eq!(adapter.snapshot().state_label, "bootstrapping");
        adapter
            .accept_bootstrap(attempt, &bootstrap(role).to_string(), 2000)
            .unwrap();
        assert_eq!(adapter.snapshot().state_label, "awaiting_transport");
        let bytes = adapter.client_hello(attempt, 3000).unwrap();
        let hello = browser::decode_hello(&bytes, MAX_CONTROL_RECORD_BYTES).unwrap();
        assert_eq!(hello.offer.role, wire_role);
        assert_eq!(hello.offer.versions, [0]);
        assert_eq!(hello.offer.profile, browser::WSS_PROFILE);
        assert_eq!(hello.offer.profile_version, browser::PROFILE_VERSION);
        assert_eq!(hello.nonce(), &[0xa5; 32]);
        assert_eq!(adapter.snapshot().state_label, "awaiting_host");
        assert_no_authority(&adapter);
    }
}

#[test]
fn unavailable_or_missing_capability_retires_without_retaining_nonce_or_peer_text() {
    for availability in [Some(false), None] {
        let mut adapter = BrowserConnectionAdapter::new();
        let attempt = adapter.begin("observer", 1000).unwrap();
        let mut response = serde_json::json!({
            "nonce_hex": "private-bearer-material",
            "refusal_code": "arbitrary-private-peer-text",
        });
        if let Some(available) = availability {
            response["desktop_available"] = available.into();
        }
        assert_eq!(
            adapter.accept_bootstrap(attempt, &response.to_string(), 2000),
            Err(Error::DesktopUnavailable)
        );
        assert_eq!(adapter.snapshot().attempt, None);
        assert_eq!(
            adapter.snapshot().refusal_code,
            Some("browser_session_unavailable")
        );
        assert_eq!(adapter.client_hello(attempt, 3000), Err(Error::Cancelled));
        let snapshot = serde_json::to_string(&adapter.snapshot()).unwrap();
        assert!(!snapshot.contains("private"));
        assert!(!snapshot.contains("nonce"));
        assert_no_authority(&adapter);
    }
}

#[test]
fn bootstrap_checks_profile_role_nonce_limits_and_unknown_authority_fields() {
    let cases = [
        (
            "profile_id",
            serde_json::json!(1),
            Error::UnsupportedProfile,
        ),
        (
            "profile_version",
            serde_json::json!(1),
            Error::UnsupportedProfile,
        ),
        (
            "role",
            serde_json::json!("controller"),
            Error::InvalidBootstrap,
        ),
        (
            "nonce_hex",
            serde_json::json!("0g".repeat(32)),
            Error::InvalidBootstrap,
        ),
        (
            "expires_in_ms",
            serde_json::json!(0),
            Error::InvalidBootstrap,
        ),
        (
            "expires_in_ms",
            serde_json::json!(15_001),
            Error::InvalidBootstrap,
        ),
        (
            "session_id_hex",
            serde_json::json!("ff".repeat(16)),
            Error::InvalidBootstrap,
        ),
        (
            "desktop_available",
            serde_json::json!("true"),
            Error::InvalidBootstrap,
        ),
    ];
    for (field, value, expected) in cases {
        let mut adapter = BrowserConnectionAdapter::new();
        let attempt = adapter.begin("observer", 1000).unwrap();
        let mut response = bootstrap("observer");
        response[field] = value;
        assert_eq!(
            adapter.accept_bootstrap(attempt, &response.to_string(), 2000),
            Err(expected)
        );
        assert_eq!(adapter.snapshot().attempt, None);
        assert_no_authority(&adapter);
    }
    let mut adapter = BrowserConnectionAdapter::new();
    let attempt = adapter.begin("observer", 1000).unwrap();
    assert_eq!(
        adapter.accept_bootstrap(
            attempt,
            r#"{"desktop_available":false,"desktop_available":true}"#,
            2000
        ),
        Err(Error::InvalidBootstrap)
    );
}

#[test]
fn stale_callbacks_cannot_change_replacement_state_even_with_regressed_time() {
    let (mut adapter, first) = awaiting_host();
    let second = adapter.begin("observer", 4000).unwrap();
    assert!(second.get() > first.get());
    let unchanged = adapter.snapshot();
    assert_eq!(
        adapter.accept_bootstrap(first, "invalid", 0),
        Err(Error::Cancelled)
    );
    assert_eq!(adapter.client_hello(first, 0), Err(Error::Cancelled));
    assert_eq!(
        adapter.receive_control(first, b"invalid", 0),
        Err(Error::Cancelled)
    );
    assert_eq!(
        adapter.lifecycle(first, "pagehide", 0),
        Err(Error::Cancelled)
    );
    assert_eq!(adapter.disconnect(first), Err(Error::Cancelled));
    assert_eq!(adapter.snapshot(), unchanged);
}

#[test]
fn bootstrap_expiry_uses_request_start_and_the_deadline_is_exclusive() {
    let mut adapter = BrowserConnectionAdapter::new();
    let attempt = adapter.begin("observer", 1_000_000).unwrap();
    let mut response = bootstrap("observer");
    response["expires_in_ms"] = 2000.into();
    adapter
        .accept_bootstrap(attempt, &response.to_string(), 2_999_999)
        .unwrap();
    adapter.client_hello(attempt, 2_999_999).unwrap();
    // The one-use hello consumed the original nonce while it was valid. The
    // subsequent negotiation retains the original attempt's ten-second bound.
    adapter.tick(attempt, 3_000_000).unwrap();
    assert_eq!(adapter.tick(attempt, 11_000_000), Err(Error::Expired));
    assert_eq!(adapter.snapshot().attempt, None);

    let attempt = adapter.begin("observer", 12_000_000).unwrap();
    assert_eq!(
        adapter.accept_bootstrap(attempt, &response.to_string(), 14_000_000),
        Err(Error::Expired)
    );
}

#[test]
fn progress_does_not_extend_the_overall_handshake_or_allow_time_regression() {
    let (mut adapter, attempt) = awaiting_host();
    adapter.tick(attempt, 9_000_000).unwrap();
    assert_eq!(adapter.tick(attempt, 10_001_000), Err(Error::Expired));
    let attempt = adapter.begin("observer", 11_000_000).unwrap();
    assert_eq!(adapter.tick(attempt, 10_999_999), Err(Error::InvalidClock));
    assert_eq!(
        adapter.snapshot().refusal_code,
        Some("browser_clock_invalid")
    );
}

#[test]
fn hello_is_issued_once_and_cannot_be_sent_before_positive_bootstrap() {
    let (mut adapter, attempt) = awaiting_host();
    assert_eq!(
        adapter.client_hello(attempt, 4000),
        Err(Error::InvalidState)
    );
    assert_eq!(adapter.snapshot().attempt, None);
    let attempt = adapter.begin("observer", 5000).unwrap();
    assert_eq!(
        adapter.client_hello(attempt, 6000),
        Err(Error::InvalidState)
    );
    assert_no_authority(&adapter);
}

#[test]
fn canonical_connection_refusal_preserves_its_typed_reason_and_retires_attempt() {
    let (mut adapter, attempt) = awaiting_host();
    let bytes = refusal(Refused::connection(Reason::RequiredCapability), 0);
    assert_eq!(
        adapter.receive_control(attempt, &bytes, 4000),
        Ok("host_required_capability_missing")
    );
    assert_eq!(adapter.snapshot().state_label, "refused");
    assert_eq!(adapter.snapshot().attempt, None);
    assert_eq!(
        adapter.snapshot().refusal_code,
        Some("host_required_capability_missing")
    );
    assert_no_authority(&adapter);
}

#[test]
fn pre_session_refusals_cannot_invent_operations_effects_or_channel_bindings() {
    let messages = [
        refusal(
            Refused {
                reason: Reason::Expired,
                operation: Some(9),
                stage: None,
            },
            0,
        ),
        refusal(Refused::connection(Reason::ControlUnavailable), 7),
        refusal(Refused::connection(Reason::DirectoryDisabled), 0),
    ];
    for bytes in messages {
        let (mut adapter, attempt) = awaiting_host();
        assert_eq!(
            adapter.receive_control(attempt, &bytes, 4000),
            Err(Error::InvalidControl)
        );
        assert_no_authority(&adapter);
    }
}

#[test]
fn malformed_control_and_oversized_input_are_terminal_bounded_refusals() {
    let valid = refusal(Refused::connection(Reason::RequiredCapability), 0);
    for length in 0..valid.len() {
        let (mut adapter, attempt) = awaiting_host();
        assert_eq!(
            adapter.receive_control(attempt, &valid[..length], 4000),
            Err(Error::InvalidControl)
        );
        assert_eq!(adapter.snapshot().attempt, None);
    }
    let (mut adapter, attempt) = awaiting_host();
    assert_eq!(
        adapter.receive_control(attempt, &vec![0; MAX_CONTROL_RECORD_BYTES + 1], 4000),
        Err(Error::MessageTooLarge)
    );
    let attempt = adapter.begin("observer", 5000).unwrap();
    assert_eq!(
        adapter.accept_bootstrap(attempt, &" ".repeat(MAX_BOOTSTRAP_BYTES + 1), 6000),
        Err(Error::MessageTooLarge)
    );
    assert_no_authority(&adapter);
}

#[test]
fn an_unimplemented_record_never_becomes_session_opened() {
    let mut adapter = BrowserConnectionAdapter::new();
    let attempt = adapter.begin("observer", 1000).unwrap();
    adapter
        .accept_bootstrap(attempt, &bootstrap("observer").to_string(), 2000)
        .unwrap();
    let echoed_hello = adapter.client_hello(attempt, 3000).unwrap();
    assert_eq!(
        adapter.receive_control(attempt, &echoed_hello, 4000),
        Err(Error::UnsupportedControl)
    );
    assert_no_authority(&adapter);
}

#[test]
fn lifecycle_reaches_shared_core_and_terminal_events_cannot_be_revived_by_late_work() {
    let (mut adapter, attempt) = awaiting_host();
    adapter.lifecycle(attempt, "focus_lost", 4000).unwrap();
    assert!(adapter.snapshot().visible);
    assert!(!adapter.snapshot().focused);
    adapter.lifecycle(attempt, "focus_gained", 5000).unwrap();
    assert!(adapter.snapshot().visible);
    assert!(adapter.snapshot().focused);
    assert_no_authority(&adapter);
    for event in ["hidden", "pagehide", "bfcache_restore"] {
        let (mut adapter, attempt) = awaiting_host();
        adapter.lifecycle(attempt, event, 8000).unwrap();
        assert_eq!(adapter.snapshot().state_label, "closed");
        assert_eq!(adapter.snapshot().attempt, None);
        assert!(!adapter.snapshot().visible);
        assert_eq!(
            adapter.lifecycle(attempt, "visible", 9000),
            Err(Error::Cancelled)
        );
        let replacement = adapter.begin("observer", 10_000).unwrap();
        adapter.lifecycle(replacement, "visible", 11_000).unwrap();
        assert_eq!(
            adapter.lifecycle(attempt, "bfcache_restore", 12_000),
            Err(Error::Cancelled)
        );
        assert_eq!(adapter.snapshot().attempt, Some(replacement.get()));
        assert_no_authority(&adapter);
    }
}

fn negotiation_record(message: &fr_wire::negotiation::Message) -> Vec<u8> {
    let mut out = [0; browser::MAX_RECORD];
    let n = browser::encode(message, out.len(), &mut out).unwrap();
    out[..n].to_vec()
}
fn desktop_binding() -> fr_wire::negotiation::ControlBinding {
    fr_wire::negotiation::ControlBinding {
        id: 7,
        host_boot: fr_core::ids::HostBootId::from_raw(11),
        os_session: fr_core::ids::OsSessionId::from_raw(12),
        remote_session: fr_core::ids::RemoteSessionId::from_raw(13),
    }
}
fn opened_desktop() -> (BrowserConnectionAdapter, BrowserAttempt) {
    use fr_wire::negotiation::Message;
    let (mut adapter, attempt) = awaiting_host();
    let host = browser::offer(fr_core::limits::ProtocolLimits::ABSOLUTE);
    adapter
        .receive_control(
            attempt,
            &negotiation_record(&Message::HostCapabilities(host.clone())),
            4000,
        )
        .unwrap();
    let selected_bytes = adapter.take_control(attempt, 4001).unwrap().unwrap();
    let Message::SelectedConfiguration(selected) =
        browser::decode(&selected_bytes, browser::MAX_RECORD, 0).unwrap()
    else {
        panic!("client must select the actual host intersection")
    };
    browser::check_selection(&selected, &host).unwrap();
    adapter.control_queued(attempt, 4002).unwrap();
    adapter
        .receive_control(
            attempt,
            &negotiation_record(&Message::SessionOpened {
                binding: desktop_binding(),
                selection: selected,
                observation_until_us: 500_000,
            }),
            5000,
        )
        .unwrap();
    let accepted = adapter.take_control(attempt, 5001).unwrap().unwrap();
    assert_eq!(
        browser::decode(&accepted, browser::MAX_RECORD, 7).unwrap(),
        Message::BindingAccepted { binding: 7 }
    );
    adapter.control_queued(attempt, 5002).unwrap();
    let clock = adapter.take_control(attempt, 5003).unwrap().unwrap();
    assert_eq!(
        browser::record_kind(&clock, browser::MAX_RECORD, 7).unwrap(),
        fr_wire::Kind::ClockProbe
    );
    adapter.control_queued(attempt, 5004).unwrap();
    assert_eq!(adapter.snapshot().state_label, "awaiting_media");
    assert_no_authority(&adapter);
    (adapter, attempt)
}
fn desktop_grant() -> browser::attachment::Grant {
    use fr_core::ids::{
        CodecConfigurationGeneration, DisplayGeometryGeneration, RecoveryGeneration,
        ViewportMappingGeneration,
    };
    browser::attachment::Grant {
        descriptor: browser::attachment::Descriptor {
            binding: fr_wire::decoder::Binding {
                parent: fr_wire::negotiation::ControlBinding {
                    id: 19,
                    ..desktop_binding()
                },
                display: 21,
                geometry: DisplayGeometryGeneration::INITIAL,
                configuration: CodecConfigurationGeneration::INITIAL,
                recovery: RecoveryGeneration::INITIAL,
                viewport: ViewportMappingGeneration::INITIAL,
            },
        },
        ticket: browser::attachment::Ticket([42; 32]),
        deadline_us: 500_000,
        byte_allowance: browser::MAX_VIDEO_CREDIT_BYTES,
        picture_allowance: browser::MAX_VIDEO_CREDIT_FRAMES,
        credit_epoch: 8,
    }
}
fn attachment_record(message: browser::attachment::Message) -> Vec<u8> {
    use fr_wire::input::InputDirection::HostToViewer;
    let mut out = [0; browser::attachment::GRANT_RECORD_BYTES];
    let n = browser::attachment::encode(
        message,
        desktop_binding(),
        &browser::limits(),
        &mut out,
        HostToViewer,
        InputDelivery::Reliable,
    )
    .unwrap();
    out[..n].to_vec()
}
fn ticketed_desktop() -> (BrowserConnectionAdapter, BrowserAttempt) {
    use browser::attachment::Message;
    let (mut adapter, attempt) = opened_desktop();
    select_desktop_display(&mut adapter, attempt);
    adapter
        .receive_control(
            attempt,
            &attachment_record(Message::Binding(desktop_grant().descriptor)),
            6000,
        )
        .unwrap();
    let accepted = adapter.take_control(attempt, 6001).unwrap().unwrap();
    assert_eq!(
        browser::attachment::decode(
            &accepted,
            desktop_binding(),
            7,
            &browser::limits(),
            fr_wire::input::InputDirection::ViewerToHost,
            InputDelivery::Reliable
        )
        .unwrap(),
        Message::Accepted(19)
    );
    adapter.control_queued(attempt, 6002).unwrap();
    adapter
        .receive_control(
            attempt,
            &attachment_record(Message::Ticket(desktop_grant())),
            7000,
        )
        .unwrap();
    assert!(adapter.needs_video());
    (adapter, attempt)
}

fn select_desktop_display(adapter: &mut BrowserConnectionAdapter, attempt: BrowserAttempt) {
    use fr_wire::{display, input::InputDirection};
    let binding = desktop_grant().descriptor.binding;
    let display = display::Display {
        handle: binding.display,
        geometry: binding.geometry,
        x: 0,
        y: 0,
        pixel_width: 320,
        pixel_height: 240,
        logical_width: 320,
        logical_height: 240,
        scale_numerator: 1,
        scale_denominator: 1,
        rotation: 0,
    };
    let catalog = display::Catalog::new(1, &[display], &browser::limits()).unwrap();
    let mut bytes = [0; display::MAX_CATALOG_BYTES];
    let length = display::encode(
        &display::Message::Catalog(catalog),
        desktop_binding(),
        &browser::limits(),
        &mut bytes,
        InputDirection::HostToViewer,
        InputDelivery::Reliable,
    )
    .unwrap();
    adapter
        .receive_control(attempt, &bytes[..length], 5500)
        .unwrap();
    let selection = adapter.take_control(attempt, 5501).unwrap().unwrap();
    assert_eq!(
        display::decode(
            &selection,
            desktop_binding(),
            &browser::limits(),
            InputDirection::ViewerToHost,
            InputDelivery::Reliable,
        )
        .unwrap(),
        display::Message::Select(catalog.selection(display.handle).unwrap())
    );
    adapter.control_queued(attempt, 5502).unwrap();
    assert_no_authority(adapter);
}

#[test]
fn media_binding_before_the_original_display_choice_is_refused() {
    let (mut adapter, attempt) = opened_desktop();
    assert_eq!(
        adapter.receive_control(
            attempt,
            &attachment_record(browser::attachment::Message::Binding(
                desktop_grant().descriptor,
            )),
            6000,
        ),
        Err(Error::InvalidDisplay)
    );
    assert!(!adapter.needs_video());
    assert_no_authority(&adapter);
}
#[test]
fn desktop_open_and_attachment_do_not_fabricate_decoder_or_input_readiness() {
    let (mut adapter, attempt) = ticketed_desktop();
    let attach = adapter.video_attach(attempt, 8000).unwrap();
    assert_eq!(
        browser::attachment::decode(
            &attach,
            desktop_binding(),
            19,
            &browser::limits(),
            fr_wire::input::InputDirection::ViewerToHost,
            InputDelivery::Reliable
        )
        .unwrap(),
        browser::attachment::Message::Attach(desktop_grant())
    );
    assert!(!adapter.needs_video());
    adapter
        .receive_video(
            attempt,
            &attachment_record(browser::attachment::Message::Attached(desktop_grant())),
            9000,
        )
        .unwrap();
    assert_eq!(adapter.snapshot().state_label, "awaiting_media");
    assert_no_authority(&adapter);
    assert_eq!(adapter.desktop_snapshot().retained_decoders, 0);
    assert!(adapter.take_video_chunk(attempt, 10_000).unwrap().is_none());
}
#[test]
fn observation_renewal_is_serviced_while_video_is_still_unattached() {
    use fr_wire::authority::{self, Message, Scope};
    let (mut adapter, attempt) = opened_desktop();
    let binding = authority::Binding {
        channel: 7,
        session: desktop_binding().remote_session,
    };
    let mut bytes = [0; authority::OBSERVATION_CHALLENGE_BYTES];
    let n = authority::encode(
        Message::Challenge {
            scope: Scope::Observation,
            nonce: 923,
            deadline_micros: 600_000,
        },
        binding,
        &browser::limits(),
        &mut bytes,
        fr_wire::input::InputDirection::HostToViewer,
        InputDelivery::Reliable,
    )
    .unwrap();
    adapter.receive_control(attempt, &bytes[..n], 6000).unwrap();
    let response = adapter.take_control(attempt, 6001).unwrap().unwrap();
    assert_eq!(
        authority::decode(
            &response,
            binding,
            &browser::limits(),
            fr_wire::input::InputDirection::ViewerToHost,
            InputDelivery::Reliable
        )
        .unwrap(),
        Message::Response {
            scope: Scope::Observation,
            nonce: 923
        }
    );
    adapter.control_queued(attempt, 6002).unwrap();
    assert_no_authority(&adapter);
}
#[test]
fn media_attachment_must_echo_the_entire_original_ticket_and_credit_epoch() {
    let (mut adapter, attempt) = ticketed_desktop();
    adapter.video_attach(attempt, 8000).unwrap();
    let mut changed = desktop_grant();
    changed.ticket.0[31] ^= 1;
    assert_eq!(
        adapter.receive_video(
            attempt,
            &attachment_record(browser::attachment::Message::Attached(changed)),
            9000
        ),
        Err(Error::InvalidMedia)
    );
    assert_eq!(adapter.snapshot().state_label, "refused");
    assert_no_authority(&adapter);
}
#[test]
fn media_ticket_replay_and_retired_auxiliary_callbacks_are_terminal() {
    let (mut adapter, attempt) = ticketed_desktop();
    assert!(
        adapter
            .receive_control(
                attempt,
                &attachment_record(browser::attachment::Message::Ticket(desktop_grant())),
                8000
            )
            .is_err()
    );
    let replacement = adapter.begin("observer", 9000).unwrap();
    let snapshot = adapter.snapshot();
    assert_eq!(
        adapter.receive_video(attempt, b"bad", 0),
        Err(Error::Cancelled)
    );
    assert_eq!(adapter.snapshot(), snapshot);
    assert_eq!(adapter.snapshot().attempt, Some(replacement.get()));
}

fn awaiting_picture_host(width: u32, height: u32) -> (BrowserConnectionAdapter, BrowserAttempt) {
    let mut adapter = BrowserConnectionAdapter::new();
    let attempt = adapter.begin("observer", 1000).unwrap();
    adapter
        .request_picture(attempt, width, height, 1001)
        .unwrap();
    adapter
        .accept_bootstrap(attempt, &bootstrap("observer").to_string(), 2000)
        .unwrap();
    let hello = adapter.client_hello(attempt, 3000).unwrap();
    let hello = browser::decode_hello(&hello, MAX_CONTROL_RECORD_BYTES).unwrap();
    assert!(fr_wire::display::picture::selected(
        &hello.offer.capabilities
    ));
    (adapter, attempt)
}
#[test]
fn picture_preference_is_bounded_frozen_at_hello_and_reset_for_a_new_attempt() {
    let mut adapter = BrowserConnectionAdapter::new();
    let attempt = adapter.begin("observer", 1000).unwrap();
    let most = browser::limits().max_dimension_pixels();
    for (width, height) in [
        (0, 720),
        (1280, 0),
        (63, 720),
        (1280, most + 1),
        (u32::MAX, 720),
    ] {
        assert_eq!(
            adapter.request_picture(attempt, width, height, 1000),
            Err(Error::InvalidPicture)
        );
        assert_eq!(adapter.snapshot().requested_picture, None);
    }
    adapter.request_picture(attempt, 1280, 720, 1001).unwrap();
    adapter
        .accept_bootstrap(attempt, &bootstrap("observer").to_string(), 2000)
        .unwrap();
    adapter.client_hello(attempt, 3000).unwrap();
    assert_eq!(
        adapter.request_picture(attempt, 1920, 1080, 3001),
        Err(Error::InvalidState)
    );
    let request = adapter.snapshot().requested_picture.unwrap();
    assert_eq!((request.width, request.height), (1280, 720));
    let next = adapter.begin("observer", 4000).unwrap();
    assert_eq!(adapter.snapshot().requested_picture, None);
    assert_eq!(adapter.snapshot().picture, None);
    assert_eq!(
        adapter.request_picture(attempt, 1280, 720, u64::MAX),
        Err(Error::Cancelled)
    );
    assert_eq!(adapter.snapshot().attempt, Some(next.get()));
}
#[test]
fn requested_picture_refuses_an_older_host_before_any_media_or_native_allocation() {
    let (mut adapter, attempt) = awaiting_picture_host(1280, 720);
    let host = browser::offer(fr_core::limits::ProtocolLimits::ABSOLUTE);
    assert_eq!(
        adapter.receive_control(
            attempt,
            &negotiation_record(&fr_wire::negotiation::Message::HostCapabilities(host)),
            4000,
        ),
        Err(Error::PictureUnavailable)
    );
    assert_eq!(
        adapter.snapshot().refusal_code,
        Some("browser_picture_unavailable")
    );
    assert_eq!(adapter.snapshot().picture, None);
    assert_eq!(adapter.desktop_snapshot().retained_decoders, 0);
    assert_eq!(adapter.desktop_snapshot().inflight_frames, 0);
}
#[test]
fn supported_picture_selection_carries_the_original_ceiling_before_display_discovery() {
    use fr_wire::negotiation::Message;
    let (mut adapter, attempt) = awaiting_picture_host(1920, 1080);
    let host =
        browser::with_scaled_picture(browser::offer(fr_core::limits::ProtocolLimits::ABSOLUTE))
            .unwrap();
    adapter
        .receive_control(
            attempt,
            &negotiation_record(&Message::HostCapabilities(host.clone())),
            4000,
        )
        .unwrap();
    let bytes = adapter.take_control(attempt, 4001).unwrap().unwrap();
    let Message::SelectedConfiguration(selected) =
        browser::decode(&bytes, browser::MAX_RECORD, 0).unwrap()
    else {
        panic!("selected configuration required");
    };
    assert_eq!(selected.picture, Some((1920, 1080)));
    browser::check_selection(&selected, &host).unwrap();
    assert_eq!(
        adapter.snapshot().picture,
        None,
        "selection is not actual configuration"
    );
    assert_eq!(adapter.snapshot().attempt, Some(attempt.get()));
    assert_no_authority(&adapter);
}

#[test]
fn only_the_exact_observer_busy_response_is_retryable() {
    let response = serde_json::json!({
        "transport_profile": "wss_degraded_tcp_hol_dedicated",
        "profile_id": 3,
        "profile_version": 0,
        "role": "observer",
        "desktop_available": false,
        "refusal_code": "browser_session_busy",
    });
    let mut adapter = BrowserConnectionAdapter::new();
    let attempt = adapter.begin("observer", 1000).unwrap();
    assert_eq!(
        adapter.accept_bootstrap(attempt, &response.to_string(), 2000),
        Err(Error::HostBusy)
    );
    assert_eq!(
        adapter.snapshot().refusal_code,
        Some("browser_session_busy")
    );
    assert_no_authority(&adapter);
    assert_eq!(adapter.client_hello(attempt, 3000), Err(Error::Cancelled));

    for (field, value) in [
        ("role", serde_json::json!("controller")),
        ("profile_id", serde_json::json!(1)),
        ("profile_version", serde_json::json!(1)),
        ("transport_profile", serde_json::json!("unknown")),
        ("nonce_hex", serde_json::json!("a5".repeat(32))),
        ("expires_in_ms", serde_json::json!(15_000)),
    ] {
        let mut invalid = response.clone();
        invalid[field] = value;
        let mut adapter = BrowserConnectionAdapter::new();
        let attempt = adapter.begin("observer", 1000).unwrap();
        assert_eq!(
            adapter.accept_bootstrap(attempt, &invalid.to_string(), 2000),
            Err(Error::InvalidBootstrap)
        );
        assert_no_authority(&adapter);
    }

    let mut adapter = BrowserConnectionAdapter::new();
    let attempt = adapter.begin("controller", 1000).unwrap();
    assert_eq!(
        adapter.accept_bootstrap(attempt, &response.to_string(), 2000),
        Err(Error::InvalidBootstrap)
    );
    let mut adapter = BrowserConnectionAdapter::new();
    let attempt = adapter.begin("observer", 1000).unwrap();
    let mut unavailable = response;
    unavailable["refusal_code"] = serde_json::json!("browser_session_unavailable");
    assert_eq!(
        adapter.accept_bootstrap(attempt, &unavailable.to_string(), 2000),
        Err(Error::DesktopUnavailable)
    );
}
