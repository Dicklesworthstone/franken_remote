use super::*;
use fr_core::ids::InputLeaseId;
use fr_wire::{closure, lease_revoked};

fn closed(reason: closure::ClosedReason, cleanup: closure::Cleanup) -> ObserverError {
    ObserverError::Streaming(StreamingViewerError::Session(Error::RemoteClosed(
        closure::Closed {
            reason,
            cleanup,
            effects: closure::OutstandingEffects::Known {
                pending: 7,
                uncertain: 3,
            },
        },
    )))
}

fn revoked(reason: lease_revoked::Reason, cleanup: lease_revoked::CleanupStage) -> ObserverError {
    ObserverError::Streaming(StreamingViewerError::Control(
        ControlledViewerError::LeaseRevoked(lease_revoked::Revoked {
            lease: InputLeaseId::from_raw(19),
            reason,
            cleanup,
            effects: lease_revoked::EffectStage::ReceiptsPending,
        }),
    ))
}

fn adverse() -> Vec<ObserverError> {
    let mut errors = [
        closure::ClosedReason::HostStopping,
        closure::ClosedReason::AuthorityExpired,
        closure::ClosedReason::PermissionLost,
        closure::ClosedReason::ViewInvalidated,
        closure::ClosedReason::ProtocolError,
        closure::ClosedReason::HostFailure,
        closure::ClosedReason::SessionReplaced,
        closure::ClosedReason::GeometryChanged,
    ]
    .map(|reason| closed(reason, closure::Cleanup::Complete))
    .to_vec();
    errors.push(closed(
        closure::ClosedReason::ClientRequested,
        closure::Cleanup::Incomplete,
    ));
    errors.extend(
        [
            lease_revoked::Reason::LocalRevoke,
            lease_revoked::Reason::LeaseExpired,
            lease_revoked::Reason::ObservationEnded,
            lease_revoked::Reason::ViewInvalidated,
            lease_revoked::Reason::PermissionLost,
            lease_revoked::Reason::HostFailure,
            lease_revoked::Reason::Suspended,
            lease_revoked::Reason::GeometryChanged,
        ]
        .map(|reason| revoked(reason, lease_revoked::CleanupStage::Released)),
    );
    errors.push(revoked(
        lease_revoked::Reason::ClientRequested,
        lease_revoked::CleanupStage::Failed,
    ));
    errors
}

#[test]
fn only_successful_original_service_and_cleanup_permit_replacement() {
    assert!(orderly_closed(Ok(()), true, true, None, None));
    assert_eq!(ending(Ok(()), true, None, None), (end::OK, None));
    assert!(!orderly_closed(Ok(()), false, true, None, None));
    assert!(!orderly_closed(Ok(()), true, false, None, None));
    for stopped in [
        LocalStop::Hidden,
        LocalStop::InputRefused,
        LocalStop::PictureChanged,
        LocalStop::PresentationFailed,
    ] {
        assert_eq!(LocalStop::from_code(stopped as u32), Some(stopped));
        assert!(!orderly_closed(Ok(()), true, true, Some(stopped), None));
    }
    for code in [0, 5, u32::MAX] {
        assert_eq!(LocalStop::from_code(code), None);
    }
    for failure in [
        Failure::Cancelled,
        Failure::Notification,
        Failure::Connection(frd::native_connection::Error::Cancelled),
        Failure::Observation(ObserverError::Application),
        Failure::Cleanup,
        Failure::CleanupExpired,
        Failure::MissingRuntime,
    ] {
        assert!(!orderly_closed(Err(failure), true, true, None, None));
    }
}

#[test]
fn a_user_visible_cancel_is_not_proof_of_orderly_service_cleanup() {
    for failure in [
        Failure::Cancelled,
        Failure::Notification,
        Failure::Connection(frd::native_connection::Error::Cancelled),
    ] {
        assert_eq!(ending(Err(failure), true, None, None).0, end::OK);
        assert!(!orderly_closed(Err(failure), true, true, None, None));
    }
    // A locally requested close report alone does not turn failed service
    // into a successful original owner, either.
    let report = closed(
        closure::ClosedReason::ClientRequested,
        closure::Cleanup::Complete,
    );
    let failure = Failure::Observation(report);
    assert_eq!(ending(Err(failure), true, None, None).0, end::OK);
    assert!(!orderly_closed(Err(failure), true, true, None, None));
}

#[test]
fn a_focus_close_preserves_hidden_and_needs_actual_service_and_cleanup_success() {
    let hidden = Some(LocalStop::Hidden);
    assert!(focus_closed(Ok(()), true, true, hidden, None));
    assert_eq!(
        ending(Ok(()), true, hidden, None),
        (end::CONTROL_STOPPED, Some("Hidden".into()))
    );
    assert!(!orderly_closed(Ok(()), true, true, hidden, None));
    assert!(!focus_closed(Ok(()), false, true, hidden, None));
    assert!(!focus_closed(Ok(()), true, false, hidden, None));
    for stopped in [
        None,
        Some(LocalStop::InputRefused),
        Some(LocalStop::PictureChanged),
        Some(LocalStop::PresentationFailed),
    ] {
        assert!(!focus_closed(Ok(()), true, true, stopped, None));
    }
    for failure in [
        Failure::Cancelled,
        Failure::Notification,
        Failure::Connection(frd::native_connection::Error::Cancelled),
        Failure::Observation(ObserverError::Application),
        Failure::Cleanup,
        Failure::CleanupExpired,
        Failure::MissingRuntime,
    ] {
        assert!(!focus_closed(Err(failure), true, true, hidden, None));
    }
    for terminal in adverse() {
        assert!(!focus_closed(Ok(()), true, true, hidden, Some(terminal)));
        assert_eq!(
            ending(Ok(()), true, hidden, Some(terminal)),
            (
                end::SESSION_FAILED,
                Some(format!("{:?}", Failure::Observation(terminal)))
            )
        );
    }
}

#[test]
fn adverse_reports_survive_close_and_local_stop_races_with_all_effect_fields() {
    for terminal in adverse() {
        let detail = Some(format!("{:?}", Failure::Observation(terminal)));
        for result in [
            Ok(()),
            Err(Failure::Cancelled),
            Err(Failure::Observation(ObserverError::Application)),
        ] {
            for local_close in [false, true] {
                for stopped in [None, Some(LocalStop::Hidden), Some(LocalStop::InputRefused)] {
                    assert_eq!(
                        ending(result, local_close, stopped, Some(terminal)),
                        (end::SESSION_FAILED, detail.clone()),
                    );
                    assert!(!orderly_closed(
                        result,
                        true,
                        local_close,
                        stopped,
                        Some(terminal)
                    ));
                }
            }
        }
    }
}

#[test]
fn an_original_report_in_the_result_does_not_need_a_duplicate_terminal_slot() {
    for terminal in adverse() {
        let failure = Failure::Observation(terminal);
        for local_close in [false, true] {
            for stopped in [None, Some(LocalStop::InputRefused)] {
                assert_eq!(
                    ending(Err(failure), local_close, stopped, None),
                    (end::SESSION_FAILED, Some(format!("{failure:?}"))),
                );
                assert!(!orderly_closed(
                    Err(failure),
                    true,
                    local_close,
                    stopped,
                    None
                ));
            }
        }
    }
}

#[test]
fn cleanup_failures_remain_primary_and_retain_the_original_report() {
    for failure in [Failure::Cleanup, Failure::CleanupExpired] {
        assert_eq!(
            ending(Err(failure), true, Some(LocalStop::Hidden), None),
            (end::INTERNAL, Some(format!("{failure:?}"))),
        );
        for terminal in adverse() {
            let detail = format!(
                "{failure:?}; terminal: {:?}",
                Failure::Observation(terminal)
            );
            assert_eq!(
                ending(Err(failure), true, Some(LocalStop::Hidden), Some(terminal)),
                (end::INTERNAL, Some(detail)),
            );
            assert!(!orderly_closed(
                Err(failure),
                true,
                true,
                None,
                Some(terminal)
            ));
        }
    }
}

#[test]
fn a_local_close_does_not_convert_unreported_observer_failure_into_success() {
    let failure = Failure::Observation(ObserverError::Application);
    assert_eq!(
        ending(Err(failure), true, None, None),
        (end::SESSION_FAILED, Some(format!("{failure:?}"))),
    );
    assert_eq!(
        ending(Ok(()), false, Some(LocalStop::Hidden), None),
        (end::CONTROL_STOPPED, Some("Hidden".into())),
    );
    assert_eq!(ending(Ok(()), false, None, None), (end::HOST_CLOSED, None));
}

#[test]
fn a_later_local_close_preserves_the_first_control_stop_reason() {
    for stopped in [
        LocalStop::Hidden,
        LocalStop::InputRefused,
        LocalStop::PictureChanged,
    ] {
        for result in [
            Ok(()),
            Err(Failure::Observation(ObserverError::Application)),
        ] {
            for local_close in [false, true] {
                assert_eq!(
                    ending(result, local_close, Some(stopped), None),
                    (end::CONTROL_STOPPED, Some(format!("{stopped:?}"))),
                );
                assert!(!orderly_closed(
                    result,
                    true,
                    local_close,
                    Some(stopped),
                    None
                ));
            }
        }
    }
    assert_eq!(ending(Ok(()), true, None, None), (end::OK, None));
    assert!(orderly_closed(Ok(()), true, true, None, None));
}

#[test]
fn requested_reports_are_expected_only_when_their_cleanup_did_not_fail() {
    for cleanup in [closure::Cleanup::Unconfirmed, closure::Cleanup::Complete] {
        assert!(requested_terminal(closed(
            closure::ClosedReason::ClientRequested,
            cleanup
        )));
    }
    for cleanup in [
        lease_revoked::CleanupStage::Fenced,
        lease_revoked::CleanupStage::Released,
    ] {
        for reason in [
            lease_revoked::Reason::ClientRequested,
            lease_revoked::Reason::SessionEnded,
        ] {
            assert!(requested_terminal(revoked(reason, cleanup)));
        }
    }
    for terminal in adverse() {
        assert!(!requested_terminal(terminal));
    }
}

#[test]
fn connection_refusals_keep_their_reason_even_after_a_local_close() {
    use fr_tailnet::Error as T;
    use frd::native_connection::Error as C;
    for (failure, expected) in [
        (
            Failure::Connection(C::Tailnet(T::NameUnresolved)),
            end::NAME_UNRESOLVED,
        ),
        (
            Failure::Connection(C::Tailnet(T::OutsideTailnet)),
            end::OUTSIDE_TAILNET,
        ),
        (
            Failure::Connection(C::Tailnet(T::IdentityChanged)),
            end::IDENTITY_CHANGED,
        ),
        (
            Failure::Connection(C::Tailnet(T::NativeHandshake)),
            end::TLS_REFUSED,
        ),
        (
            Failure::Connection(C::Tailnet(T::PeerCertificateRejected)),
            end::TLS_REFUSED,
        ),
        (
            Failure::Connection(C::Tailnet(T::HandshakeTimeout)),
            end::UNREACHABLE,
        ),
        (Failure::Connection(C::Tailnet(T::HostBusy)), end::HOST_BUSY),
        (
            Failure::Connection(C::Session(Error::Denied)),
            end::HOST_REFUSED,
        ),
    ] {
        for local_close in [false, true] {
            assert_eq!(
                ending(Err(failure), local_close, None, None),
                (expected, Some(format!("{failure:?}"))),
            );
        }
    }
    assert_eq!(classify(Failure::Cancelled, false), end::CANCELLED);
}

#[test]
fn presentation_failure_closes_viewing_and_never_allows_resize_replacement() {
    let stopped = Some(LocalStop::PresentationFailed);
    for result in [
        Ok(()),
        Err(Failure::Cancelled),
        Err(Failure::Notification),
        Err(Failure::Connection(
            frd::native_connection::Error::Cancelled,
        )),
        Err(Failure::Observation(ObserverError::Application)),
    ] {
        assert_eq!(
            ending(result, true, stopped, None),
            (end::SESSION_FAILED, Some("PresentationFailed".into())),
        );
        assert!(!orderly_closed(result, true, true, stopped, None));
    }
    // A renderer failure cannot conceal the original host's report, a failed
    // cleanup, or a refused connection even though it also requested closure.
    for terminal in adverse() {
        assert_eq!(
            ending(Err(Failure::Cancelled), true, stopped, Some(terminal)),
            (
                end::SESSION_FAILED,
                Some(format!("{:?}", Failure::Observation(terminal))),
            ),
        );
    }
    for failure in [Failure::Cleanup, Failure::CleanupExpired] {
        assert_eq!(
            ending(Err(failure), true, stopped, None),
            (end::INTERNAL, Some(format!("{failure:?}"))),
        );
    }
    let refused = Failure::Connection(frd::native_connection::Error::Tailnet(
        fr_tailnet::Error::PeerCertificateRejected,
    ));
    assert_eq!(
        ending(Err(refused), true, stopped, None),
        (end::TLS_REFUSED, Some(format!("{refused:?}"))),
    );
}

#[test]
fn retryable_service_failure_requires_positive_original_cleanup() {
    use fr_tailnet::Error as T;
    use frd::native_connection::Error as C;
    for result in [
        Ok(()),
        Err(Failure::Connection(C::Tailnet(T::NameUnresolved))),
        Err(Failure::Connection(C::Tailnet(T::HandshakeTimeout))),
        Err(Failure::Connection(C::Tailnet(T::HostBusy))),
    ] {
        assert!(!reconnect_ready(result, false, None));
        assert!(reconnect_ready(result, true, None));
    }
}

#[test]
fn late_cleanup_collection_cannot_repair_supervisor_failure() {
    for failure in [
        Failure::Cleanup,
        Failure::CleanupExpired,
        Failure::Clock,
        Failure::MissingRuntime,
        Failure::InvalidPolicy,
    ] {
        for callback_completed in [false, true] {
            assert!(!reconnect_ready(Err(failure), callback_completed, None));
        }
    }
}

#[test]
fn reconnect_cleanup_never_hides_original_host_revocation() {
    use fr_tailnet::Error as T;
    use frd::native_connection::Error as C;
    for result in [
        Ok(()),
        Err(Failure::Cancelled),
        Err(Failure::Notification),
        Err(Failure::Connection(C::Tailnet(T::HandshakeTimeout))),
    ] {
        for terminal in [
            closed(
                closure::ClosedReason::PermissionLost,
                closure::Cleanup::Complete,
            ),
            closed(
                closure::ClosedReason::HostFailure,
                closure::Cleanup::Incomplete,
            ),
            revoked(
                lease_revoked::Reason::LocalRevoke,
                lease_revoked::CleanupStage::Released,
            ),
            revoked(
                lease_revoked::Reason::PermissionLost,
                lease_revoked::CleanupStage::Released,
            ),
            revoked(
                lease_revoked::Reason::ClientRequested,
                lease_revoked::CleanupStage::Failed,
            ),
        ] {
            assert!(!reconnect_ready(result, true, Some(terminal)));
            assert!(!reconnect_ready(
                Err(Failure::Observation(terminal)),
                true,
                None
            ));
        }
    }
}

#[test]
fn native_window_reconnects_preserve_security_refusals_after_cleanup() {
    use fr_tailnet::Error as T;
    use frd::native_connection::Error as C;
    for error in [
        T::OutsideTailnet,
        T::IdentityChanged,
        T::IdentityMismatch,
        T::AddressMismatch,
        T::PeerCertificateRejected,
        T::CertificateRejected,
        T::InvalidTrustStore,
        T::NativeHandshake,
        T::UntrustedLocalApi,
        T::LocalApiDenied,
        T::SharedPeer,
        T::ScopeDenied,
        T::ExplicitScopeRequired,
        T::MachineNotAuthorized,
        T::CapabilityDenied,
        T::Revoked,
    ] {
        assert!(!reconnect_ready(
            Err(Failure::Connection(C::Tailnet(error))),
            true,
            None
        ));
        for failure in session_failures(Error::Admission(error)) {
            assert!(!reconnect_ready(Err(failure), true, None));
            if let Failure::Observation(terminal) = failure {
                assert!(!reconnect_ready(
                    Err(Failure::Cancelled),
                    true,
                    Some(terminal)
                ));
            }
        }
    }
}

#[test]
fn persistent_window_recovery_preserves_clean_session_ends_and_local_failures() {
    for failure in [
        Failure::Cancelled,
        Failure::Notification,
        Failure::Connection(frd::native_connection::Error::Cancelled),
        Failure::Observation(ObserverError::Application),
        Failure::Observation(closed(
            closure::ClosedReason::HostStopping,
            closure::Cleanup::Complete,
        )),
        Failure::Observation(revoked(
            lease_revoked::Reason::SessionEnded,
            lease_revoked::CleanupStage::Released,
        )),
        Failure::Observation(revoked(
            lease_revoked::Reason::LeaseExpired,
            lease_revoked::CleanupStage::Released,
        )),
    ] {
        assert!(reconnect_ready(Err(failure), true, None));
        assert!(!reconnect_ready(Err(failure), false, None));
    }
}

#[test]
fn full_reports_and_close_code_fallbacks_preserve_explicit_reconnect_vetoes() {
    use fr_transport::quic::Error as T;
    use frd::native_connection::{Error as C, reconnect::PeerClose};

    for report in [
        closure::Closed {
            reason: closure::ClosedReason::PermissionLost,
            cleanup: closure::Cleanup::Complete,
            effects: closure::OutstandingEffects::Known {
                pending: 0,
                uncertain: 0,
            },
        },
        closure::Closed {
            reason: closure::ClosedReason::HostStopping,
            cleanup: closure::Cleanup::Incomplete,
            effects: closure::OutstandingEffects::Known {
                pending: 1,
                uncertain: 1,
            },
        },
    ] {
        for failure in [
            Failure::Connection(C::Session(Error::RemoteClosed(report))),
            Failure::Observation(ObserverError::Session(Error::RemoteClosed(report))),
            Failure::Observation(ObserverError::Streaming(StreamingViewerError::Control(
                ControlledViewerError::Session(Error::RemoteClosed(report)),
            ))),
        ] {
            assert!(!reconnect_ready(Err(failure), true, None));
        }
    }
    for (peer, allowed) in [
        (PeerClose::Lease(lease_revoked::Reason::LocalRevoke), false),
        (
            PeerClose::Lease(lease_revoked::Reason::PermissionLost),
            false,
        ),
        (
            PeerClose::Session(closure::ClosedReason::PermissionLost),
            false,
        ),
        (
            PeerClose::Session(closure::ClosedReason::ProtocolError),
            false,
        ),
        (PeerClose::Lease(lease_revoked::Reason::SessionEnded), true),
    ] {
        let failure = Failure::Observation(ObserverError::Transport(T::PeerClosed(peer)));
        assert_eq!(reconnect_ready(Err(failure), true, None), allowed);
        assert!(!reconnect_ready(Err(failure), false, None));
    }
}

fn session_failures(error: Error) -> [Failure; 4] {
    [
        Failure::Connection(frd::native_connection::Error::Session(error)),
        Failure::Observation(ObserverError::Session(error)),
        Failure::Observation(ObserverError::Streaming(StreamingViewerError::Session(
            error,
        ))),
        Failure::Observation(ObserverError::Streaming(StreamingViewerError::Control(
            ControlledViewerError::Session(error),
        ))),
    ]
}

#[test]
fn explicit_host_denial_survives_startup_wrappers_and_racing_local_close() {
    use fr_client::startup::Error as Startup;
    use fr_wire::{
        negotiation::Error as Protocol,
        refusal::{Reason, Refused},
    };

    let mut denials = vec![Error::Denied];
    for reason in [
        Reason::PermissionDenied,
        Reason::LocalApprovalDenied,
        Reason::ControlUnavailable,
    ] {
        let report = Refused::connection(reason);
        denials.push(Error::Protocol(Protocol::Refused(report)));
        denials.push(Error::ClientStartup(Startup::Protocol(Protocol::Refused(
            report,
        ))));
    }
    for error in denials {
        for failure in session_failures(error) {
            assert!(!reconnect_ready(Err(failure), true, None));
            if let Failure::Observation(terminal) = failure {
                for result in [Ok(()), Err(Failure::Cancelled), Err(Failure::Notification)] {
                    assert!(!reconnect_ready(result, true, Some(terminal)));
                }
            }
        }
    }
}

#[test]
fn original_clock_failure_cannot_be_retried_as_ordinary_session_expiry() {
    use fr_client::startup::Error as Startup;
    use fr_tailnet::Error as T;
    use frd::native_connection::Error as C;

    assert!(!reconnect_ready(
        Err(Failure::Connection(C::Tailnet(T::Clock))),
        true,
        None
    ));
    for error in [
        Error::Clock,
        Error::Admission(T::Clock),
        Error::ClientStartup(Startup::Clock),
    ] {
        for failure in session_failures(error) {
            assert!(!reconnect_ready(Err(failure), true, None));
        }
    }
    for error in [
        Error::Expired,
        Error::Admission(T::Expired),
        Error::ClientStartup(Startup::Expired),
        Error::ClientStartup(Startup::ApprovalUnanswered),
    ] {
        for failure in session_failures(error) {
            assert!(reconnect_ready(Err(failure), true, None));
            assert!(!reconnect_ready(Err(failure), false, None));
        }
    }
}

#[test]
fn temporary_startup_refusals_keep_the_windows_recovery_choice() {
    use fr_client::startup::Error as Startup;
    use fr_wire::{
        negotiation::Error as Protocol,
        refusal::{Reason, Refused},
    };

    for reason in [
        Reason::ApprovalExpired,
        Reason::Expired,
        Reason::HostUnavailable,
        Reason::ResourceLimit,
    ] {
        let report = Refused::connection(reason);
        for error in [
            Error::Protocol(Protocol::Refused(report)),
            Error::ClientStartup(Startup::Protocol(Protocol::Refused(report))),
        ] {
            for failure in session_failures(error) {
                assert!(reconnect_ready(Err(failure), true, None));
                assert!(!reconnect_ready(Err(failure), false, None));
            }
        }
    }
}

fn clock_observation_errors(error: frd::media::clock::Error) -> [ObserverError; 2] {
    [
        ObserverError::Clock(error),
        ObserverError::Streaming(StreamingViewerError::Control(ControlledViewerError::Clock(
            error,
        ))),
    ]
}

#[test]
fn native_clock_faults_remain_terminal_before_and_after_control_handoff() {
    use fr_client::clock::Error as Client;
    use fr_media::freshness::Error as Freshness;
    use fr_transport::quic::Error as Transport;
    use frd::media::clock::Error as Clock;

    for error in [
        Clock::Clock,
        Clock::Transport(Transport::Clock),
        Clock::Client(Client::ClockRegression),
        Clock::Client(Client::ClockOverflow),
        Clock::Client(Client::HostClockRegression),
        Clock::Client(Client::Correlation(Freshness::InvalidClock)),
        Clock::Client(Client::Correlation(Freshness::ClockRegression)),
        Clock::Client(Client::Correlation(Freshness::ClockOverflow)),
    ] {
        for terminal in clock_observation_errors(error) {
            for cleaned in [false, true] {
                assert!(!reconnect_ready(
                    Err(Failure::Observation(terminal)),
                    cleaned,
                    None
                ));
                // A later local close/notification cannot hide the original
                // clock failure even when bounded native cleanup succeeds.
                for result in [Ok(()), Err(Failure::Cancelled), Err(Failure::Notification)] {
                    assert!(!reconnect_ready(result, cleaned, Some(terminal)));
                }
            }
        }
    }
}

#[test]
fn native_clock_deadlines_preserve_recovery_only_after_original_cleanup() {
    use fr_client::clock::Error as Client;
    use fr_media::freshness::Error as Freshness;
    use fr_transport::quic::Error as Transport;
    use frd::media::clock::Error as Clock;

    for error in [
        Clock::Expired,
        Clock::Client(Client::Expired),
        Clock::Transport(Transport::Expired),
        Clock::Client(Client::Correlation(Freshness::ClockExpired)),
    ] {
        for terminal in clock_observation_errors(error) {
            for cleaned in [false, true] {
                assert_eq!(
                    reconnect_ready(Err(Failure::Observation(terminal)), cleaned, None),
                    cleaned
                );
                assert_eq!(
                    reconnect_ready(Err(Failure::Cancelled), cleaned, Some(terminal)),
                    cleaned
                );
            }
            for failure in [Failure::Clock, Failure::Cleanup, Failure::CleanupExpired] {
                assert!(!reconnect_ready(Err(failure), true, Some(terminal)));
            }
        }
    }
}

fn transport_observation_errors(error: fr_transport::quic::Error) -> Vec<ObserverError> {
    use frd::{
        display_selection::Error as Display,
        input_quic::Error as Input,
        media::{
            PresentedStateError as Presented, ReceiverFeedbackError as Feedback,
            decoder_startup::Error as Decoder,
        },
        media_quic::{
            Error as Media, recovery::Error as Recovery, replacement::Error as Replacement,
        },
    };

    vec![
        ObserverError::Transport(error),
        ObserverError::Input(Input::Transport(error)),
        ObserverError::Media(Media::Transport(error)),
        ObserverError::Decoder(Decoder::Transport(error)),
        ObserverError::Display(Display::Transport(error)),
        ObserverError::Display(Display::Decoder(Decoder::Transport(error))),
        ObserverError::Streaming(StreamingViewerError::Transport(error)),
        ObserverError::Streaming(StreamingViewerError::Startup(Decoder::Transport(error))),
        ObserverError::Streaming(StreamingViewerError::Routes(Media::Transport(error))),
        ObserverError::Streaming(StreamingViewerError::Recovery(Recovery::Transport(error))),
        ObserverError::Streaming(StreamingViewerError::Replacement(Replacement::Transport(
            error,
        ))),
        ObserverError::Streaming(StreamingViewerError::Replacement(Replacement::Media(
            Media::Transport(error),
        ))),
        ObserverError::Streaming(StreamingViewerError::Feedback(Feedback::Transport(error))),
        ObserverError::Streaming(StreamingViewerError::PresentedState(Presented::Transport(
            error,
        ))),
        ObserverError::Streaming(StreamingViewerError::Control(ControlledViewerError::Media(
            Media::Transport(error),
        ))),
        ObserverError::Streaming(StreamingViewerError::Control(ControlledViewerError::Input(
            Input::Transport(error),
        ))),
    ]
}

#[test]
fn transport_clock_faults_keep_their_cause_through_native_owners() {
    use fr_transport::quic::Error as Transport;
    use frd::{
        input_quic::Error as Input,
        media::{
            PresentedStateError as Presented, ReceiverFeedbackError as Feedback,
            decoder_startup::Error as Decoder,
        },
        media_quic::{Error as Media, replacement::Error as Replacement},
    };

    for (error, recoverable) in [(Transport::Clock, false), (Transport::Expired, true)] {
        let mut failures = transport_observation_errors(error)
            .into_iter()
            .map(Failure::Observation)
            .collect::<Vec<_>>();
        for session in [
            Error::Transport(error),
            Error::Input(Input::Transport(error)),
            Error::MediaTransport(Media::Transport(error)),
            Error::DecoderStartup(Decoder::Transport(error)),
            Error::ReferenceRecovery(Replacement::Transport(error)),
            Error::ReferenceRecovery(Replacement::Media(Media::Transport(error))),
            Error::ReceiverFeedback(Feedback::Transport(error)),
            Error::PresentedState(Presented::Transport(error)),
        ] {
            failures.extend(session_failures(session));
        }
        for failure in failures {
            for cleaned in [false, true] {
                assert_eq!(
                    reconnect_ready(Err(failure), cleaned, None),
                    cleaned && recoverable
                );
                if let Failure::Observation(terminal) = failure {
                    for result in [Ok(()), Err(Failure::Cancelled), Err(Failure::Notification)] {
                        assert_eq!(
                            reconnect_ready(result, cleaned, Some(terminal)),
                            cleaned && recoverable
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn native_presentation_and_control_clock_faults_cannot_reopen_the_owner() {
    use fr_client::input::{
        Error as ClientInput, StopReason, presentation::Error as View, viewport::Error as Viewport,
    };
    use fr_media::freshness::Error as Freshness;
    use frd::{
        display_selection::Error as Display, input_quic::Error as Input,
        media::ReceiverFeedbackError as Feedback,
    };

    let regression = ClientInput::Stopped(StopReason::ClockRegression);
    let mut terminals = vec![
        ObserverError::Display(Display::Clock),
        ObserverError::Input(Input::Clock),
        ObserverError::Streaming(StreamingViewerError::Feedback(Feedback::Clock)),
        ObserverError::Streaming(StreamingViewerError::Control(ControlledViewerError::Input(
            Input::Clock,
        ))),
        ObserverError::Streaming(StreamingViewerError::Control(ControlledViewerError::View(
            View::Input(regression),
        ))),
        ObserverError::Streaming(StreamingViewerError::Control(
            ControlledViewerError::Viewport(Viewport::Input(regression)),
        )),
    ];
    for error in [
        Freshness::InvalidClock,
        Freshness::ClockRegression,
        Freshness::ClockOverflow,
    ] {
        terminals.push(ObserverError::Streaming(StreamingViewerError::Freshness(
            error,
        )));
        terminals.push(ObserverError::Streaming(StreamingViewerError::Control(
            ControlledViewerError::View(View::Media(error)),
        )));
    }
    for terminal in terminals {
        assert!(!reconnect_ready(
            Err(Failure::Observation(terminal)),
            true,
            None
        ));
        assert!(!reconnect_ready(
            Err(Failure::Cancelled),
            true,
            Some(terminal)
        ));
    }
    for session in [
        Error::Input(Input::Clock),
        Error::ReceiverFeedback(Feedback::Clock),
    ] {
        for failure in session_failures(session) {
            assert!(!reconnect_ready(Err(failure), true, None));
        }
    }
}

#[test]
fn stale_presentation_evidence_still_allows_explicit_recovery_after_cleanup() {
    use fr_client::input::{
        Error as ClientInput, StopReason, presentation::Error as View, viewport::Error as Viewport,
    };
    use fr_media::freshness::Error as Freshness;
    use frd::{display_selection::Error as Display, input_quic::Error as Input};

    let stale = ClientInput::Stopped(StopReason::ViewStale);
    let mut terminals = vec![
        ObserverError::Display(Display::Expired),
        ObserverError::Input(Input::TicketExpired),
        ObserverError::Streaming(StreamingViewerError::Control(ControlledViewerError::Input(
            Input::TicketExpired,
        ))),
        ObserverError::Streaming(StreamingViewerError::Control(ControlledViewerError::View(
            View::Input(stale),
        ))),
        ObserverError::Streaming(StreamingViewerError::Control(
            ControlledViewerError::Viewport(Viewport::Input(stale)),
        )),
    ];
    for error in [
        Freshness::ClockExpired,
        Freshness::SourceStale,
        Freshness::QueueExpired,
    ] {
        terminals.push(ObserverError::Streaming(StreamingViewerError::Freshness(
            error,
        )));
        terminals.push(ObserverError::Streaming(StreamingViewerError::Control(
            ControlledViewerError::View(View::Media(error)),
        )));
    }
    for terminal in terminals {
        for cleaned in [false, true] {
            assert_eq!(
                reconnect_ready(Err(Failure::Observation(terminal)), cleaned, None),
                cleaned
            );
            assert_eq!(
                reconnect_ready(Err(Failure::Cancelled), cleaned, Some(terminal)),
                cleaned
            );
        }
    }
}
