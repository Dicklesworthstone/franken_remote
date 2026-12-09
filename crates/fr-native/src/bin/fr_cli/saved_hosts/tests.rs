use super::*;
use crate::options::SavedSelection;
use std::sync::atomic::{AtomicUsize, Ordering};
fn file() -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // The store refuses symlinked components; macOS's TMPDIR is under /var.
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "fr-saved-selection-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    root.join("hosts.json")
}
fn target(file: &std::path::Path, saved: bool) -> Target {
    Target {
        machine_link: None,
        expected_name: None,
        saved: saved.then(|| SavedSelection {
            file: Some(file.to_owned()),
        }),
        node: "office".into(),
        by_name: false,
        roots: PathBuf::from("/unused/roots.pem"),
        port: 8443,
        ipv6: false,
    }
}
#[test]
fn save_select_list_and_forget_use_the_real_local_file() {
    let path = file();
    let options = SavedHostOptions {
        action: SavedHostAction::Save {
            alias: "office".into(),
            node: "n-office".into(),
            port: 9443,
        },
        file: Some(path.clone()),
    };
    assert!(local(&options, true).unwrap().is_none());
    let output: serde_json::Value =
        serde_json::from_str(&save(&options, "n-office", "office.fixture.ts.net", true).unwrap())
            .unwrap();
    assert_eq!(output["selection_only"], true);
    assert_eq!(output["fresh_lookup_required"], true);
    assert_eq!(output["hosts"][0]["port"], 9443);
    let selected = select(&target(&path, true)).unwrap();
    assert_eq!(selected.node, "n-office");
    assert_eq!(selected.port, 9443);
    assert!(matches!(
        selected.selector(),
        fr_tailnet::PeerSelector::Pinned {
            stable_id: "n-office",
            certificate_name: "office.fixture.ts.net",
        }
    ));
    let ordinary = select(&target(&path, false)).unwrap();
    assert_eq!(ordinary.port, 8443);
    assert!(matches!(
        ordinary.selector(),
        fr_tailnet::PeerSelector::StableId("office")
    ));
    let listed = local(
        &SavedHostOptions {
            action: SavedHostAction::List,
            file: Some(path.clone()),
        },
        true,
    )
    .unwrap()
    .unwrap();
    let listed: serde_json::Value = serde_json::from_str(&listed).unwrap();
    assert_eq!(listed["changed"], false);
    assert!(listed["durable"].is_null());
    local(
        &SavedHostOptions {
            action: SavedHostAction::Forget {
                alias: "office".into(),
            },
            file: Some(path.clone()),
        },
        false,
    )
    .unwrap();
    assert!(matches!(
        select(&target(&path, true)),
        Err(Failure {
            code: "saved_host_not_found",
            ..
        })
    ));
}
#[test]
fn list_is_read_only_and_a_changed_lookup_is_never_saved() {
    let path = file();
    let list = SavedHostOptions {
        action: SavedHostAction::List,
        file: Some(path.clone()),
    };
    assert!(local(&list, true).unwrap().is_some());
    assert!(!path.exists());
    let save_options = SavedHostOptions {
        action: SavedHostAction::Save {
            alias: "office".into(),
            node: "n-office".into(),
            port: 8443,
        },
        file: Some(path.clone()),
    };
    assert!(
        save(
            &save_options,
            "n-replacement",
            "office.fixture.ts.net",
            true
        )
        .is_err()
    );
    assert!(!path.exists());
}
#[test]
fn defaults_and_durability_do_not_claim_more_than_is_known() {
    assert_eq!(
        default_path(Some("/config".into()), Some("/home/user".into())).unwrap(),
        PathBuf::from("/config/franken_remote/hosts.json")
    );
    assert_eq!(
        default_path(None, Some("/home/user".into())).unwrap(),
        PathBuf::from("/home/user/.config/franken_remote/hosts.json")
    );
    assert_eq!(
        default_path(Some("relative".into()), Some("/home/user".into())),
        Err(Error::InvalidPath)
    );
    assert_eq!(default_path(None, None), Err(Error::InvalidPath));
    let output: serde_json::Value =
        serde_json::from_str(&render(&SavedPeers::default(), "save", Some(false), true)).unwrap();
    assert_eq!(output["changed"], true);
    assert_eq!(output["durable"], false);
    let error = failure(Error::Data(SavedPeerError::InvalidDocument));
    assert_eq!(error.code, "saved_hosts_invalid");
}

#[test]
fn a_native_host_choice_keeps_the_exact_identity_pair_for_fresh_lookup() {
    use fr_client::discovery::picker::{Candidate, PathHint};
    let candidate = Candidate::new(
        "n-selected".into(),
        "selected.fixture.ts.net".into(),
        PathHint::Unknown,
    )
    .unwrap();
    let choice = Selection::from_candidate(&candidate, 9443);
    assert_eq!(choice.node, "n-selected");
    assert_eq!(choice.port, 9443);
    assert!(matches!(
        choice.selector(),
        fr_tailnet::PeerSelector::Pinned {
            stable_id: "n-selected",
            certificate_name: "selected.fixture.ts.net"
        }
    ));
}

#[test]
fn linked_selection_retains_original_daemon_identity_and_all_addresses() {
    use fr_tailnet::{
        DiscoveredPeer, Discovery, DiscoveryExclusions, MachineLink, PeerSelector,
        PeerTransportPath,
    };
    let link = MachineLink::parse("fr://desk.fixture.ts.net:9443?via=100.64.0.7").unwrap();
    let addresses = vec![
        "fd7a:115c:a1e0::7".parse().unwrap(),
        "100.64.0.7".parse().unwrap(),
    ];
    let peer = DiscoveredPeer::from_parts(
        "n-original".into(),
        "desk.fixture.ts.net".into(),
        addresses.clone(),
        PeerTransportPath::Unknown,
    );
    let snapshot = Discovery::from_parts(vec![peer], DiscoveryExclusions::default(), 1, 2);
    let selected = Selection::from_link(&link, &snapshot).unwrap();
    assert_eq!(selected.port, 9443);
    let PeerSelector::PinnedAddresses {
        stable_id,
        certificate_name,
        addresses: pinned,
    } = selected.selector()
    else {
        panic!("linked route was not pinned")
    };
    assert_eq!(
        (stable_id, certificate_name),
        ("n-original", "desk.fixture.ts.net")
    );
    assert_eq!(pinned, addresses);
}
