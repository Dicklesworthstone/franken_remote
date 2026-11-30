use fr_core::limits::ProtocolLimits;
use fr_wire::{
    display,
    negotiation::{Role, browser},
};

#[test]
fn browser_display_choice_is_optional_and_requires_exact_positive_selection() {
    let client = browser::offer(ProtocolLimits::ABSOLUTE);
    let capability = client
        .capabilities
        .iter()
        .find(|capability| capability.name == display::CAPABILITY)
        .unwrap();
    assert_eq!(capability.version, display::VERSION);
    assert!(!capability.required);
    let selected = browser::select(&browser::intersect(&client, &client).unwrap()).unwrap();
    assert!(browser::display_selection_selected(&selected));
    let mut wrong = selected.clone();
    wrong.profile = 1;
    assert!(!browser::display_selection_selected(&wrong));
    wrong = selected.clone();
    wrong.role = Role::RequestControl;
    assert!(!browser::display_selection_selected(&wrong));
    wrong = selected;
    wrong
        .capabilities
        .iter_mut()
        .find(|capability| capability.name == display::CAPABILITY)
        .unwrap()
        .version += 1;
    assert!(!browser::display_selection_selected(&wrong));
}

#[test]
fn legacy_peer_without_display_selection_retains_its_original_default_path() {
    let current = browser::offer(ProtocolLimits::ABSOLUTE);
    let mut legacy = current.clone();
    legacy
        .capabilities
        .retain(|capability| capability.name != display::CAPABILITY);
    for (host, client) in [(&current, &legacy), (&legacy, &current)] {
        let offer = browser::intersect(host, client).unwrap();
        browser::check_host(client, &offer).unwrap();
        let selection = browser::select(&offer).unwrap();
        browser::check_selection(&selection, &offer).unwrap();
        assert!(!browser::display_selection_selected(&selection));
    }
}

#[test]
fn browser_picture_ceiling_uses_the_shared_canonical_capability_and_wire_shape() {
    let plain = browser::offer(ProtocolLimits::ABSOLUTE);
    let fitted = browser::with_scaled_picture(plain.clone()).unwrap();
    assert_eq!(
        browser::with_scaled_picture(fitted.clone()).unwrap(),
        fitted
    );
    assert!(!display::picture::selected(&plain.capabilities));
    let host = browser::intersect(&fitted, &fitted).unwrap();
    let selected = browser::select_picture(&host, Some((1920, 1080))).unwrap();
    assert_eq!(selected.picture, Some((1920, 1080)));
    assert!(browser::display_selection_selected(&selected));
    assert!(display::picture::selected(&selected.capabilities));
    browser::check_selection(&selected, &fitted).unwrap();
    let message = fr_wire::negotiation::Message::SelectedConfiguration(selected);
    let mut out = [0; browser::MAX_RECORD];
    let n = browser::encode(&message, out.len(), &mut out).unwrap();
    assert_eq!(&out[n - 8..n - 4], &1920_u32.to_be_bytes());
    assert_eq!(&out[n - 4..n], &1080_u32.to_be_bytes());
    assert_eq!(browser::decode(&out[..n], out.len(), 0).unwrap(), message);
    assert_eq!(browser::select(&host).unwrap().picture, None);
}
#[test]
fn requested_browser_picture_never_falls_back_when_either_capability_is_absent() {
    let plain = browser::offer(ProtocolLimits::ABSOLUTE);
    let fitted = browser::with_scaled_picture(plain.clone()).unwrap();
    for (host, client) in [(&fitted, &plain), (&plain, &fitted)] {
        let intersection = browser::intersect(host, client).unwrap();
        assert!(browser::select_picture(&intersection, Some((1280, 720))).is_err());
        assert_eq!(browser::select(&intersection).unwrap().picture, None);
    }
    let mut no_display = fitted.clone();
    no_display
        .capabilities
        .retain(|cap| cap.name != display::CAPABILITY);
    assert!(browser::with_scaled_picture(no_display.clone()).is_err());
    assert!(browser::select_picture(&no_display, Some((1280, 720))).is_err());
    for dimensions in [(0, 720), (1280, 0), (63, 720), (1280, 63)] {
        assert!(browser::select_picture(&fitted, Some(dimensions)).is_err());
    }
}
#[test]
fn picture_capability_preserves_audio_and_refuses_wrong_profile_role_or_version() {
    let audio = browser::audio::with_playback(browser::offer(ProtocolLimits::ABSOLUTE)).unwrap();
    let fitted = browser::with_scaled_picture(audio).unwrap();
    let selected = browser::select_picture(&fitted, Some((1280, 720))).unwrap();
    assert!(browser::audio::selected(&selected));
    let mut wrong = fitted.clone();
    wrong.role = Role::RequestControl;
    assert!(browser::with_scaled_picture(wrong).is_err());
    let mut wrong = fitted.clone();
    wrong.profile = 1;
    assert!(browser::with_scaled_picture(wrong).is_err());
    let mut wrong = fitted;
    wrong
        .capabilities
        .iter_mut()
        .find(|cap| cap.name == display::picture::CAPABILITY)
        .unwrap()
        .version += 1;
    assert!(browser::with_scaled_picture(wrong.clone()).is_err());
    assert!(browser::select_picture(&wrong, Some((1280, 720))).is_err());
}
