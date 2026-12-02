//! Completion evidence for the native mobile and Windows session owner.
//! Local cancellation is a user-visible end, but positive original cleanup
//! and the original failure policy separately govern a fresh connection.
use frd::{
    native_connection::reconnect::Failure,
    session_startup::{ControlledViewerError, Error, ObserverError, StreamingViewerError},
};

/// Why a session ended (`FR_END_*` in `include/fr_mobile.h`). Content-free.
pub mod end {
    pub const OK: u32 = 0;
    pub const HOST_CLOSED: u32 = 1;
    pub const NAME_UNRESOLVED: u32 = 2;
    pub const OUTSIDE_TAILNET: u32 = 3;
    pub const IDENTITY_CHANGED: u32 = 4;
    pub const TLS_REFUSED: u32 = 5;
    pub const UNREACHABLE: u32 = 6;
    pub const HOST_REFUSED: u32 = 7;
    pub const SESSION_FAILED: u32 = 8;
    pub const CANCELLED: u32 = 9;
    pub const INTERNAL: u32 = 10;
    /// Control stopped on this device (the view left the screen, input was
    /// refused, or the picture changed size), and the session with it.
    pub const CONTROL_STOPPED: u32 = 11;
    /// The host is serving another viewer (one at a time).
    pub const HOST_BUSY: u32 = 12;
}

/// Why this device stopped its native session. Control stops name
/// `CONTROL_STOPPED`; a failed presentation surface names `SESSION_FAILED`.
/// The first reason recorded wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(super) enum LocalStop {
    Hidden = 1,
    InputRefused = 2,
    PictureChanged = 3,
    PresentationFailed = 4,
}
impl LocalStop {
    pub(super) const fn from_code(code: u32) -> Option<Self> {
        match code {
            1 => Some(Self::Hidden),
            2 => Some(Self::InputRefused),
            3 => Some(Self::PictureChanged),
            4 => Some(Self::PresentationFailed),
            _ => None,
        }
    }
}

/// Proof used only to reopen viewing after a local window resize. The
/// supervisor returns success after the original owner's bounded cleanup;
/// cancellation classified as `OK` does not establish that success.
pub(super) fn orderly_closed(
    result: Result<(), Failure>,
    service_succeeded: bool,
    closed: bool,
    stopped: Option<LocalStop>,
    terminal: Option<ObserverError>,
) -> bool {
    result.is_ok() && service_succeeded && closed && stopped.is_none() && terminal.is_none()
}

/// Separate proof for an explicitly requested focus-close. Hidden remains a
/// control stop in `ending`; only actual original service and cleanup success
/// allows the native shell to consider a NEW viewing session. Callers must also
/// retain the original focus-close request and require a new foreground choice.
pub(super) fn focus_closed(
    result: Result<(), Failure>,
    service_succeeded: bool,
    closed: bool,
    stopped: Option<LocalStop>,
    terminal: Option<ObserverError>,
) -> bool {
    result.is_ok()
        && service_succeeded
        && closed
        && stopped == Some(LocalStop::Hidden)
        && terminal.is_none()
}

/// The native window's persistent reconnect intent can outlive transient
/// session failures, including a clean host `SessionEnded` report and local
/// input/presentation failure. It never stands in for original native cleanup.
///
/// Keep this window policy separate from the supervisor's bounded per-command
/// retries. Cleanup/clock failure, explicit revocation and identity refusal
/// still fence the entire original window intent. Collection after a timed-out
/// cleanup never upgrades its receipt.
pub(super) fn reconnect_ready(
    result: Result<(), Failure>,
    cleanup_succeeded: bool,
    terminal: Option<ObserverError>,
) -> bool {
    cleanup_succeeded
        && !result.is_err_and(reconnect_veto)
        && terminal.is_none_or(|error| !reconnect_veto(Failure::Observation(error)))
}

fn reconnect_veto(failure: Failure) -> bool {
    use fr_wire::{closure, lease_revoked};
    use frd::native_connection::{Error as C, reconnect::PeerClose};

    let closed = |reason| {
        matches!(
            reason,
            closure::ClosedReason::PermissionLost | closure::ClosedReason::ProtocolError
        )
    };
    let revoked = |reason| {
        matches!(
            reason,
            lease_revoked::Reason::LocalRevoke | lease_revoked::Reason::PermissionLost
        )
    };
    match failure {
        Failure::Clock
        | Failure::Cleanup
        | Failure::CleanupExpired
        | Failure::MissingRuntime
        | Failure::InvalidPolicy
        | Failure::ObservationOnly
        | Failure::ControlCapableOnly => true,
        Failure::Connection(C::Tailnet(error)) if admission_veto(error) => true,
        Failure::Observation(error) if observation_clock_veto(error) => true,
        Failure::Connection(C::Session(error))
        | Failure::Observation(
            ObserverError::Session(error)
            | ObserverError::Streaming(
                StreamingViewerError::Session(error)
                | StreamingViewerError::Control(ControlledViewerError::Session(error)),
            ),
        ) if session_reconnect_veto(error) => true,
        Failure::Connection(C::Session(Error::RemoteClosed(report)))
        | Failure::Observation(
            ObserverError::Session(Error::RemoteClosed(report))
            | ObserverError::Streaming(
                StreamingViewerError::Session(Error::RemoteClosed(report))
                | StreamingViewerError::Control(ControlledViewerError::Session(Error::RemoteClosed(
                    report,
                ))),
            ),
        ) => report.cleanup == closure::Cleanup::Incomplete || closed(report.reason),
        Failure::Observation(ObserverError::Streaming(StreamingViewerError::Control(
            ControlledViewerError::LeaseRevoked(report),
        ))) => report.cleanup == lease_revoked::CleanupStage::Failed || revoked(report.reason),
        _ => match frd::native_connection::reconnect::peer_close(failure) {
            Some(PeerClose::Session(reason)) => closed(reason),
            Some(PeerClose::Lease(reason)) => revoked(reason),
            Some(PeerClose::Client(_)) => true,
            None => false,
        },
    }
}

/// A native monotonic-clock fault remains terminal through the observer's
/// setup and streaming owners. Expiry and stale evidence retain their existing
/// recovery policy; these matches name only explicit clock failures.
fn observation_clock_veto(error: ObserverError) -> bool {
    use fr_transport::quic::Error as Transport;
    use frd::{
        display_selection::Error as Display, input_quic::Error as Input,
        media::decoder_startup::Error as Decoder, media_quic::Error as Media,
    };

    match error {
        ObserverError::Clock(error) => clock_reconnect_veto(error),
        ObserverError::Streaming(error) => streaming_clock_veto(error),
        ObserverError::Transport(Transport::Clock)
        | ObserverError::Input(Input::Clock | Input::Transport(Transport::Clock))
        | ObserverError::Media(Media::Transport(Transport::Clock))
        | ObserverError::Decoder(Decoder::Transport(Transport::Clock))
        | ObserverError::Display(
            Display::Clock
            | Display::Transport(Transport::Clock)
            | Display::Decoder(Decoder::Transport(Transport::Clock)),
        ) => true,
        _ => false,
    }
}

fn streaming_clock_veto(error: StreamingViewerError) -> bool {
    use fr_client::input::{
        Error as ClientInput, StopReason, presentation::Error as View, viewport::Error as Viewport,
    };
    use fr_transport::quic::Error as Transport;
    use frd::{
        input_quic::Error as Input,
        media::{
            PresentedStateError as Presented, ReceiverFeedbackError as Feedback,
            decoder_startup::Error as Decoder,
        },
        media_quic::{
            Error as Media, recovery::Error as Recovery, replacement::Error as Replacement,
        },
    };

    match error {
        StreamingViewerError::Control(ControlledViewerError::Clock(error)) => {
            clock_reconnect_veto(error)
        }
        StreamingViewerError::Freshness(error)
        | StreamingViewerError::Control(ControlledViewerError::View(View::Media(error))) => {
            freshness_clock_veto(error)
        }
        StreamingViewerError::Transport(Transport::Clock)
        | StreamingViewerError::Startup(Decoder::Transport(Transport::Clock))
        | StreamingViewerError::Routes(Media::Transport(Transport::Clock))
        | StreamingViewerError::Recovery(Recovery::Transport(Transport::Clock))
        | StreamingViewerError::Replacement(
            Replacement::Transport(Transport::Clock)
            | Replacement::Media(Media::Transport(Transport::Clock)),
        )
        | StreamingViewerError::Feedback(Feedback::Clock | Feedback::Transport(Transport::Clock))
        | StreamingViewerError::PresentedState(Presented::Transport(Transport::Clock))
        | StreamingViewerError::Control(
            ControlledViewerError::Media(Media::Transport(Transport::Clock))
            | ControlledViewerError::Input(Input::Clock | Input::Transport(Transport::Clock))
            | ControlledViewerError::View(View::Input(ClientInput::Stopped(
                StopReason::ClockRegression,
            )))
            | ControlledViewerError::Viewport(Viewport::Input(ClientInput::Stopped(
                StopReason::ClockRegression,
            ))),
        ) => true,
        _ => false,
    }
}

fn freshness_clock_veto(error: fr_media::freshness::Error) -> bool {
    use fr_media::freshness::Error;
    matches!(
        error,
        Error::InvalidClock | Error::ClockRegression | Error::ClockOverflow
    )
}

/// Both the initial observer and the controlled viewer retain the same clock
/// exchange. Its nested failure must survive the handoff and a racing local
/// close. An exchange/correlation deadline is not a regressed or invalid clock.
fn clock_reconnect_veto(error: frd::media::clock::Error) -> bool {
    use fr_client::clock::Error as Client;
    use fr_transport::quic::Error as Transport;
    use frd::media::clock::Error as Clock;

    match error {
        Clock::Clock
        | Clock::Transport(Transport::Clock)
        | Clock::Client(
            Client::ClockRegression | Client::ClockOverflow | Client::HostClockRegression,
        ) => true,
        Clock::Client(Client::Correlation(error)) => freshness_clock_veto(error),
        _ => false,
    }
}

/// Explicit trust/permission refusal stays terminal through either named
/// dialing or a session's admission wrapper. Ordinary route and lookup failures
/// are left to the persistent window's recovery intent.
fn admission_veto(error: fr_tailnet::Error) -> bool {
    use fr_tailnet::Error as T;
    matches!(
        error,
        T::UntrustedLocalApi
            | T::LocalApiDenied
            | T::AddressMismatch
            | T::SharedPeer
            | T::IdentityMismatch
            | T::ScopeDenied
            | T::ExplicitScopeRequired
            | T::MachineNotAuthorized
            | T::CapabilityDenied
            | T::CertificateRejected
            | T::InvalidTrustStore
            | T::NativeHandshake
            | T::PeerCertificateRejected
            | T::Clock
            | T::IdentityChanged
            | T::Revoked
            | T::OutsideTailnet
    )
}

fn session_reconnect_veto(error: Error) -> bool {
    use fr_client::startup::Error as Startup;
    use fr_wire::{negotiation::Error as Protocol, refusal::Reason};

    match error {
        Error::Denied | Error::Clock | Error::ClientStartup(Startup::Clock) => true,
        Error::Admission(error) => admission_veto(error),
        Error::Transport(error) => observation_clock_veto(ObserverError::Transport(error)),
        Error::Input(error) => observation_clock_veto(ObserverError::Input(error)),
        Error::MediaTransport(error) => observation_clock_veto(ObserverError::Media(error)),
        Error::DecoderStartup(error) => observation_clock_veto(ObserverError::Decoder(error)),
        Error::ReferenceRecovery(error) => {
            streaming_clock_veto(StreamingViewerError::Replacement(error))
        }
        Error::ReceiverFeedback(error) => {
            streaming_clock_veto(StreamingViewerError::Feedback(error))
        }
        Error::PresentedState(error) => {
            streaming_clock_veto(StreamingViewerError::PresentedState(error))
        }
        // An authenticated pre-session refusal reaches the viewer through its
        // startup owner. Repeating a fresh request must not undo a user's No.
        Error::Protocol(Protocol::Refused(report))
        | Error::ClientStartup(Startup::Protocol(Protocol::Refused(report))) => {
            matches!(
                report.reason,
                Reason::PermissionDenied | Reason::LocalApprovalDenied | Reason::ControlUnavailable
            )
        }
        _ => false,
    }
}

/// The end code and detail for a finished run. A local close or stop cannot
/// erase an authenticated terminal report, including its external effects.
pub(super) fn ending(
    result: Result<(), Failure>,
    closed: bool,
    stopped: Option<LocalStop>,
    terminal: Option<ObserverError>,
) -> (u32, Option<String>) {
    let terminal = terminal.or_else(|| match result {
        Err(Failure::Observation(error))
            if terminal_report(error) && !requested_terminal(error) =>
        {
            Some(error)
        }
        _ => None,
    });
    if let Some(error) = terminal {
        let reported = Failure::Observation(error);
        // Cleanup failure remains primary, and the original owner's report
        // remains visible alongside it. Neither proves a safe replacement.
        return if let Err(failure @ (Failure::Cleanup | Failure::CleanupExpired)) = result {
            (
                classify(failure, false),
                Some(format!("{failure:?}; terminal: {reported:?}")),
            )
        } else {
            (classify(reported, false), Some(format!("{reported:?}")))
        };
    }
    match (result, stopped) {
        // A lost native surface closes the original owner, including when it
        // never held control or was still connecting. Its own cancellation is
        // not successful viewing. The authenticated reports above, connection
        // refusals and cleanup failures still outrank this local cause.
        (
            Ok(())
            | Err(
                Failure::Cancelled
                | Failure::Notification
                | Failure::Connection(frd::native_connection::Error::Cancelled)
                | Failure::Observation(_),
            ),
            Some(LocalStop::PresentationFailed),
        ) => (end::SESSION_FAILED, Some("PresentationFailed".into())),
        // The first local control stop stays visible when a later window
        // close races it. Asking to close does not undo the earlier failure.
        (Ok(()) | Err(Failure::Observation(_)), Some(reason)) => {
            (end::CONTROL_STOPPED, Some(format!("{reason:?}")))
        }
        (Ok(()), None) if closed => (end::OK, None),
        (Ok(()), None) => (end::HOST_CLOSED, None),
        (Err(failure), _) => (classify(failure, closed), Some(format!("{failure:?}"))),
    }
}

fn terminal_report(error: ObserverError) -> bool {
    matches!(
        error,
        ObserverError::Streaming(
            StreamingViewerError::Control(ControlledViewerError::LeaseRevoked(_))
                | StreamingViewerError::Session(Error::RemoteClosed(_))
        )
    )
}

/// Content-free classification for the app's message. The exact typed
/// failure stays available as `fr_session_copy_detail`.
pub(super) fn classify(failure: Failure, closed: bool) -> u32 {
    use frd::native_connection::Error as C;
    // A locally cancelled dial or reconnect can finish normally without
    // proving that a serving session closed. A failed observer is never
    // converted to success solely because the user also asked to close.
    if closed
        && (matches!(
            failure,
            Failure::Cancelled | Failure::Notification | Failure::Connection(C::Cancelled)
        ) || matches!(failure, Failure::Observation(error) if requested_terminal(error)))
    {
        return end::OK;
    }
    match failure {
        Failure::Cancelled => end::CANCELLED,
        Failure::Connection(C::Tailnet(error)) => tailnet_end(error),
        Failure::Connection(C::Session(_)) => end::HOST_REFUSED,
        Failure::Observation(_) => end::SESSION_FAILED,
        _ => end::INTERNAL,
    }
}

/// The app's end code for a failed named connection (sessions and the
/// directory fetch alike).
pub(crate) const fn tailnet_end(error: fr_tailnet::Error) -> u32 {
    use fr_tailnet::Error as T;
    match error {
        T::NameUnresolved => end::NAME_UNRESOLVED,
        T::OutsideTailnet => end::OUTSIDE_TAILNET,
        T::IdentityChanged => end::IDENTITY_CHANGED,
        T::NativeHandshake | T::PeerCertificateRejected => end::TLS_REFUSED,
        T::HandshakeTimeout | T::NativeRouteIo | T::NativeBind | T::Timeout => end::UNREACHABLE,
        T::HostBusy => end::HOST_BUSY,
        _ => end::SESSION_FAILED,
    }
}

/// An expected close the client itself asked for. A failed cleanup remains
/// adverse even when the peer names the requested reason.
pub(super) fn requested_terminal(error: ObserverError) -> bool {
    match error {
        ObserverError::Streaming(StreamingViewerError::Control(
            ControlledViewerError::LeaseRevoked(report),
        )) => {
            matches!(
                report.reason,
                fr_wire::lease_revoked::Reason::ClientRequested
                    | fr_wire::lease_revoked::Reason::SessionEnded
            ) && report.cleanup != fr_wire::lease_revoked::CleanupStage::Failed
        }
        ObserverError::Streaming(StreamingViewerError::Session(Error::RemoteClosed(report))) => {
            report.reason == fr_wire::closure::ClosedReason::ClientRequested
                && report.cleanup != fr_wire::closure::Cleanup::Incomplete
        }
        _ => false,
    }
}

// frd's mobile_completion test includes this file by #[path], which gives it
// mod.rs-style child paths; name the file so both crates load these tests.
#[cfg(test)]
#[path = "completion/tests.rs"]
mod tests;
