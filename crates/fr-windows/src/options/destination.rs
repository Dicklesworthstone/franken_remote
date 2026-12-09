//! Resolve shared machine links through the same installed discovery as a typed peer.
use super::Family;
use fr_tailnet::{Discovery, Error, MachineLink};
use std::net::IpAddr;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Destination<'a> {
    Peer(&'a str),
    Link(MachineLink),
}

impl<'a> Destination<'a> {
    pub(super) fn parse(raw: &'a str) -> Option<Self> {
        if raw.contains("://") || raw.starts_with("fr:") || raw.starts_with("frs:") {
            MachineLink::parse(raw).ok().map(Self::Link)
        } else {
            Some(Self::Peer(raw))
        }
    }

    /// Return the ordinary installed target selector and its address constraint.
    /// Once hints match this record, pin the daemon's entire set through dialing
    /// and retries, including addresses not printed in the link.
    pub(crate) fn installed<'s>(
        &'s self,
        discovery: &'s Discovery,
        addresses: Vec<IpAddr>,
    ) -> Result<(&'s str, Vec<IpAddr>), Error> {
        match self {
            Self::Peer(selection) => Ok((selection, addresses)),
            Self::Link(_) if !addresses.is_empty() => Err(Error::InvalidEndpoint),
            Self::Link(link) => {
                let peer = link.select(discovery)?;
                let pins = if link.primary().is_some() {
                    peer.addresses().to_vec()
                } else {
                    Vec::new()
                };
                Ok((peer.stable_id(), pins))
            }
        }
    }
}

pub(super) fn family(link: &MachineLink, requested: Family) -> Option<Family> {
    let (Some(primary), None) = (link.primary(), link.alternate()) else {
        return Some(requested);
    };
    let offered = if primary.is_ipv4() {
        Family::Ipv4
    } else {
        Family::Ipv6
    };
    (requested == Family::Automatic || requested == offered).then_some(offered)
}

#[cfg(test)]
#[path = "destination/tests.rs"]
mod tests;
