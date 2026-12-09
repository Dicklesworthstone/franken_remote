use super::{Destination, Family};
use crate::options::ConnectionCommand;
use fr_tailnet::{DiscoveredPeer, Discovery, DiscoveryExclusions, Error, PeerTransportPath};
use std::net::IpAddr;

const V4: &str = "100.64.1.23";
const V6: &str = "fd7a:115c:a1e0::23";
const NAME: &str = "desk.example.ts.net";
const V4_LINK: &str = "fr://desk.example.ts.net:47819?via=100.64.1.23";
const V6_LINK: &str = "frs://desk.example.ts.net:47819?via=fd7a:115c:a1e0::23";
const DUAL_LINK: &str =
    "fr://desk.example.ts.net:47819?via=100.64.1.23&alternate=fd7a:115c:a1e0::23";

fn snapshot(id: &str, name: &str, addresses: &[&str]) -> Discovery {
    Discovery::from_parts(
        vec![DiscoveredPeer::from_parts(
            id.to_owned(),
            name.to_owned(),
            addresses
                .iter()
                .map(|value| value.parse().unwrap())
                .collect(),
            PeerTransportPath::Unknown,
        )],
        DiscoveryExclusions::default(),
        0,
        1,
    )
}

#[test]
fn viewer_and_directory_accept_links_without_enabling_session_features() {
    for verb in ["view", "directory"] {
        for (link, port, family) in [
            ("fr://desk.example.ts.net", 8443, Family::Automatic),
            (V4_LINK, 47819, Family::Ipv4),
            (V6_LINK, 47819, Family::Ipv6),
            (DUAL_LINK, 47819, Family::Automatic),
        ] {
            let args = [verb, link].map(str::to_owned);
            let command = ConnectionCommand::parse(&args, 9000).unwrap();
            assert!(matches!(command.selection, Some(Destination::Link(_))));
            assert_eq!(command.view, verb == "view");
            assert_eq!(command.options.port, port);
            assert_eq!(command.options.family, family);
            assert!(!command.options.control);
            assert!(command.options.audio.is_none() && command.options.send.is_empty());
        }
    }
}

#[test]
fn links_keep_their_endpoint_and_admit_only_compatible_family_choices() {
    for (link, flag, expected) in [
        (V4_LINK, "--ipv4", Family::Ipv4),
        (V6_LINK, "--ipv6", Family::Ipv6),
        (DUAL_LINK, "--ipv4", Family::Ipv4),
        (DUAL_LINK, "--ipv6", Family::Ipv6),
        ("fr://desk.example.ts.net", "--ipv6", Family::Ipv6),
    ] {
        let args = ["view", link, flag].map(str::to_owned);
        assert_eq!(
            ConnectionCommand::parse(&args, 8443)
                .unwrap()
                .options
                .family,
            expected
        );
    }
    for tail in [
        vec![V4_LINK, "--ipv6"],
        vec![V6_LINK, "--ipv4"],
        vec![V4_LINK, "--ipv4", "--ipv4"],
        vec![DUAL_LINK, "--ipv4", "--ipv6"],
        vec![V4_LINK, "--port", "47819"],
        vec![V4_LINK, "--address", V4],
        vec![V4_LINK, V6_LINK],
        vec!["fr://user@desk.example.ts.net"],
        vec!["fr://desk.example.ts.net?via=100.64.1.23&via=100.64.1.23"],
        vec!["fr:/desk.example.ts.net"],
        vec!["https://desk.example.ts.net"],
    ] {
        for verb in ["view", "directory"] {
            let args: Vec<String> = std::iter::once(verb)
                .chain(tail.iter().copied())
                .map(str::to_owned)
                .collect();
            assert!(ConnectionCommand::parse(&args, 8443).is_none(), "{args:?}");
        }
    }
}

#[test]
fn route_hints_pin_the_entire_current_machine_for_installed_target_revalidation() {
    let peer = snapshot("nOriginal", NAME, &[V4, V6]);
    let all: Vec<IpAddr> = [V4, V6].map(|address| address.parse().unwrap()).to_vec();
    for raw in [V4_LINK, V6_LINK, DUAL_LINK] {
        let link = Destination::parse(raw).unwrap();
        assert_eq!(
            link.installed(&peer, Vec::new()).unwrap(),
            ("nOriginal", all.clone())
        );
        assert_eq!(
            link.installed(&peer, all.clone()),
            Err(Error::InvalidEndpoint)
        );
    }
    let v4 = Destination::parse(V4_LINK).unwrap();
    assert!(
        v4.installed(&snapshot("nNew", NAME, &[V6]), Vec::new())
            .is_err()
    );
    assert!(
        v4.installed(
            &snapshot("nOriginal", "other.example.ts.net", &[V4]),
            Vec::new()
        )
        .is_err()
    );
    let name_only = Destination::parse("fr://desk.example.ts.net").unwrap();
    assert_eq!(
        name_only.installed(&peer, Vec::new()).unwrap(),
        ("nOriginal", Vec::new())
    );
    assert_eq!(
        Destination::Peer(NAME)
            .installed(&peer, all.clone())
            .unwrap(),
        (NAME, all)
    );
}
