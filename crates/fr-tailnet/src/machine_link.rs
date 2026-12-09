//! A shareable machine selection. Route hints must belong to the named peer
//! in installed discovery before a native desktop selects its stable identity.
use crate::{DEFAULT_SERVICE_PORT, DiscoveredPeer, Discovery, Error, HostName};
use std::{fmt, net::IpAddr};

#[derive(Clone, PartialEq, Eq)]
pub struct MachineLink {
    name: HostName,
    port: u16,
    primary: Option<IpAddr>,
    alternate: Option<IpAddr>,
}

impl MachineLink {
    /// The same endpoint-only grammar used by iOS and the Mac host setup code.
    pub fn parse(text: &str) -> Result<Self, Error> {
        if text.len() > 359 {
            return Err(Error::InvalidEndpoint);
        }
        let rest = text
            .strip_prefix("fr://")
            .or_else(|| text.strip_prefix("frs://"))
            .ok_or(Error::InvalidEndpoint)?;
        let (authority, query) = rest
            .split_once('?')
            .map_or((rest, None), |(a, q)| (a, Some(q)));
        let (host, port) = if let Some((host, port)) = authority.split_once(':') {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::InvalidEndpoint);
            }
            (host, port.parse().map_err(|_| Error::InvalidEndpoint)?)
        } else {
            (authority, DEFAULT_SERVICE_PORT)
        };
        let name = HostName::parse(host)?;
        let (primary, alternate) = match query {
            None => (None, None),
            Some(query) => {
                let routes = query.strip_prefix("via=").ok_or(Error::InvalidEndpoint)?;
                let (primary, alternate) = routes
                    .split_once("&alternate=")
                    .map_or((routes, None), |(primary, alternate)| {
                        (primary, Some(alternate))
                    });
                let address = |s: &str| s.parse::<IpAddr>().map_err(|_| Error::InvalidEndpoint);
                (Some(address(primary)?), alternate.map(address).transpose()?)
            }
        };
        Self::new(name, port, primary, alternate)
    }

    pub fn new(
        name: HostName,
        port: u16,
        primary: Option<IpAddr>,
        alternate: Option<IpAddr>,
    ) -> Result<Self, Error> {
        if port == 0
            || primary.is_some_and(|ip| !Self::accepts_route(ip))
            || alternate.is_some_and(|ip| {
                !Self::accepts_route(ip)
                    || primary.is_none_or(|first| first.is_ipv4() == ip.is_ipv4())
            })
        {
            return Err(Error::InvalidEndpoint);
        }
        Ok(Self {
            name,
            port,
            primary,
            alternate,
        })
    }

    pub fn accepts_route(ip: IpAddr) -> bool {
        super::named::is_tailnet_address(ip)
            && !matches!(ip, IpAddr::V6(v6) if v6.segments() == [0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 0x53])
    }

    pub fn name(&self) -> &HostName {
        &self.name
    }
    pub const fn port(&self) -> u16 {
        self.port
    }
    pub const fn primary(&self) -> Option<IpAddr> {
        self.primary
    }
    pub const fn alternate(&self) -> Option<IpAddr> {
        self.alternate
    }

    /// Returns only a candidate from installed discovery. The dialer must
    /// resolve its stable ID, certificate name and addresses again before use.
    pub fn select<'a>(&self, discovery: &'a Discovery) -> Result<&'a DiscoveredPeer, Error> {
        let mut matching = discovery.peers().iter().filter(|peer| {
            peer.certificate_name()
                .eq_ignore_ascii_case(self.name.as_str())
        });
        let peer = matching.next().ok_or(Error::IdentityMismatch)?;
        if matching.next().is_some() {
            return Err(Error::IdentityMismatch);
        }
        if [self.primary, self.alternate]
            .into_iter()
            .flatten()
            .any(|ip| !peer.addresses().contains(&ip))
        {
            return Err(Error::AddressMismatch);
        }
        Ok(peer)
    }
}

impl fmt::Display for MachineLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "fr://{}:{}", self.name.as_str(), self.port)?;
        if let Some(ip) = self.primary {
            write!(f, "?via={ip}")?;
        }
        if let Some(ip) = self.alternate {
            write!(f, "&alternate={ip}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for MachineLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MachineLink([redacted])")
    }
}

#[cfg(test)]
mod tests;
