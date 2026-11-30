//! Original admitted identity and exact negotiated scope, for local UI only.
use super::{Error, Peer, Selection};
use fr_core::indicator_process::approval::{Context, Features};
use std::sync::atomic::{AtomicU64, Ordering};

// A display reference only. Never derived from a transport, session binding,
// approval bearer or native IPC epoch; exhaustion refuses without wrapping.
static LOCAL_REQUEST: AtomicU64 = AtomicU64::new(0);

pub(super) struct Attribution {
    node_id: String,
    dns_name: Option<String>,
    features: Features,
    local_request: u64,
}
impl Attribution {
    pub(super) fn from_lease(
        peer: &fr_tailnet::Lease,
        selected: &Selection,
    ) -> Result<Self, Error> {
        let identity = peer.approval_identity().map_err(Error::Admission)?;
        Self::from_identity(
            identity.node_id().to_owned(),
            identity.dns_name().map(str::to_owned),
            selected,
        )
    }
    pub(super) fn new(peer: &Peer, selected: &Selection) -> Result<Self, Error> {
        match peer {
            Peer::Tailnet(owner) => Self::from_lease(&owner.lease(), selected),
            #[cfg(test)]
            Peer::Fixture { .. } => Self::from_identity(
                "fixture-node".into(),
                Some("fixture.example".into()),
                selected,
            ),
        }
    }
    fn from_identity(
        node_id: String,
        dns_name: Option<String>,
        selected: &Selection,
    ) -> Result<Self, Error> {
        let local_request = LOCAL_REQUEST
            .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                value.checked_add(1)
            })
            .map_err(|_| Error::InvalidConfiguration)?
            .checked_add(1)
            .ok_or(Error::InvalidConfiguration)?;
        Ok(Self {
            node_id,
            dns_name,
            features: features(selected),
            local_request,
        })
    }
    pub(super) fn context(&self) -> Result<Context, Error> {
        Context::new(
            &self.node_id,
            self.dns_name.as_deref().filter(|name| !name.is_empty()),
            self.features,
            self.local_request,
        )
        .map_err(|_| Error::InvalidConfiguration)
    }
}
fn features(selected: &Selection) -> Features {
    [
        (
            fr_wire::audio_control::downlink_selected(selected)
                || fr_wire::negotiation::browser::audio::selected(selected),
            Features::PLAYBACK,
        ),
        (
            super::clipboard::selected(selected).is_ok(),
            Features::CLIPBOARD,
        ),
        (
            super::native_control::files_lane(selected).is_ok(),
            Features::FILE_SEND,
        ),
        (
            super::native_control::file_download_lane(selected).is_ok(),
            Features::FILE_RECEIVE,
        ),
        (
            fr_wire::audio_up::uplink_selected(selected),
            Features::MICROPHONE,
        ),
    ]
    .into_iter()
    .filter(|(selected, _)| *selected)
    .fold(Features::NONE, |features, (_, feature)| {
        features.with(feature)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fr_wire::negotiation::{Offer, Role};

    fn select(host: &Offer, viewer: &Offer) -> Selection {
        let intersection = host.intersect(viewer).unwrap();
        viewer.check_host(&intersection).unwrap();
        let selected = intersection.select().unwrap();
        selected.check_against(viewer).unwrap();
        selected
    }

    #[test]
    fn empty_daemon_alias_is_absent_but_unsafe_nonempty_alias_still_refuses() {
        let mut attribution = Attribution {
            node_id: "nOriginal".into(),
            dns_name: Some(String::new()),
            features: Features::NONE,
            local_request: 1,
        };
        let hello = fr_core::indicator_process::Frame {
            kind: fr_core::indicator_process::Kind::ApproveViewDetails,
            sequence: 1,
            epoch: 7,
        };
        let details = attribution.context().unwrap().details(hello).unwrap();
        assert!(details.contains("Verified node: nOriginal"));
        assert!(details.contains("Daemon name: (unavailable)"));
        attribution.dns_name = Some("\n".into());
        assert_eq!(attribution.context(), Err(Error::InvalidConfiguration));
    }

    #[test]
    fn approval_discloses_effective_negotiated_scope_not_offered_names() {
        let host = super::super::host_offer_with_duplex(true, true, true);
        assert_eq!(
            host.capabilities.len(),
            fr_wire::negotiation::MAX_CAPABILITIES
        );
        // A known optional transfer optimization can yield to microphone,
        // while the original input/observation gates and wire bound remain.
        let original = host.clone();
        let host = fr_wire::audio_up::with_microphone(host).unwrap();
        assert_eq!(
            host.capabilities.len(),
            fr_wire::negotiation::MAX_CAPABILITIES
        );
        assert_eq!(host.limits, original.limits);
        for capability in original.capabilities.iter().filter(|cap| cap.required) {
            assert!(host.capabilities.contains(capability));
        }
        let mut selected = select(
            &host,
            &fr_client::native::control_offer_with_duplex(true, true),
        );
        let expected = Features::PLAYBACK
            .with(Features::CLIPBOARD)
            .with(Features::FILE_SEND)
            .with(Features::FILE_RECEIVE);
        assert_eq!(features(&selected), expected);
        assert_eq!(
            features(&select(&host, &fr_client::native::control_offer())),
            Features::NONE
        );
        assert_eq!(
            features(&select(
                &host,
                &fr_client::native::observation_offer_with_audio()
            )),
            Features::PLAYBACK
        );
        // A read-only request cannot display control-owned effects as allowed,
        // even if its optional capability list contains those names.
        selected.role = Role::Observe;
        assert_eq!(features(&selected), Features::PLAYBACK);
        selected.role = Role::RequestControl;
        selected
            .capabilities
            .retain(|cap| cap.name != fr_wire::audio_control::CAPABILITY);
        assert!(!features(&selected).contains(Features::PLAYBACK));
        assert!(features(&selected).contains(Features::CLIPBOARD));

        // This viewer explicitly chooses duplex files and microphone, without
        // playback. A host's broader offer cannot expand that local choice.
        let viewer = fr_wire::audio_up::with_microphone(
            fr_client::native::control_offer_with_duplex(true, false),
        )
        .unwrap();
        let mut selected = select(&host, &viewer);
        let expected = Features::CLIPBOARD
            .with(Features::FILE_SEND)
            .with(Features::FILE_RECEIVE);
        assert_eq!(features(&selected), expected.with(Features::MICROPHONE));
        selected.role = Role::Observe;
        assert_eq!(features(&selected), Features::NONE);
        selected.role = Role::RequestControl;
        selected
            .capabilities
            .retain(|cap| cap.name != fr_wire::audio_up::CAPABILITY);
        assert_eq!(features(&selected), expected);
    }

    #[test]
    fn approval_discloses_microphone_only_when_both_endpoints_select_it() {
        let host = fr_wire::audio_up::with_microphone(super::super::host_offer_with_audio(
            true, true, true,
        ))
        .unwrap();
        let viewer = fr_client::native::control_offer_with_auxiliary(true, false, true);
        let expected = Features::PLAYBACK.with(Features::CLIPBOARD);
        assert_eq!(features(&select(&host, &viewer)), expected);
        let viewer = fr_wire::audio_up::with_microphone(viewer).unwrap();
        let mut selected = select(&host, &viewer);
        assert_eq!(features(&selected), expected.with(Features::MICROPHONE));
        selected.role = Role::Observe;
        assert_eq!(features(&selected), Features::PLAYBACK);
        selected.role = Role::RequestControl;
        selected
            .capabilities
            .retain(|cap| cap.name != fr_wire::audio_control::CAPABILITY);
        assert_eq!(
            features(&selected),
            Features::CLIPBOARD.with(Features::MICROPHONE)
        );
    }

    #[test]
    fn browser_playback_is_disclosed_only_after_both_peers_select_it() {
        use fr_wire::negotiation::browser;
        let plain = browser::offer(browser::limits());
        let playback = browser::audio::with_playback(plain.clone()).unwrap();
        let choose = |host: &Offer, viewer: &Offer| {
            let intersection = browser::intersect(host, viewer).unwrap();
            browser::check_host(viewer, &intersection).unwrap();
            let selected = browser::select(&intersection).unwrap();
            browser::check_selection(&selected, viewer).unwrap();
            selected
        };
        assert_eq!(features(&choose(&playback, &plain)), Features::NONE);
        assert_eq!(features(&choose(&plain, &playback)), Features::NONE);
        assert_eq!(features(&choose(&playback, &playback)), Features::PLAYBACK);
        assert!(!features(&choose(&playback, &playback)).contains(Features::MICROPHONE));
    }

}
