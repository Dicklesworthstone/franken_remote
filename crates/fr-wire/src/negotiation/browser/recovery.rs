//! In-place reference-chain recovery on the original browser video socket.
//!
//! The canonical `RecoveryRequest` names the failed immutable media tuple. A
//! subsequent canonical `DecoderConfiguration` is the ordered barrier for its
//! exact successor. This never creates attachment, credit or observation
//! authority, and does not permit a changed display or codec configuration.
use super::{Role, Selection};
use crate::{WireError, decoder};

pub const CAPABILITY: &str = "browser-recovery-wss";
pub const VERSION: u16 = 1;
/// One absolute recovery budget, including old work, native disposal and all
/// startup milestones. Waiting or duplicate requests cannot renew this bound.
pub const MAX_RECOVERY_US: u64 = 6_000_000;

/// Recovery requires positive selection on this original Observe connection.
/// Legacy peers retain their terminal decoder-failure behavior.
pub fn selected(selection: &Selection) -> bool {
    selection.role == Role::Observe
        && selection.validate_for(super::WSS_PROFILE).is_ok()
        && [
            (CAPABILITY, VERSION),
            (super::VIDEO_CAPABILITY, super::VIDEO_VERSION),
            (crate::clock::CAPABILITY, crate::clock::VERSION),
            (decoder::CAPABILITY, decoder::VERSION),
        ]
        .iter()
        .all(|(name, version)| {
            selection
                .capabilities
                .iter()
                .any(|capability| capability.name == *name && capability.version == *version)
        })
}

/// The only admissible successor within an already attached WSS video lane.
/// Full tuples fence decoder records and requests. Media records carry only
/// the compact binding and require the ordered configuration barrier plus
/// retirement of the old receiver's local scopes. No credit counter resets.
pub fn next_binding(current: decoder::Binding) -> Result<decoder::Binding, WireError> {
    current.validate()?;
    Ok(decoder::Binding {
        recovery: current
            .recovery
            .next()
            .ok_or(WireError::ArithmeticOverflow)?,
        ..current
    })
}

#[cfg(test)]
mod tests;
