//! Destinations for the local operator after a protected native bind.

use fr_tailnet::{HostName, MachineLink};
use std::net::{IpAddr, SocketAddr};

pub(super) fn for_listeners(certificate_name: &str, addresses: &[SocketAddr]) -> Option<String> {
    let name = HostName::parse(certificate_name).ok()?;
    let port = addresses.first()?.port();
    if addresses.iter().any(|address| address.port() != port) {
        return None;
    }

    // The installed node may have more addresses than this bind serves.
    // Keep one usable bound address per family in a stable order.
    let routes = addresses
        .iter()
        .map(SocketAddr::ip)
        .filter(|ip| MachineLink::accepts_route(*ip));
    let ipv6 = routes.clone().filter(IpAddr::is_ipv6).min();
    let ipv4 = routes.filter(IpAddr::is_ipv4).min();
    let primary = ipv6.or(ipv4)?;
    MachineLink::new(name, port, Some(primary), ipv6.and(ipv4))
        .ok()
        .map(|link| link.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "studio.fixture.ts.net";
    const V4: &str = "100.74.2.1:9443";
    const V6: &str = "[fd7a:115c:a1e0::9]:9443";

    fn link(name: &str, sockets: &[&str]) -> Option<String> {
        let addresses: Vec<_> = sockets.iter().map(|value| value.parse().unwrap()).collect();
        for_listeners(name, &addresses)
    }

    #[test]
    fn only_the_bound_families_and_actual_port_are_shared() {
        assert_eq!(
            link(NAME, &[V4]).as_deref(),
            Some("fr://studio.fixture.ts.net:9443?via=100.74.2.1")
        );
        assert_eq!(
            link(NAME, &[V6]).as_deref(),
            Some("fr://studio.fixture.ts.net:9443?via=fd7a:115c:a1e0::9")
        );
        let dual = "fr://studio.fixture.ts.net:9443?via=fd7a:115c:a1e0::9&alternate=100.74.2.1";
        assert_eq!(link(NAME, &[V4, V6]).as_deref(), Some(dual));
        assert_eq!(link(NAME, &[V6, V4]).as_deref(), Some(dual));
    }

    #[test]
    fn an_unsupported_route_does_not_hide_a_served_node_address() {
        let addresses = ["[::]:9443", "[fd7a:115c:a1e0::53]:9443", V4];
        assert_eq!(link(NAME, &addresses), link(NAME, &[V4]));
    }

    #[test]
    fn no_link_for_an_unusable_or_ambiguous_destination() {
        assert!(link(NAME, &[]).is_none());
        assert!(link("studio.invalid", &[V4]).is_none());
        assert!(link("studio.fixture.ts.net?token=secret", &[V4]).is_none());
        assert!(link(NAME, &["127.0.0.1:9443", "[fd7a:115c:a1e0:b1a::1]:9443"]).is_none());
        assert!(link(NAME, &["100.74.2.1:0"]).is_none());
        assert!(link(NAME, &[V6, "100.74.2.1:8443"]).is_none());
    }
}
