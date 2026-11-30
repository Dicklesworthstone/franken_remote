//! Actual startup bytes for the profile used by the desktop executable.
use fr_client::{
    native::{control_offer, observation_offer},
    startup::{Error, Startup},
};
use fr_core::ids::{HostBootId, OsSessionId, RemoteSessionId};
use fr_wire::{
    attachment, clock, control, decoder, display,
    negotiation::{self, ControlBinding, Message, Offer, Role, Selection},
    presented, quality_decision, receiver_metrics, recovery_request,
};

#[test]
fn linux_send_text_with_playback_clipboard_and_duplex_keeps_all_requested_channels() {
    use fr_client::native::control_offer_with_duplex;
    use fr_core::input_submission::Capability;

    let original = control_offer_with_duplex(true, true);
    assert_eq!(original.capabilities.len(), negotiation::MAX_CAPABILITIES);
    let configured = control::with_committed_text(original.clone()).unwrap();
    let encoded = bytes(&Message::ClientHello(configured.clone()));
    assert_eq!(
        negotiation::decode(&encoded, negotiation::MAX_RECORD, 0).unwrap(),
        Message::ClientHello(configured.clone())
    );
    let selection = configured.select().unwrap();
    assert!(control::requestable(&selection.capabilities).contains(Capability::Text));
    assert!(fr_wire::audio_control::downlink_selected(&selection));
    assert!(fr_wire::files::duplex_selected(&selection));
    assert_eq!(configured.limits, original.limits);
    for cap in &original.capabilities {
        assert_eq!(
            configured.capabilities.contains(cap),
            cap.name != receiver_metrics::CAPABILITY
        );
    }
    let legacy = original.intersect(&configured).unwrap().select().unwrap();
    assert!(!control::requestable(&legacy.capabilities).contains(Capability::Text));
    assert!(fr_wire::audio_control::downlink_selected(&legacy));
    assert!(fr_wire::files::duplex_selected(&legacy));

    // A peer's mandatory or unknown-version metrics boundary is never a free slot.
    for (required, version) in [(true, receiver_metrics::VERSION), (false, 2)] {
        let mut pinned = original.clone();
        let metrics = pinned
            .capabilities
            .iter_mut()
            .find(|cap| cap.name == receiver_metrics::CAPABILITY)
            .unwrap();
        metrics.required = required;
        metrics.version = version;
        assert_eq!(
            control::with_committed_text(pinned),
            Err(negotiation::Error::Invalid)
        );
    }
}

#[test]
fn explicit_mac_pixel_scroll_fits_all_current_clipboard_file_profiles_and_keeps_legacy_control() {
    use fr_client::native::{
        control_offer_with_auxiliary, control_offer_with_download, control_offer_with_duplex,
    };
    use fr_core::input_submission::Capability;
    for clipboard in [false, true] {
        for original in [
            control_offer_with_auxiliary(clipboard, false, false),
            control_offer_with_auxiliary(clipboard, true, false),
            control_offer_with_download(clipboard, false),
            control_offer_with_duplex(clipboard, false),
        ] {
            assert!(
                !original
                    .capabilities
                    .iter()
                    .any(|cap| cap.name == control::PIXEL_SCROLL_CAPABILITY)
            );
            let precise = control::with_pixel_scroll(original.clone()).unwrap();
            precise.validate().unwrap();
            assert!(precise.capabilities.len() <= negotiation::MAX_CAPABILITIES);
            assert_eq!(precise.limits, original.limits);
            for cap in &original.capabilities {
                // Clipboard plus both file directions reaches the original
                // ceiling. Only the documented optional fallbacks may yield;
                // input, clipboard and file boundaries remain exact.
                let may_yield = !cap.required
                    && [
                        quality_decision::CAPABILITY,
                        attachment::BULK_RECORD_CAPABILITY,
                        attachment::credit::CAPABILITY,
                    ]
                    .contains(&cap.name.as_str());
                assert!(may_yield || precise.capabilities.contains(cap));
            }
            assert_eq!(
                precise
                    .capabilities
                    .iter()
                    .any(|cap| cap.name == attachment::CLIPBOARD_CAPABILITY),
                clipboard
            );
            let bytes = bytes(&Message::ClientHello(precise.clone()));
            assert_eq!(
                negotiation::decode(&bytes, negotiation::MAX_RECORD, 0).unwrap(),
                Message::ClientHello(precise.clone())
            );
            let expected_legacy: Vec<_> = precise
                .capabilities
                .iter()
                .filter(|cap| cap.name != control::PIXEL_SCROLL_CAPABILITY)
                .cloned()
                .collect();
            for legacy in [
                original.intersect(&precise).unwrap(),
                precise.intersect(&original).unwrap(),
            ] {
                assert_eq!(legacy.capabilities, expected_legacy);
                let requestable = control::requestable(&legacy.capabilities);
                assert!(!requestable.contains(Capability::PixelScroll));
                assert!(requestable.contains(Capability::LineScroll));
            }
            let selected = precise.intersect(&precise).unwrap();
            assert!(control::requestable(&selected.capabilities).contains(Capability::PixelScroll));
        }
    }
    assert!(control::with_pixel_scroll(observation_offer()).is_err());
}

#[test]
fn committed_unicode_offer_roundtrips_and_keeps_legacy_control() {
    use fr_client::native::control_offer_with_text;
    use fr_core::input_submission::Capability;

    let original = control_offer();
    let text = control_offer_with_text().unwrap();
    assert_eq!(text.role, Role::RequestControl);
    assert_eq!(text.limits, original.limits);
    assert!(text.capabilities.len() <= negotiation::MAX_CAPABILITIES);
    assert!(
        original
            .capabilities
            .iter()
            .filter(|cap| cap.required)
            .all(|cap| text.capabilities.contains(cap))
    );
    assert!(text.capabilities.iter().any(|cap| {
        cap.name == control::TEXT_CAPABILITY
            && cap.version == control::TEXT_VERSION
            && !cap.required
    }));
    let encoded = bytes(&Message::ClientHello(text.clone()));
    assert_eq!(
        negotiation::decode(&encoded, negotiation::MAX_RECORD, 0).unwrap(),
        Message::ClientHello(text.clone())
    );

    let mut different_version = text.clone();
    different_version
        .capabilities
        .iter_mut()
        .find(|cap| cap.name == control::TEXT_CAPABILITY)
        .unwrap()
        .version = control::TEXT_VERSION + 1;
    for host in [original, different_version] {
        for selected in [
            host.intersect(&text).unwrap(),
            text.intersect(&host).unwrap(),
        ] {
            let allowed = control::requestable(&selected.capabilities);
            assert!(!allowed.contains(Capability::Text));
            for capability in [
                Capability::Keys,
                Capability::Absolute,
                Capability::Buttons,
                Capability::LineScroll,
            ] {
                assert!(allowed.contains(capability), "{capability:?}");
            }
        }
    }
    let selected = text.intersect(&text).unwrap();
    assert!(control::requestable(&selected.capabilities).contains(Capability::Text));
    assert!(
        observation_offer()
            .capabilities
            .iter()
            .all(|cap| cap.name != control::TEXT_CAPABILITY)
    );
}

fn bytes(message: &Message) -> Vec<u8> {
    let mut bytes = vec![0; negotiation::MAX_RECORD];
    let n = negotiation::encode(message, negotiation::MAX_RECORD, &mut bytes).unwrap();
    bytes.truncate(n);
    bytes
}
fn binding() -> ControlBinding {
    ControlBinding {
        id: 7,
        host_boot: HostBootId::from_raw(11),
        os_session: OsSessionId::from_raw(12),
        remote_session: RemoteSessionId::from_raw(13),
    }
}
fn selection(host: &Offer) -> (Startup, Selection) {
    let host = host.intersect(&observation_offer()).unwrap();
    let mut startup = Startup::new(observation_offer(), 10, 10_000).unwrap();
    assert_eq!(
        negotiation::decode(
            startup.pending(10).unwrap().unwrap(),
            negotiation::MAX_RECORD,
            0
        )
        .unwrap(),
        Message::ClientHello(observation_offer())
    );
    startup.sent(11).unwrap();
    startup
        .receive(&bytes(&Message::HostCapabilities(host)), 12)
        .unwrap();
    let Message::SelectedConfiguration(selected) = negotiation::decode(
        startup.pending(13).unwrap().unwrap(),
        negotiation::MAX_RECORD,
        0,
    )
    .unwrap() else {
        panic!("expected selected configuration")
    };
    startup.sent(14).unwrap();
    (startup, selected)
}
fn opened(selection: Selection) -> Message {
    Message::SessionOpened {
        binding: binding(),
        selection,
        observation_until_us: 1_000_000,
    }
}
#[test]
fn shipped_profile_is_observation_only_with_mandatory_bootstrap_and_optional_recovery() {
    let offer = observation_offer();
    offer.validate().unwrap();
    assert_eq!(offer.role, Role::Observe);
    assert_eq!(offer.capabilities.len(), 10);
    for name in [
        display::CAPABILITY,
        decoder::CAPABILITY,
        attachment::CAPABILITY,
        attachment::DELIVERY_CAPABILITY,
        clock::CAPABILITY,
    ] {
        let cap = offer.capabilities.iter().find(|c| c.name == name).unwrap();
        assert!(cap.required);
        assert_eq!(cap.version, 1);
    }
    for name in [
        receiver_metrics::CAPABILITY,
        quality_decision::CAPABILITY,
        recovery_request::CAPABILITY,
        fr_wire::cursor::CAPABILITY,
        attachment::credit::CAPABILITY,
    ] {
        let cap = offer.capabilities.iter().find(|c| c.name == name).unwrap();
        assert!(!cap.required);
        assert_eq!(cap.version, 1);
    }
    assert!(offer.capabilities.iter().all(|c| !c.name.contains("input")
        && !c.name.contains("clipboard")
        && !c.name.contains("audio")
        && !c.name.contains("file")));
}
#[test]
fn all_four_optional_intersections_complete_the_real_startup_without_a_control_grant() {
    for metrics in [false, true] {
        for recovery in [false, true] {
            let mut host = observation_offer();
            host.capabilities.retain(|c| {
                (metrics || c.name != receiver_metrics::CAPABILITY)
                    && (recovery || c.name != recovery_request::CAPABILITY)
            });
            let (mut startup, selected) = selection(&host);
            assert_eq!(selected.role, Role::Observe);
            assert_eq!(
                selected
                    .capabilities
                    .iter()
                    .any(|c| c.name == receiver_metrics::CAPABILITY),
                metrics
            );
            assert_eq!(
                selected
                    .capabilities
                    .iter()
                    .any(|c| c.name == recovery_request::CAPABILITY),
                recovery
            );
            startup
                .receive(&bytes(&opened(selected.clone())), 15)
                .unwrap();
            assert!(!startup.is_complete());
            startup.bound(7, 16).unwrap();
            startup.sent(17).unwrap();
            assert_eq!(startup.finish(18).unwrap().selection, selected);
        }
    }
}
#[test]
fn incompatible_optional_versions_are_not_selected_or_emitted_as_supported() {
    let mut host = observation_offer();
    for cap in host.capabilities.iter_mut().filter(|c| !c.required) {
        cap.version += 1;
    }
    let (_, selected) = selection(&host);
    assert_eq!(selected.capabilities.len(), 5);
    host.capabilities
        .iter_mut()
        .find(|c| c.name == recovery_request::CAPABILITY)
        .unwrap()
        .required = true;
    let mut startup = Startup::new(observation_offer(), 0, 10_000).unwrap();
    startup.sent(1).unwrap();
    assert_eq!(
        startup.receive(&bytes(&Message::HostCapabilities(host)), 2),
        Err(Error::Protocol(negotiation::Error::RequiredCapability))
    );
    assert_eq!(startup.tick(3), Err(Error::Closed));
}
#[test]
fn mandatory_bootstrap_cannot_be_silently_downgraded() {
    for omitted in [
        display::CAPABILITY,
        decoder::CAPABILITY,
        attachment::CAPABILITY,
        attachment::DELIVERY_CAPABILITY,
        clock::CAPABILITY,
    ] {
        let mut host = observation_offer();
        host.capabilities.retain(|c| c.name != omitted);
        let mut startup = Startup::new(observation_offer(), 0, 10_000).unwrap();
        startup.sent(1).unwrap();
        assert_eq!(
            startup.receive(&bytes(&Message::HostCapabilities(host)), 2),
            Err(Error::Protocol(negotiation::Error::RequiredCapability))
        );
        assert_eq!(startup.tick(3), Err(Error::Closed));
    }
}
#[test]
fn session_open_cannot_inject_an_unselected_recovery_feature_or_change_observation_role() {
    let mut legacy = observation_offer();
    legacy.capabilities.retain(|c| c.required);
    let (mut startup, _) = selection(&legacy);
    assert_eq!(
        startup.receive(&bytes(&opened(observation_offer().select().unwrap())), 15),
        Err(Error::Order)
    );
    let (mut startup, mut selected) = selection(&observation_offer());
    selected.role = Role::RequestControl;
    assert_eq!(
        startup.receive(&bytes(&opened(selected)), 15),
        Err(Error::Order)
    );
}
#[test]
fn optional_features_cannot_refresh_the_original_startup_deadline() {
    let (mut startup, selected) = selection(&observation_offer());
    assert_eq!(startup.deadline_us(), 10_010);
    assert_eq!(
        startup.receive(&bytes(&opened(selected)), 10_010),
        Err(Error::Expired)
    );
    assert_eq!(startup.tick(20), Err(Error::Closed));
}
#[test]
fn control_profile_adds_mandatory_boundaries_and_optional_scroll_and_ticket_profiles() {
    let offer = control_offer();
    offer.validate().unwrap();
    assert_eq!(offer.role, Role::RequestControl);
    let observation = observation_offer();
    for cap in &observation.capabilities {
        assert!(offer.capabilities.contains(cap), "{}", cap.name);
    }
    let added: Vec<_> = offer
        .capabilities
        .iter()
        .filter(|c| !observation.capabilities.contains(c))
        .collect();
    assert_eq!(added.len(), 6);
    // Wheel input is optional: a host whose executor lacks it omits it.
    assert!(
        added
            .iter()
            .any(|c| c.name == control::LINE_SCROLL_CAPABILITY
                && c.version == control::LINE_SCROLL_VERSION
                && !c.required)
    );
    assert_eq!(added.iter().filter(|c| c.required).count(), 3);
    assert!(added.iter().any(|c| {
        c.name == fr_wire::input_ticket::AUTHORITY_CAPABILITY
            && c.version == fr_wire::input_ticket::AUTHORITY_VERSION
            && !c.required
    }));
    assert!(added.iter().any(|c| {
        c.name == fr_wire::input_ticket::READINESS_CAPABILITY
            && c.version == fr_wire::input_ticket::READINESS_VERSION
            && !c.required
    }));
    for (name, version) in [
        (attachment::INPUT_CAPABILITY, attachment::INPUT_VERSION),
        (control::GRANT_CAPABILITY, 1),
        (presented::CAPABILITY, presented::VERSION),
    ] {
        assert!(
            added
                .iter()
                .any(|c| c.name == name && c.version == version && c.required),
            "{name}"
        );
    }
    assert!(
        offer
            .capabilities
            .iter()
            .all(|c| !c.name.contains("clipboard")
                && !c.name.contains("audio")
                && !c.name.contains("file"))
    );
    // The real client startup against a control-capable host intersection.
    let host = control_offer().intersect(&control_offer()).unwrap();
    let mut startup = Startup::new(control_offer(), 10, 10_000).unwrap();
    assert_eq!(
        negotiation::decode(
            startup.pending(10).unwrap().unwrap(),
            negotiation::MAX_RECORD,
            0
        )
        .unwrap(),
        Message::ClientHello(control_offer())
    );
    startup.sent(11).unwrap();
    startup
        .receive(&bytes(&Message::HostCapabilities(host)), 12)
        .unwrap();
    let Message::SelectedConfiguration(selected) = negotiation::decode(
        startup.pending(13).unwrap().unwrap(),
        negotiation::MAX_RECORD,
        0,
    )
    .unwrap() else {
        panic!("expected selected configuration")
    };
    startup.sent(14).unwrap();
    assert_eq!(selected.role, Role::RequestControl);
    assert!(
        selected
            .capabilities
            .iter()
            .any(|c| c.name == control::GRANT_CAPABILITY && c.required)
    );
    startup
        .receive(&bytes(&opened(selected.clone())), 15)
        .unwrap();
    startup.bound(7, 16).unwrap();
    startup.sent(17).unwrap();
    assert_eq!(startup.finish(18).unwrap().selection, selected);
}
#[test]
fn observation_only_host_refuses_control_intent_as_a_typed_capability_error() {
    assert!(matches!(
        observation_offer().intersect(&control_offer()),
        Err(negotiation::Error::RequiredCapability)
    ));
    let mut host = observation_offer();
    host.role = Role::RequestControl;
    let mut startup = Startup::new(control_offer(), 0, 10_000).unwrap();
    startup.sent(1).unwrap();
    assert_eq!(
        startup.receive(&bytes(&Message::HostCapabilities(host)), 2),
        Err(Error::Protocol(negotiation::Error::RequiredCapability))
    );
    assert_eq!(startup.tick(3), Err(Error::Closed));
}

#[test]
fn audio_offer_adds_only_the_optional_downlink_and_negotiates_both_ways() {
    let offer = fr_client::native::observation_offer_with_audio();
    offer.validate().unwrap();
    assert_eq!(offer.role, Role::Observe);
    let observation = observation_offer();
    let added: Vec<_> = offer
        .capabilities
        .iter()
        .filter(|c| !observation.capabilities.contains(c))
        .collect();
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].name, fr_wire::audio::CAPABILITY);
    assert_eq!(added[0].version, fr_wire::audio::VERSION);
    assert!(!added[0].required);
    assert_eq!(offer.capabilities.len(), observation.capabilities.len() + 1);
    // No microphone/uplink, input or clipboard capability is implied.
    assert!(offer.capabilities.iter().all(|c| !c.name.contains("-up")
        && !c.name.contains("input")
        && !c.name.contains("clipboard")));
    // A host without audio simply omits it: the selection carries none.
    let without = observation.intersect(&offer).unwrap();
    assert!(offer.check_host(&without).is_ok());
    assert!(
        without
            .select()
            .unwrap()
            .capabilities
            .iter()
            .all(|c| c.name != fr_wire::audio::CAPABILITY)
    );
    // A host that offers it selects it, optional on both sides.
    let with = offer.intersect(&offer).unwrap().select().unwrap();
    assert!(
        with.capabilities
            .iter()
            .any(|c| c.name == fr_wire::audio::CAPABILITY && !c.required)
    );
}

#[test]
fn combined_control_profile_completes_real_startup_within_the_capability_bound() {
    let combined = fr_client::native::control_offer_with_clipboard_and_files();
    combined.validate().unwrap();
    assert_eq!(combined.capabilities.len(), 23);
    assert!(combined.capabilities.len() <= negotiation::MAX_CAPABILITIES);
    for cap in control_offer().capabilities {
        assert!(
            combined.capabilities.contains(&cap),
            "control, recovery and decoder load preserved: {}",
            cap.name
        );
    }
    for name in [
        attachment::CLIPBOARD_CAPABILITY,
        fr_wire::clipboard::CAPABILITY,
        fr_wire::clipboard::startup::CAPABILITY,
        attachment::FILES_CAPABILITY,
        fr_wire::files::CAPABILITY,
        fr_wire::files::CHANNEL_SCOPE_CAPABILITY,
    ] {
        let cap = combined
            .capabilities
            .iter()
            .find(|c| c.name == name)
            .unwrap();
        assert!(!cap.required);
        assert_eq!(cap.version, 1);
    }
    let mut startup = Startup::new(combined.clone(), 10, 10_000).unwrap();
    assert_eq!(
        negotiation::decode(
            startup.pending(10).unwrap().unwrap(),
            negotiation::MAX_RECORD,
            0
        )
        .unwrap(),
        Message::ClientHello(combined.clone())
    );
    startup.sent(11).unwrap();
    startup
        .receive(
            &bytes(&Message::HostCapabilities(
                combined.intersect(&combined).unwrap(),
            )),
            12,
        )
        .unwrap();
    let Message::SelectedConfiguration(selected) = negotiation::decode(
        startup.pending(13).unwrap().unwrap(),
        negotiation::MAX_RECORD,
        0,
    )
    .unwrap() else {
        panic!("selection");
    };
    startup.sent(14).unwrap();
    assert_eq!(selected.role, Role::RequestControl);
    assert_eq!(selected.capabilities, combined.capabilities);
    startup
        .receive(&bytes(&opened(selected.clone())), 15)
        .unwrap();
    startup.bound(7, 16).unwrap();
    startup.sent(17).unwrap();
    assert_eq!(startup.finish(18).unwrap().selection, selected);
}

#[path = "native_profile/bulk.rs"]
mod bulk;

#[path = "native_profile/credit.rs"]
mod credit;

#[path = "native_profile/microphone.rs"]
mod microphone;

#[path = "native_profile/quality.rs"]
mod quality;

#[path = "native_profile/sync.rs"]
mod sync;
