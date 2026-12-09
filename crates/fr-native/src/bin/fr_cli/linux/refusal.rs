//! Preserve authenticated host startup refusals and terminal control reports.
//! No Debug-string classification, remote text reflection, fallback role or retry.
use super::{Failure, failure};
use fr_wire::{
    negotiation,
    refusal::{Reason, Refused},
};
use frd::{
    native_connection,
    session_startup::{self, ControlledViewerError, ObserverError, StreamingViewerError},
};

fn message(message: Refused) -> Option<Failure> {
    // This projection describes startup only. Operation/effect-bearing refusals
    // need their own receipts; they must not become a claim of no external effect.
    if message.operation.is_some() || message.stage.is_some() {
        return None;
    }
    let (code, next) = match message.reason {
        Reason::InvalidMessage => (
            "host_invalid_message",
            "The host rejected the protocol request. Check compatible client and host builds; no fallback was selected.",
        ),
        Reason::UnsupportedVersion => (
            "host_unsupported_version",
            "The host rejected the protocol version. Use compatible client and host builds.",
        ),
        Reason::UnsupportedProfile => (
            "host_unsupported_profile",
            "The host rejected the transport profile. Check mutually implemented profiles; do not bypass transport qualification.",
        ),
        Reason::RequiredCapability => (
            "host_required_capability_missing",
            "The host and client lack a mutually required capability. Check compatible builds; admission and capability checks were not bypassed.",
        ),
        Reason::InvalidLimits => (
            "host_invalid_limits",
            "The host rejected the negotiated resource limits. Check client and host configuration rather than widening limits remotely.",
        ),
        Reason::InvalidSelection => (
            "host_invalid_selection",
            "The host rejected the selected configuration. Check compatible client and host capabilities.",
        ),
        Reason::PermissionDenied => (
            "host_permission_denied",
            "The host denied permission. Check its locally configured sharing scope and OS permissions; this client cannot grant access.",
        ),
        Reason::LocalApprovalDenied => (
            "host_local_approval_denied",
            "Local approval on the host was denied. A new session requires a new local approval; no approval or actions were replayed.",
        ),
        Reason::ApprovalExpired => (
            "host_approval_expired",
            "The host's approval request expired. Arrange local approval before starting a new session.",
        ),
        Reason::ControlUnavailable => (
            "host_control_unavailable",
            "The host refused control on this path. Use an explicitly view-only session or an input-capable host; observation does not grant control.",
        ),
        Reason::ResourceLimit => (
            "host_resource_limit",
            "The host refused the request because of a resource limit. Check its active sessions and local capacity.",
        ),
        Reason::InvalidState => (
            "host_invalid_state",
            "The host rejected the request in its current session state. Do not replay old session, input or attachment identifiers.",
        ),
        Reason::Expired => (
            "host_session_expired",
            "The host reported an expired request or authority. Expired sessions cannot be revived; check host policy before starting a new session.",
        ),
        Reason::HostUnavailable => (
            "host_unavailable",
            "The host reported that it is unavailable. Check its interactive session, local permissions and service status.",
        ),
        Reason::TailnetMembershipUnverifiable => (
            "host_tailnet_membership_unverifiable",
            "The host could not verify tailnet membership. Check installed Tailscale metadata and local sharing scope; do not bypass identity checks.",
        ),
        Reason::DirectoryDisabled => (
            "host_directory_disabled",
            "The host does not list tailnet machines. Its operator can enable it with frd run --directory; no session was started.",
        ),
        Reason::DirectoryUnavailable => (
            "host_directory_unavailable",
            "The host could not read its tailnet directory now. Check its Tailscale status and retry; no session was started.",
        ),
    };
    Some(failure(code, next))
}

pub(super) fn session(error: session_startup::Error) -> Option<Failure> {
    match error {
        session_startup::Error::Protocol(negotiation::Error::Refused(value))
        | session_startup::Error::ClientStartup(fr_client::startup::Error::Protocol(
            negotiation::Error::Refused(value),
        )) => message(value),
        session_startup::Error::RemoteClosed(report) => crate::closure::host_closed(report),
        session_startup::Error::ClientStartup(fr_client::startup::Error::ApprovalUnanswered) => {
            Some(failure(
                "host_approval_unanswered",
                "The host asked its local user to approve this connection, and no answer arrived before this client's startup deadline. Ask the person at the host to approve when prompted, then start a new session; nothing was opened.",
            ))
        }
        _ => None,
    }
}
pub(super) fn connection(error: native_connection::Error) -> Option<Failure> {
    match error {
        native_connection::Error::Session(error) => session(error),
        _ => None,
    }
}
pub(super) fn observation(error: ObserverError) -> Option<Failure> {
    match error {
        ObserverError::Session(error)
        | ObserverError::Streaming(
            StreamingViewerError::Session(error)
            | StreamingViewerError::Control(ControlledViewerError::Session(error)),
        ) => session(error),
        ObserverError::Streaming(StreamingViewerError::Control(
            ControlledViewerError::LeaseRevoked(report),
        )) => Some(crate::terminal::failure(report)),
        #[cfg(all(target_os = "linux", feature = "linux-desktop"))]
        ObserverError::Streaming(StreamingViewerError::Control(
            ControlledViewerError::Microphone(error),
        )) => Some(super::microphone::failure(error)),
        _ => None,
    }
}
#[cfg(any(
    test,
    all(target_os = "linux", feature = "linux-desktop"),
    all(target_os = "macos", feature = "macos-desktop")
))]
pub(super) fn reconnect(error: native_connection::reconnect::Failure) -> Option<Failure> {
    use native_connection::reconnect::PeerClose;
    match native_connection::reconnect::peer_close(error) {
        Some(PeerClose::Session(reason)) => return crate::closure::host_close_code(reason),
        Some(PeerClose::Lease(reason)) => return Some(crate::terminal::closed_by_code(reason)),
        // Client-only close codes are rejected by the native receiving role.
        // Even a manually constructed error cannot fabricate a host report.
        Some(PeerClose::Client(_)) | None => {}
    }
    match error {
        native_connection::reconnect::Failure::Connection(error) => connection(error),
        native_connection::reconnect::Failure::Observation(error) => observation(error),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fr_wire::input_result::Stage;

    #[test]
    fn each_host_refusal_has_a_distinct_stable_code_through_every_startup_wrapper() {
        let cases = [
            (Reason::InvalidMessage, "host_invalid_message"),
            (Reason::UnsupportedVersion, "host_unsupported_version"),
            (Reason::UnsupportedProfile, "host_unsupported_profile"),
            (
                Reason::RequiredCapability,
                "host_required_capability_missing",
            ),
            (Reason::InvalidLimits, "host_invalid_limits"),
            (Reason::InvalidSelection, "host_invalid_selection"),
            (Reason::PermissionDenied, "host_permission_denied"),
            (Reason::LocalApprovalDenied, "host_local_approval_denied"),
            (Reason::ApprovalExpired, "host_approval_expired"),
            (Reason::ControlUnavailable, "host_control_unavailable"),
            (Reason::ResourceLimit, "host_resource_limit"),
            (Reason::InvalidState, "host_invalid_state"),
            (Reason::Expired, "host_session_expired"),
            (Reason::HostUnavailable, "host_unavailable"),
            (
                Reason::TailnetMembershipUnverifiable,
                "host_tailnet_membership_unverifiable",
            ),
        ];
        let mut codes = std::collections::BTreeSet::new();
        for (reason, expected) in cases {
            assert!(codes.insert(expected));
            let protocol = negotiation::Error::Refused(Refused::connection(reason));
            for error in [
                session_startup::Error::Protocol(protocol),
                session_startup::Error::ClientStartup(fr_client::startup::Error::Protocol(
                    protocol,
                )),
            ] {
                for failure in [
                    native_connection::reconnect::Failure::Connection(
                        native_connection::Error::Session(error),
                    ),
                    native_connection::reconnect::Failure::Observation(ObserverError::Session(
                        error,
                    )),
                    native_connection::reconnect::Failure::Observation(ObserverError::Streaming(
                        StreamingViewerError::Session(error),
                    )),
                ] {
                    assert!(!native_connection::reconnect::retryable(failure));
                }
                for result in [
                    session(error),
                    connection(native_connection::Error::Session(error)),
                    observation(ObserverError::Session(error)),
                    observation(ObserverError::Streaming(StreamingViewerError::Session(
                        error,
                    ))),
                    reconnect(native_connection::reconnect::Failure::Observation(
                        ObserverError::Session(error),
                    )),
                ] {
                    let failure = result.unwrap();
                    assert_eq!(failure.code, expected);
                    assert_eq!(failure.exit, 1);
                    assert_ne!(failure.next, "");
                }
            }
        }
    }

    #[test]
    fn a_startup_deadline_during_local_approval_is_named() {
        let failure = session(session_startup::Error::ClientStartup(
            fr_client::startup::Error::ApprovalUnanswered,
        ))
        .unwrap();
        assert_eq!(failure.code, "host_approval_unanswered");
        assert_eq!(failure.exit, 1);
        // A plain client startup expiry stays unnamed here.
        assert_eq!(
            session(session_startup::Error::ClientStartup(
                fr_client::startup::Error::Expired
            )),
            None
        );
    }

    #[test]
    fn local_timeouts_cancellation_and_cleanup_failures_are_never_host_refusals() {
        for error in [
            session_startup::Error::Cancelled,
            session_startup::Error::Expired,
            session_startup::Error::Closed,
            session_startup::Error::Protocol(negotiation::Error::Invalid),
        ] {
            assert_eq!(session(error), None);
        }
        assert_eq!(
            connection(native_connection::Error::Tailnet(
                fr_tailnet::Error::ScopeDenied
            )),
            None
        );
        assert_eq!(observation(ObserverError::Expired), None);
        for error in [
            native_connection::reconnect::Failure::Cleanup,
            native_connection::reconnect::Failure::CleanupExpired,
            native_connection::reconnect::Failure::Cancelled,
        ] {
            assert_eq!(reconnect(error), None);
        }
    }

    #[test]
    fn a_session_the_host_ended_is_named_by_its_report_and_keeps_the_reported_stages() {
        use fr_wire::closure::{Cleanup, Closed, ClosedReason, OutstandingEffects};
        let cases = [
            (ClosedReason::HostStopping, "host_stopped"),
            (ClosedReason::AuthorityExpired, "host_authority_expired"),
            (ClosedReason::PermissionLost, "host_permission_lost"),
            (ClosedReason::ViewInvalidated, "host_view_invalidated"),
            (ClosedReason::ProtocolError, "host_protocol_error"),
            (ClosedReason::HostFailure, "host_failure"),
            (ClosedReason::SessionReplaced, "host_session_replaced"),
        ];
        let mut codes = std::collections::BTreeSet::new();
        for (reason, expected) in cases {
            assert!(codes.insert(expected));
            let report = Closed {
                reason,
                cleanup: Cleanup::Incomplete,
                effects: OutstandingEffects::Known {
                    pending: 2,
                    uncertain: 1,
                },
            };
            let error = session_startup::Error::RemoteClosed(report);
            for failure in [
                native_connection::reconnect::Failure::Connection(
                    native_connection::Error::Session(error),
                ),
                native_connection::reconnect::Failure::Observation(ObserverError::Session(error)),
                native_connection::reconnect::Failure::Observation(ObserverError::Streaming(
                    StreamingViewerError::Session(error),
                )),
            ] {
                // The host decided; a new connection would not be this session.
                assert!(!native_connection::reconnect::retryable(failure));
                let named = reconnect(failure).unwrap();
                assert_eq!((named.code, named.exit), (expected, 1));
                let json = named.closure.unwrap().json();
                assert!(json.contains("\"request_acknowledged\":false"), "{json}");
                assert!(json.contains(&format!("\"reason\":\"{}\"", reason.code())));
                assert!(json.contains("\"cleanup_stage\":\"incomplete\""), "{json}");
                assert!(json.contains("\"pending\":2,\"uncertain\":1"), "{json}");
            }
        }
        // The host's answer to this client's own close request is not an error.
        assert_eq!(
            session(session_startup::Error::RemoteClosed(Closed {
                reason: ClosedReason::ClientRequested,
                cleanup: Cleanup::Complete,
                effects: OutstandingEffects::Unknown,
            })),
            None
        );
    }

    #[test]
    fn a_host_close_code_is_named_like_its_report_without_claiming_one() {
        use fr_transport::quic::{Error as Transport, PeerClose};
        use fr_wire::{closure::ClosedReason, lease_revoked::Reason as Lease};
        let cases = [
            (
                PeerClose::Session(ClosedReason::HostStopping),
                "host_stopped",
            ),
            (
                PeerClose::Session(ClosedReason::HostFailure),
                "host_failure",
            ),
            (PeerClose::Lease(Lease::LocalRevoke), "host_control_revoked"),
            (PeerClose::Lease(Lease::HostFailure), "host_control_failure"),
            (PeerClose::Lease(Lease::Suspended), "host_session_suspended"),
        ];
        for (peer, expected) in cases {
            let error = session_startup::Error::Transport(Transport::PeerClosed(peer));
            for failure in [
                native_connection::reconnect::Failure::Observation(ObserverError::Streaming(
                    StreamingViewerError::Session(error),
                )),
                native_connection::reconnect::Failure::Observation(ObserverError::Streaming(
                    StreamingViewerError::Control(ControlledViewerError::Session(error)),
                )),
            ] {
                let named = reconnect(failure).unwrap();
                assert_eq!((named.code, named.exit), (expected, 1));
                // No report arrived: none is shown.
                assert!(named.closure.is_none() && named.revocation.is_none());
            }
        }
        // The host's answer to this client's own close request is not an error.
        assert_eq!(
            reconnect(native_connection::reconnect::Failure::Observation(
                ObserverError::Streaming(StreamingViewerError::Session(
                    session_startup::Error::Transport(Transport::PeerClosed(PeerClose::Session(
                        ClosedReason::ClientRequested
                    )))
                ))
            )),
            None
        );
    }

    #[test]
    fn operation_and_effect_receipts_are_not_relabelled_as_startup_refusals() {
        for stage in [
            None,
            Some(Stage::Admitted),
            Some(Stage::SubmittedToOs),
            Some(Stage::Observed),
        ] {
            assert_eq!(
                message(Refused {
                    reason: Reason::Expired,
                    operation: Some(17),
                    stage
                }),
                None
            );
        }
    }
}

#[cfg(test)]
mod terminal_tests {
    use super::*;
    use fr_core::ids::InputLeaseId;
    use fr_wire::lease_revoked::{CleanupStage, EffectStage, Reason as EndReason, Revoked};

    #[test]
    fn authenticated_revocation_survives_the_actual_reconnect_error_wrappers() {
        let report = Revoked {
            lease: InputLeaseId::from_raw(19),
            reason: EndReason::LocalRevoke,
            cleanup: CleanupStage::Fenced,
            effects: EffectStage::Unknown,
        };
        let error = ObserverError::Streaming(StreamingViewerError::Control(
            ControlledViewerError::LeaseRevoked(report),
        ));
        let wrapped = native_connection::reconnect::Failure::Observation(error);
        let expected = crate::terminal::failure(report);
        assert_eq!(observation(error), Some(expected));
        assert_eq!(reconnect(wrapped), Some(expected));
        assert!(!native_connection::reconnect::retryable(wrapped));
    }

    #[test]
    fn local_closure_and_cleanup_errors_are_not_inferred_host_reports() {
        assert_eq!(
            observation(ObserverError::Streaming(StreamingViewerError::Control(
                ControlledViewerError::Closed,
            ))),
            None
        );
        for error in [
            native_connection::reconnect::Failure::Cleanup,
            native_connection::reconnect::Failure::CleanupExpired,
            native_connection::reconnect::Failure::Cancelled,
        ] {
            assert_eq!(reconnect(error), None);
        }
    }
}

#[cfg(test)]
// This file is loaded through #[path], so a bare `mod` would resolve to
// linux/closed_tests.rs.
#[path = "refusal/closed_tests.rs"]
mod closed_tests;
