use super::*;
use crate::{DiscoveryExclusions, PeerTransportPath};

#[test]
fn mobile_host_links_round_trip_both_routes_and_canonical_identity() {
    let link = MachineLink::parse(
        "frs://DESK.example.ts.net:9443?via=fd7a:115c:a1e0::12&alternate=100.64.0.12",
    )
    .unwrap();
    assert_eq!(
        link.to_string(),
        "fr://desk.example.ts.net:9443?via=fd7a:115c:a1e0::12&alternate=100.64.0.12"
    );
    assert_eq!(MachineLink::parse(&link.to_string()), Ok(link));
    let plain = MachineLink::parse("fr://desk.example.ts.net").unwrap();
    assert_eq!(plain.port(), DEFAULT_SERVICE_PORT);
    assert!(plain.primary().is_none());
}

#[test]
fn rejects_credentials_permissions_paths_bad_ports_and_non_node_routes() {
    for invalid in [
        "https://desk.example.ts.net",
        "fr://desk.example.ts.net/",
        "fr://owner@desk.example.ts.net",
        "fr://desk.example.ts.net?control=true",
        "fr://desk.example.ts.net:0",
        "fr://desk.example.ts.net:+80",
        "fr://desk.example.ts.net:65536",
        "fr://100.64.0.12:8443",
        "fr://desk.example.ts.net?via=127.0.0.1",
        "fr://desk.example.ts.net?via=100.100.100.100",
        "fr://desk.example.ts.net?via=fd7a:115c:a1e0::53",
        "fr://desk.example.ts.net?via=fd7a:115c:a1e0:b1a::1",
        "fr://desk.example.ts.net?via=100.64.0.1&alternate=100.64.0.2",
        "fr://desk.example.ts.net?alternate=100.64.0.1",
        "fr://desk.example.ts.net?via=100.64.0.1&token=secret",
        "fr://desk.example.ts.net#control",
    ] {
        assert_eq!(MachineLink::parse(invalid), Err(Error::InvalidEndpoint));
    }
}

#[test]
fn selects_one_named_peer_with_all_routes_in_its_original_record() {
    let link = MachineLink::parse("fr://studio.home.ts.net?via=100.64.0.1").unwrap();
    let peer = |id: &str, ip: &str| {
        DiscoveredPeer::from_parts(
            id.to_owned(),
            "studio.home.ts.net".to_owned(),
            vec![ip.parse().unwrap()],
            PeerTransportPath::Unknown,
        )
    };
    let snapshot = |peers| Discovery::from_parts(peers, DiscoveryExclusions::default(), 0, 1);
    let live = snapshot(vec![peer("one", "100.64.0.1")]);
    assert_eq!(link.select(&live).unwrap().stable_id(), "one");
    let changed = snapshot(vec![peer("one", "100.64.0.2")]);
    assert_eq!(link.select(&changed).unwrap_err(), Error::AddressMismatch);
    let ambiguous = snapshot(vec![peer("one", "100.64.0.1"), peer("two", "100.64.0.2")]);
    assert_eq!(
        link.select(&ambiguous).unwrap_err(),
        Error::IdentityMismatch
    );
}
