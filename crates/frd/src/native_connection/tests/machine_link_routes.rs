use super::{AddressFamily, Configuration, Error, select_routes};
use fr_tailnet::MachineLink;
use std::net::{IpAddr, SocketAddr};

const V4: &str = "100.64.0.8";
const V6: &str = "fd7a:115c:a1e0::8";

fn ip(address: &str) -> IpAddr {
    address.parse().unwrap()
}

fn configured(family: AddressFamily, query: &str) -> Result<Configuration, Error> {
    let link = MachineLink::parse(&format!("fr://studio.example.ts.net:9443{query}")).unwrap();
    Ok(Configuration {
        family: family.for_machine_link(&link)?,
        port: link.port(),
        ..Configuration::default()
    })
}

#[test]
fn exact_first_and_alternate_follow_the_link_even_with_same_family_peers() {
    let local = [ip("fd7a:115c:a1e0::1"), ip("100.64.0.1")];
    let peer = [ip("100.64.0.2"), ip("fd7a:115c:a1e0::2"), ip(V4), ip(V6)];
    for (first, second) in [(V4, V6), (V6, V4)] {
        let cfg = configured(
            AddressFamily::Automatic,
            &format!("?via={first}&alternate={second}"),
        )
        .unwrap();
        let (primary, alternate) = select_routes(&local, &peer, cfg).unwrap();
        let alternate = alternate.unwrap();
        assert_eq!(primary.remote, SocketAddr::new(ip(first), cfg.port));
        assert_eq!(alternate.remote, SocketAddr::new(ip(second), cfg.port));
        assert_eq!(primary.local.is_ipv4(), primary.remote.is_ipv4());
        assert_eq!(alternate.local.is_ipv4(), alternate.remote.is_ipv4());
        assert!(!format!("{:?}", cfg.family).contains(first));
        assert!(!format!("{:?}", cfg.family).contains(second));
    }
}

#[test]
fn local_availability_promotes_only_an_offered_alternate() {
    let local = [ip("fd7a:115c:a1e0::1")];
    let peer = [ip(V4), ip("fd7a:115c:a1e0::2"), ip(V6)];
    let cfg = configured(
        AddressFamily::Automatic,
        &format!("?via={V4}&alternate={V6}"),
    )
    .unwrap();
    let (primary, alternate) = select_routes(&local, &peer, cfg).unwrap();
    assert_eq!(primary.remote.ip(), ip(V6));
    assert_eq!(alternate, None);
    let only_v4 = configured(AddressFamily::Automatic, &format!("?via={V4}")).unwrap();
    assert_eq!(
        select_routes(&local, &peer, only_v4),
        Err(Error::AddressFamilyUnavailable)
    );
}

#[test]
fn explicit_family_narrows_the_offered_routes_and_never_falls_back() {
    let local = [ip("100.64.0.1"), ip("fd7a:115c:a1e0::1")];
    let peer = [ip("100.64.0.2"), ip("fd7a:115c:a1e0::2"), ip(V4), ip(V6)];
    for (family, expected) in [(AddressFamily::Ipv4, V4), (AddressFamily::Ipv6, V6)] {
        let cfg = configured(family, &format!("?via={V6}&alternate={V4}")).unwrap();
        let (primary, alternate) = select_routes(&local, &peer, cfg).unwrap();
        assert_eq!(primary.remote.ip(), ip(expected));
        assert_eq!(alternate, None);
    }
    assert!(matches!(
        configured(AddressFamily::Ipv6, &format!("?via={V4}")),
        Err(Error::AddressFamilyUnavailable)
    ));
}

#[test]
fn each_attempt_refuses_changed_peer_routes_even_if_local_family_is_absent() {
    let cfg = configured(
        AddressFamily::Automatic,
        &format!("?via={V4}&alternate={V6}"),
    )
    .unwrap();
    let local = [ip("100.64.0.1")];
    assert!(select_routes(&local, &[ip(V4), ip(V6)], cfg).is_ok());
    for peer in [
        [ip("100.64.0.2"), ip(V6)],
        [ip(V4), ip("fd7a:115c:a1e0::2")],
    ] {
        assert_eq!(
            select_routes(&local, &peer, cfg),
            Err(Error::Tailnet(fr_tailnet::Error::AddressMismatch))
        );
    }
}

#[test]
fn names_without_routes_preserve_ordinary_family_selection() {
    for family in [
        AddressFamily::Automatic,
        AddressFamily::Ipv4,
        AddressFamily::Ipv6,
    ] {
        assert_eq!(configured(family, "").unwrap().family, family);
    }
}
