//! Optional input negotiation follows the concrete shell's producer.
//! These same pure helpers run before session startup and in portable tests.
#![forbid(unsafe_code)]

use fr_core::input_submission::{Capabilities, Capability};
use fr_wire::negotiation::{Error, Offer};

pub(crate) fn offer(original: Offer, precise_scroll: bool) -> Result<Offer, Error> {
    let mut offered = fr_wire::control::with_committed_text(original)?;
    if precise_scroll {
        reserve_full_playback_profile(&mut offered);
        fr_wire::control::with_pixel_scroll(offered)
    } else {
        Ok(offered)
    }
}

/// The full iOS audio/clipboard/duplex profile needs one more input slot after
/// the common diagnostic, bulk-sizing and credit extensions have yielded.
/// Keep every explicit feature and the original authority-ticket cap. Only
/// this complete combination can use the existing conservative Authority
/// profile instead of the optional causal readiness acknowledgement. It cannot
/// resume a lapsed view merely from a renewed same-view ticket.
fn reserve_full_playback_profile(offered: &mut Offer) {
    use fr_wire::{attachment, audio, audio_control, clipboard, files, input_ticket};
    let selected = |name, version| {
        offered
            .capabilities
            .iter()
            .any(|cap| cap.name == name && cap.version == version)
    };
    if offered.role != fr_wire::negotiation::Role::RequestControl
        || offered.capabilities.len() < fr_wire::negotiation::MAX_CAPABILITIES
        || ![
            (audio::CAPABILITY, audio::VERSION),
            (audio_control::CAPABILITY, audio_control::VERSION),
            (clipboard::CAPABILITY, clipboard::VERSION),
            (clipboard::startup::CAPABILITY, clipboard::startup::VERSION),
            (
                attachment::CLIPBOARD_CAPABILITY,
                attachment::CLIPBOARD_VERSION,
            ),
            (attachment::FILES_CAPABILITY, attachment::FILES_VERSION),
            (files::CAPABILITY, files::VERSION),
            (files::DUPLEX_CAPABILITY, files::DUPLEX_VERSION),
            (files::DOWNLOAD_CAPABILITY, files::DOWNLOAD_VERSION),
            (
                files::CHANNEL_SCOPE_CAPABILITY,
                files::CHANNEL_SCOPE_VERSION,
            ),
            (
                input_ticket::AUTHORITY_CAPABILITY,
                input_ticket::AUTHORITY_VERSION,
            ),
        ]
        .into_iter()
        .all(|(name, version)| selected(name, version))
    {
        return;
    }
    // Preserve the common helper's existing preference order. A spare optional
    // diagnostic/resource slot must yield before readiness acknowledgement.
    if [
        (
            fr_wire::quality_decision::CAPABILITY,
            fr_wire::quality_decision::VERSION,
        ),
        (
            attachment::BULK_RECORD_CAPABILITY,
            attachment::BULK_RECORD_VERSION,
        ),
        (attachment::credit::CAPABILITY, attachment::credit::VERSION),
        (
            fr_wire::receiver_metrics::CAPABILITY,
            fr_wire::receiver_metrics::VERSION,
        ),
    ]
    .into_iter()
    .any(|(name, version)| {
        offered
            .capabilities
            .iter()
            .any(|cap| cap.name == name && cap.version == version && !cap.required)
    }) {
        return;
    }
    offered.capabilities.retain(|cap| {
        cap.name != input_ticket::READINESS_CAPABILITY
            || cap.version != input_ticket::READINESS_VERSION
            || cap.required
    });
}

pub(crate) fn capabilities(precise_scroll: bool) -> Capabilities {
    let requested = Capabilities::default()
        .with(Capability::Keys)
        .with(Capability::Absolute)
        .with(Capability::Buttons)
        .with(Capability::LineScroll)
        .with(Capability::Text);
    if precise_scroll {
        requested.with(Capability::PixelScroll)
    } else {
        requested
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fr_wire::control::{
        LINE_SCROLL_CAPABILITY, PIXEL_SCROLL_CAPABILITY, TEXT_CAPABILITY, requestable,
    };

    #[test]
    fn precise_scroll_is_advertised_and_requested_only_for_its_producer() {
        for precise in [false, true] {
            let offered = offer(fr_client::native::control_offer(), precise).unwrap();
            let has = |name: &str| offered.capabilities.iter().any(|cap| cap.name == name);
            assert_eq!(has(PIXEL_SCROLL_CAPABILITY), precise);
            assert!(has(LINE_SCROLL_CAPABILITY));
            assert!(has(TEXT_CAPABILITY));
            let requested = capabilities(precise);
            assert_eq!(requested.contains(Capability::PixelScroll), precise);
            assert!(requested.contains(Capability::LineScroll));
            assert!(!requested.contains(Capability::Repeat));
            assert!(!requested.contains(Capability::Relative));
        }
    }

    #[test]
    fn input_profiles_preserve_each_file_direction_and_required_boundary() {
        for precise in [false, true] {
            for clipboard in [false, true] {
                for original in [
                    fr_client::native::control_offer_with_auxiliary(clipboard, false, false),
                    fr_client::native::control_offer_with_auxiliary(clipboard, true, false),
                    fr_client::native::control_offer_with_download(clipboard, false),
                    fr_client::native::control_offer_with_duplex(clipboard, false),
                ] {
                    let offered = offer(original.clone(), precise).unwrap();
                    let has = |name: &str| offered.capabilities.iter().any(|cap| cap.name == name);
                    assert_eq!(has(PIXEL_SCROLL_CAPABILITY), precise);
                    assert!(has(TEXT_CAPABILITY));
                    assert!(offered.capabilities.len() <= fr_wire::negotiation::MAX_CAPABILITIES);
                    assert!(
                        original
                            .capabilities
                            .iter()
                            .filter(|cap| cap.required)
                            .all(|cap| offered.capabilities.contains(cap))
                    );
                    for boundary in [
                        fr_wire::attachment::FILES_CAPABILITY,
                        fr_wire::files::CAPABILITY,
                        fr_wire::files::DOWNLOAD_CAPABILITY,
                        fr_wire::files::CHANNEL_SCOPE_CAPABILITY,
                        fr_wire::files::DUPLEX_CAPABILITY,
                        fr_wire::attachment::CLIPBOARD_CAPABILITY,
                    ] {
                        assert_eq!(
                            has(boundary),
                            original.capabilities.iter().any(|cap| cap.name == boundary),
                            "{boundary}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn explicit_playback_preserves_ios_input_clipboard_and_both_file_directions() {
        use fr_wire::input_ticket::{self, Profile};
        for precise in [false, true] {
            for clipboard in [false, true] {
                for upload in [false, true] {
                    for download in [false, true] {
                        let original = if upload && download {
                            fr_client::native::control_offer_with_duplex(clipboard, true)
                        } else if download {
                            fr_client::native::control_offer_with_download(clipboard, true)
                        } else {
                            fr_client::native::control_offer_with_auxiliary(clipboard, upload, true)
                        };
                        let offered = offer(original.clone(), precise).unwrap();
                        offered.validate().unwrap();
                        assert!(
                            offered.capabilities.len() <= fr_wire::negotiation::MAX_CAPABILITIES
                        );
                        assert!(
                            original
                                .capabilities
                                .iter()
                                .filter(|cap| cap.required)
                                .all(|cap| offered.capabilities.contains(cap))
                        );
                        let selected = offered.select().unwrap();
                        assert!(fr_wire::audio_control::downlink_selected(&selected));
                        assert!(requestable(&selected.capabilities).contains(Capability::Text));
                        assert_eq!(
                            requestable(&selected.capabilities).contains(Capability::PixelScroll),
                            precise
                        );
                        assert!(
                            requestable(&selected.capabilities).contains(Capability::LineScroll)
                        );
                        assert_eq!(
                            fr_wire::files::duplex_selected(&selected),
                            upload && download
                        );
                        assert_eq!(
                            selected
                                .capabilities
                                .iter()
                                .any(|cap| cap.name == fr_wire::clipboard::CAPABILITY),
                            clipboard
                        );
                        for boundary in [
                            fr_wire::files::CAPABILITY,
                            fr_wire::files::CHANNEL_SCOPE_CAPABILITY,
                            fr_wire::files::DOWNLOAD_CAPABILITY,
                            fr_wire::attachment::FILES_CAPABILITY,
                            fr_wire::clipboard::startup::CAPABILITY,
                            fr_wire::attachment::CLIPBOARD_CAPABILITY,
                        ] {
                            assert_eq!(
                                selected.capabilities.iter().any(|cap| cap.name == boundary),
                                original.capabilities.iter().any(|cap| cap.name == boundary),
                                "{boundary}"
                            );
                        }
                        assert_eq!(
                            input_ticket::selected_profile(&selected).unwrap(),
                            if precise && clipboard && upload && download {
                                Profile::Authority
                            } else {
                                Profile::Readiness
                            }
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn full_profile_never_silently_drops_required_or_unknown_readiness_contracts() {
        for required in [false, true] {
            let mut original = fr_client::native::control_offer_with_duplex(true, true);
            let readiness = original
                .capabilities
                .iter_mut()
                .find(|cap| cap.name == fr_wire::input_ticket::READINESS_CAPABILITY)
                .unwrap();
            if required {
                readiness.required = true;
            } else {
                readiness.version += 1;
            }
            assert!(offer(original, true).is_err());
        }
    }

    #[test]
    fn real_wire_intersections_keep_legacy_and_precise_scroll_independent() {
        for producer in [false, true] {
            let client = offer(fr_client::native::control_offer(), producer).unwrap();
            for lines in [false, true] {
                for precise_version in [None, Some(1), Some(2)] {
                    // Explicit peer profiles exercise the actual wire
                    // intersection; this is not a native-host qualification.
                    let mut peer = offer(
                        fr_client::native::control_offer(),
                        precise_version.is_some(),
                    )
                    .unwrap();
                    if !lines {
                        peer.capabilities
                            .retain(|cap| cap.name != LINE_SCROLL_CAPABILITY);
                    }
                    if let Some(version) = precise_version {
                        peer.capabilities
                            .iter_mut()
                            .find(|cap| cap.name == PIXEL_SCROLL_CAPABILITY)
                            .unwrap()
                            .version = version;
                    }
                    let selected = peer.intersect(&client).unwrap();
                    let requested =
                        capabilities(producer).meet(requestable(&selected.capabilities));
                    assert_eq!(requested.contains(Capability::LineScroll), lines);
                    assert_eq!(
                        requested.contains(Capability::PixelScroll),
                        producer && precise_version == Some(1)
                    );
                    assert!(requested.contains(Capability::Keys));
                    assert!(!requested.contains(Capability::Repeat));
                }
            }
        }
    }
}
