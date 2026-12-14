//! Native session startup on the existing authenticated Asupersync control pair.
//! Admission owns the clock. Consent and `BindingAccepted` precede exposure of
//! observation authority; startup never opens a decoder or grants input.
use crate::media::ObservationControl;
use asupersync::{
    cx::Cx,
    net::quic_native::{NativeQuicUdpConnection, StreamRole},
};
use fr_core::{
    authority::{AuthorityPolicy, SessionAuthority},
    time::HostInstant,
};
use fr_tailnet::Admission;
use fr_transport::quic::{
    self, ConnectionBinding, ControlRoutes, Disposition, Policy, QuicRecords, Route,
};
use fr_wire::{
    directory, inspection,
    negotiation::{self, ControlBinding, Message, Offer, Role, Selection},
};
use std::{
    cell::Cell,
    fmt,
    future::Future,
    sync::{
        Arc, Weak,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

mod admission_refresh;
mod approval_context;
#[cfg(all(host_stack, any(target_os = "linux", target_os = "macos")))]
mod approval_pending;
#[cfg(all(host_stack, any(target_os = "linux", target_os = "macos")))]
pub(crate) use approval_pending::PendingApproval;
mod clipboard;
pub(crate) mod closure_reporting;
mod native_control;
pub use native_control::{
    CLIPBOARD_CAPABILITIES, FILE_CAPABILITIES, host_offer, host_offer_with, host_offer_with_audio,
    host_offer_with_download, host_offer_with_duplex, host_offer_with_files, with_folder_sync,
    with_folder_sync_upload, with_line_scroll, with_quality_decisions, with_receiver_metrics,
};
mod opening;
mod running;
pub use running::controlled::files::{Cleanup as FileReceiveCleanup, Error as FileReceiveError};
pub use running::publisher::{
    Error as PublisherError, ManagedControlReport, ManagedControlService, ManagedHostControlState,
    ManagedPendingControl, NativePublisher, Policy as PublisherPolicy,
};
pub use running::{
    ControlledHost, DemotedViewing, HostSession, LocalControl as HostControlState,
    PendingControl as PendingHostControl, SharedHost, SharedStatistics, StreamingDemotion,
    StreamingHost,
};

mod viewer;
pub use crate::media::presented::AgeHistogram as PresentedAgeHistogram;
pub use fr_files::sender::{
    Error as FileSendError, Outcome as FileSendOutcome, Receipt as FileSendReceipt,
};
/// A granted controller's terminal exchange: the session outcome and any
/// lease report, kept separate.
pub use fr_transport::ControlCloseOutcome;
/// Exact terminal exchange outcome; distinct from local native cleanup.
pub use fr_transport::quic::CloseOutcome as ViewerCloseOutcome;
pub use viewer::controlled::events as viewer_events;
pub use viewer::controlled::local_cursor as viewer_local_cursor;
pub use viewer::controlled::microphone as viewer_microphone;
pub use viewer::controlled::{ControlledViewer, Error as ControlledViewerError, ViewerControl};
pub use viewer::observer::{Error as ObserverError, NativeObserver, Policy as ObserverPolicy};
pub use viewer::streaming::audio::{
    AudioEnd as ViewerAudioEnd, AudioOutput as ViewerAudioOutput,
    AudioStatistics as ViewerAudioStatistics, OutputRefused as ViewerAudioRefused,
    Unavailable as ViewerAudioUnavailable,
};
pub use viewer::streaming::{
    ControlState as ViewerControlState, Error as StreamingViewerError, InteractiveCloseOutcome,
    InteractiveState as InteractiveViewerState, NativeObservationFence,
    PendingControl as PendingViewerControl, Presentation, QualityHandle as ViewerQualityHandle,
    Statistics as ViewerStatistics, StreamingViewer, StreamingViewerControl,
    ViewingControl as ViewingViewerControl,
};
pub use viewer::{Viewer, ViewerSession};

const WAITING: u8 = 1;
const ALLOWED: u8 = 2;
const DENIED: u8 = 3;
const RETIRED: u8 = 4;
const CONSUMED: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    QualityDecision(crate::media::QualityDecisionError),
    PublicationRegistry(crate::broker::session_registry::PublicationError),
    SharedPublication(crate::media::shared_publisher::Error),
    ReferenceRecovery(crate::media_quic::replacement::Error),
    DecoderStartup(crate::media::decoder_startup::Error),
    Clipboard(crate::clipboard_quic::Error),
    Microphone(crate::microphone_quic::Error),
    InvalidConfiguration,
    ReceiverFeedback(crate::media::ReceiverFeedbackError),
    PresentedState(crate::media::PresentedStateError),
    Media(crate::media::Error),
    MediaTransport(crate::media_quic::Error),
    ClientStartup(fr_client::startup::Error),
    Input(crate::input_quic::Error),
    ControlRenewal(crate::input_quic::control::Error),
    ControlGrant(crate::input_quic::grant::Error),
    ClientRenewal(fr_client::authority::Error),
    Renewal(crate::media::renewal::Error),
    Admission(fr_tailnet::Error),
    Protocol(negotiation::Error),
    Transport(quic::Error),
    Authority,
    Order,
    Denied,
    Expired,
    Clock,
    ClockSynchronization,
    Cancelled,
    RemoteClosed(fr_wire::closure::Closed),
    /// A required capability inspection, or a tailnet directory request,
    /// ended without creating a session.
    InspectionComplete,
    /// A recognized inspection ended before its terminal exchange completed.
    /// The original peer is closed; an independent listener may accept again.
    InspectionAbandoned,
    /// A viewer asked for the tailnet directory, which this host does not
    /// serve (`frd run --directory` is off). Reported as `DirectoryDisabled`.
    DirectoryDisabled,
    /// The directory could not be read or sent now; reported as
    /// `DirectoryUnavailable`. No session or authority was created.
    DirectoryUnavailable,
    Closed,
}
impl Error {
    /// The viewer closed its own session (its close request, or the end of its
    /// control stream): a departure, not a failure of either side. Host
    /// counters report it as finished, not failed.
    #[must_use]
    pub const fn is_peer_departure(&self) -> bool {
        matches!(
            self,
            Self::Renewal(crate::media::renewal::Error::PeerClosed) | Self::InspectionComplete
        )
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}
impl From<quic::Error> for Error {
    fn from(e: quic::Error) -> Self {
        Self::Transport(e)
    }
}
impl From<negotiation::Error> for Error {
    fn from(e: negotiation::Error) -> Self {
        Self::Protocol(e)
    }
}
fn now(cx: &Cx) -> Result<u64, Error> {
    cx.checkpoint().map_err(|_| Error::Cancelled)?;
    Ok(cx.timer_driver().ok_or(Error::Clock)?.now().as_nanos() / 1000)
}

/// Locally configured values, never peer-provided authority. Boot/OS/session IDs
/// must be freshly allocated by the qualified host owner, not a wire request.
#[derive(Debug, Clone)]
pub struct Configuration {
    pub offer: Offer,
    pub binding: ControlBinding,
    pub require_approval: bool,
    pub startup_timeout: Duration,
    pub authority: AuthorityPolicy,
    pub transport: Policy,
}
impl Configuration {
    fn validate(&self) -> Result<u64, Error> {
        self.offer.validate()?;
        let timeout = u64::try_from(self.startup_timeout.as_micros())
            .map_err(|_| Error::InvalidConfiguration)?;
        let life = self.authority.authorization_lifetime.as_micros();
        let ticket = self.authority.ticket_lifetime.as_micros();
        if timeout == 0
            || timeout > 60_000_000
            || self.binding.id == 0
            || self.binding.host_boot.as_raw() == 0
            || self.binding.os_session.as_raw() == 0
            || self.binding.remote_session.as_raw() == 0
            || life == 0
            || life > 3_000_000
            || ticket == 0
            || ticket > life
        {
            return Err(Error::InvalidConfiguration);
        }
        Ok(timeout)
    }
}

/// One local consent capability. It neither keeps the session alive nor applies
/// to another owner with equal numeric IDs. There is no network approval RPC.
#[derive(Clone)]
pub struct Approval {
    binding: ControlBinding,
    role: Role,
    state: Weak<AtomicU8>,
    cx: Cx,
    deadline: u64,
    attribution: Option<Arc<approval_context::Attribution>>,
}
impl fmt::Debug for Approval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Approval([local one-use decision])")
    }
}
impl Approval {
    /// Locally allocated original destination; inspecting it is not authority.
    pub const fn binding(&self) -> ControlBinding {
        self.binding
    }
    /// The original negotiated intent, not a UI-supplied label. Neither role
    /// inspection nor pending-state inspection grants observation or control.
    pub const fn role(&self) -> Role {
        self.role
    }
    /// Display-only immutable attribution from this original admitted peer.
    /// A copied context cannot decide, renew, or retarget this capability.
    pub fn context(&self) -> Result<fr_core::indicator_process::approval::Context, Error> {
        self.check_pending()?;
        self.attribution.as_ref().ok_or(Error::Order)?.context()
    }
    /// Check the original one-use capability without making a decision or
    /// extending its budget. Native consent UIs use this while no packets arrive.
    /// A successful check is not a reservation; `decide` rechecks atomically.
    pub fn check_pending(&self) -> Result<(), Error> {
        self.pending_state().map(|_| ())
    }
    fn pending_state(&self) -> Result<Arc<AtomicU8>, Error> {
        let state = self.state.upgrade().ok_or(Error::Closed)?;
        if now(&self.cx)? >= self.deadline {
            return Err(Error::Expired);
        }
        if state.load(Ordering::Acquire) != WAITING {
            return Err(Error::Order);
        }
        Ok(state)
    }
    pub fn decide(&self, allow: bool) -> Result<(), Error> {
        let state = self.pending_state()?;
        let decision = if allow { ALLOWED } else { DENIED };
        state
            .compare_exchange(WAITING, decision, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::Order)?;
        Ok(())
    }
}

enum Peer {
    Tailnet(Admission),
    #[cfg(test)]
    Fixture {
        alive: Arc<std::sync::atomic::AtomicBool>,
        until: u64,
        control: bool,
    },
}
impl Peer {
    fn check(&self, cx: &Cx, role: Role) -> Result<u64, Error> {
        let current = now(cx)?;
        match self {
            Self::Tailnet(owner) => {
                let lease = owner.lease();
                let deadline = if role == Role::RequestControl {
                    lease.control()
                } else {
                    lease.observe()
                }
                .map_err(Error::Admission)?;
                if current >= deadline {
                    return Err(Error::Expired);
                }
                Ok(deadline)
            }
            #[cfg(test)]
            Self::Fixture {
                alive,
                until,
                control,
            } => {
                if !alive.load(Ordering::Acquire) {
                    return Err(Error::Denied);
                }
                if role == Role::RequestControl && !control {
                    return Err(Error::Denied);
                }
                if current >= *until {
                    return Err(Error::Expired);
                }
                Ok(*until)
            }
        }
    }
    fn check_addresses(&self, transport: &QuicRecords) -> Result<(), Error> {
        if transport.role()? != StreamRole::Server {
            return Err(Error::Order);
        }
        match self {
            Self::Tailnet(owner) => {
                let a = owner.lease().addresses();
                if transport.addresses()? != (a.local, a.peer) {
                    return Err(Error::Order);
                }
            }
            #[cfg(test)]
            Self::Fixture { .. } => {}
        }
        Ok(())
    }
    fn observation(
        &self,
        cx: Cx,
        authority: SessionAuthority,
    ) -> Result<ObservationControl, Error> {
        match self {
            Self::Tailnet(owner) => ObservationControl::new_admitted(cx, authority, owner.lease()),
            #[cfg(test)]
            Self::Fixture { .. } => ObservationControl::new(cx, authority),
        }
        .map_err(|_| Error::Authority)
    }
    fn revoke(&self) {
        match self {
            Self::Tailnet(owner) => owner.revoke(),
            #[cfg(test)]
            Self::Fixture { alive, .. } => {
                alive.store(false, Ordering::Release);
            }
        }
    }
    async fn refresh(&mut self) -> Result<(), Error> {
        match self {
            Self::Tailnet(owner) => owner.refresh().await.map_err(Error::Admission),
            #[cfg(test)]
            Self::Fixture { .. } => Ok(()),
        }
    }
}
struct Permit<'a> {
    peer: &'a Peer,
    cx: &'a Cx,
    role: Role,
    until: u64,
    decision: &'a AtomicU8,
    shared_source: Option<&'a crate::media::shared_publisher::JoinQueue>,
}
impl Permit<'_> {
    /// The I/O gate of an opening connection. A local DENIAL is not refused
    /// here: it arrives asynchronously from the consent UI, usually while a turn
    /// is driving, and refusing then closed the connection before the turn's own
    /// `check` could turn it into `Error::Denied` and report
    /// `Refused(LocalApprovalDenied)`; the viewer saw a bare failure instead.
    /// A denial only ever replaces WAITING, so until that next check this
    /// connection carries nothing but negotiation records: no observation opens
    /// without ALLOWED. The host's fence (RETIRED) still refuses at once.
    fn check(&self) -> bool {
        self.decision.load(Ordering::Acquire) != RETIRED
            && now(self.cx).is_ok_and(|n| n < self.until)
            && self.peer.check(self.cx, self.role).is_ok()
            && self
                .shared_source
                .is_none_or(|source| source.check_source().is_ok())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Hello,
    Selection,
    Approval,
    Bind,
    Ack,
    Complete,
    Closed,
    Detached,
}

/// The tailnet directory on one connection (`frd run --directory`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectoryUse {
    /// Not served here: a request is refused `DirectoryDisabled`.
    Off,
    /// Served if this viewer asks (local opt-in, before `ClientHello`).
    Served,
    /// This viewer asked: the connection is a terminal directory probe.
    Requested,
}

/// One startup, one connection, one admission refresh owner, one pending record.
/// Its caller must continue `drive` while waiting for consent or network traffic.
/// No detached tasks are spawned. Dropping an active drive is terminal.
pub struct Host {
    cx: Cx,
    peer: Option<Peer>,
    transport: Option<QuicRecords>,
    routes: ControlRoutes,
    config: Configuration,
    intersection: Option<Offer>,
    /// A terminal probe: capability inspection or the tailnet directory.
    inspection: bool,
    directory: DirectoryUse,
    #[cfg(test)]
    directory_fixture: Option<Result<fr_tailnet::Directory, fr_tailnet::Error>>,
    created: u64,
    selected: Option<Selection>,
    authority: Option<SessionAuthority>,
    phase: Phase,
    role: Role,
    approval: Arc<AtomicU8>,
    attribution: Option<Arc<approval_context::Attribution>>,
    bytes: [u8; negotiation::MAX_RECORD],
    len: usize,
    maximum: usize,
    last: u64,
    until: u64,
    send_by: u64,
    observation_until: Option<u64>,
    // Restrict first-source negotiation before any native source exists.
    observation_only: bool,
    // Set only by the bounded shared-viewer ingress before ClientHello.
    shared_source: Option<crate::media::shared_publisher::JoinQueue>,
    observation_reporting: Option<closure_reporting::Configuration>,
}
impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostStartup")
            .field("phase", &self.phase)
            .field("pending_bytes", &self.len)
            .finish_non_exhaustive()
    }
}
impl Host {
    /// The listener has established TLS/ALPN on a protected tailnet endpoint and
    /// obtained admission for those ACTUAL endpoints. This constructor verifies
    /// their equality; neither supplied addresses nor bootstrap bytes admit peers.
    pub fn from_admitted(
        native: NativeQuicUdpConnection,
        admission: Admission,
        config: Configuration,
    ) -> Result<Self, Error> {
        let cx = admission.context();
        Self::start(cx, native, Peer::Tailnet(admission), config)
    }
    fn start(
        cx: Cx,
        native: NativeQuicUdpConnection,
        peer: Peer,
        config: Configuration,
    ) -> Result<Self, Error> {
        let timeout = config.validate()?;
        let current = now(&cx)?;
        peer.check(&cx, Role::Observe)?;
        let until = current.checked_add(timeout).ok_or(Error::Clock)?;
        let (transport, routes) = QuicRecords::bootstrap(native, &cx, config.transport)?;
        peer.check_addresses(&transport)?;
        let authority = SessionAuthority::new(config.binding.remote_session, config.authority);
        let maximum =
            (config.offer.limits.max_control_message_bytes() as usize).min(negotiation::MAX_RECORD);
        Ok(Self {
            cx,
            peer: Some(peer),
            transport: Some(transport),
            routes,
            config,
            intersection: None,
            inspection: false,
            directory: DirectoryUse::Off,
            #[cfg(test)]
            directory_fixture: None,
            created: current,
            selected: None,
            authority: Some(authority),
            phase: Phase::Hello,
            role: Role::Observe,
            approval: Arc::new(AtomicU8::new(0)),
            attribution: None,
            bytes: [0; negotiation::MAX_RECORD],
            len: 0,
            maximum,
            last: current,
            until,
            send_by: until,
            observation_until: None,
            shared_source: None,
            observation_reporting: None,
            observation_only: false,
        })
    }
    pub fn approval(&self) -> Option<Approval> {
        (self.phase == Phase::Approval && self.approval.load(Ordering::Acquire) == WAITING).then(
            || Approval {
                binding: self.config.binding,
                role: self.role,
                state: Arc::downgrade(&self.approval),
                cx: self.cx.clone(),
                deadline: self.until,
                attribution: self.attribution.clone(),
            },
        )
    }
    pub const fn deadline_us(&self) -> u64 {
        self.until
    }
    pub fn is_complete(&self) -> bool {
        self.phase == Phase::Complete
    }
    /// Serve this connection's tailnet directory if its viewer asks (local
    /// opt-in, `frd run --directory`). Only before `ClientHello`; it grants
    /// nothing and changes no other negotiation.
    pub fn serve_directory(&mut self) -> Result<(), Error> {
        if self.phase != Phase::Hello || self.len != 0 || self.intersection.is_some() {
            return Err(Error::Order);
        }
        self.directory = DirectoryUse::Served;
        Ok(())
    }
    fn check(&mut self) -> Result<u64, Error> {
        if matches!(self.phase, Phase::Closed | Phase::Detached) {
            return Err(Error::Closed);
        }
        let current = now(&self.cx)?;
        if current < self.last {
            return Err(Error::Clock);
        }
        if current >= self.until || self.observation_until.is_some_and(|d| current >= d) {
            return Err(Error::Expired);
        }
        self.last = current;
        if let Some(source) = &self.shared_source {
            source.check_source().map_err(Error::SharedPublication)?;
        }
        if matches!(self.approval.load(Ordering::Acquire), DENIED | RETIRED) {
            return Err(Error::Denied);
        }
        let peer = self.peer.as_ref().ok_or(Error::Closed)?;
        peer.check(&self.cx, self.role)?;
        let transport = self.transport.as_ref().ok_or(Error::Closed)?;
        peer.check_addresses(transport)?;
        if transport.receive_ended(self.routes.inbound)? {
            return Err(Error::Closed);
        }
        Ok(current)
    }
    fn permit(&self) -> Result<Permit<'_>, Error> {
        Ok(Permit {
            peer: self.peer.as_ref().ok_or(Error::Closed)?,
            cx: &self.cx,
            role: self.role,
            until: self
                .observation_until
                .map_or(self.until, |d| d.min(self.until)),
            decision: &self.approval,
            shared_source: self.shared_source.as_ref(),
        })
    }
    fn stage(&mut self, message: &Message) -> Result<(), Error> {
        if self.len != 0 {
            return Err(Error::Order);
        }
        let current = self.check()?;
        self.send_by = self
            .until
            .min(
                self.peer
                    .as_ref()
                    .ok_or(Error::Closed)?
                    .check(&self.cx, self.role)?,
            )
            .min(
                current
                    .checked_add(self.config.transport.record_lifetime_micros)
                    .ok_or(Error::Clock)?,
            );
        if let Some(until) = self.observation_until {
            self.send_by = self.send_by.min(until);
        }
        self.len = negotiation::encode(message, self.maximum, &mut self.bytes)?;
        Ok(())
    }
    fn open_observation(&mut self) -> Result<(), Error> {
        let current = self.check()?;
        if self.config.require_approval {
            self.approval
                .compare_exchange(ALLOWED, CONSUMED, Ordering::AcqRel, Ordering::Acquire)
                .map_err(|_| Error::Denied)?;
        }
        let authority = self.authority.as_mut().ok_or(Error::Closed)?;
        authority
            .authorize_observation(HostInstant::from_micros(current))
            .map_err(|_| Error::Authority)?;
        let until = authority
            .observation_deadline(HostInstant::from_micros(current))
            .map_err(|_| Error::Authority)?
            .as_micros();
        self.observation_until = Some(until);
        self.stage(&Message::SessionOpened {
            binding: self.config.binding,
            selection: self.selected.clone().ok_or(Error::Order)?,
            observation_until_us: until,
        })?;
        self.phase = Phase::Bind;
        Ok(())
    }
    /// A directory probe's one request; the listing is sent by the terminal
    /// opening path (`opening::directory`), never as a session.
    fn consume_directory_request(&self, bytes: &[u8]) -> Result<(), Error> {
        if !self.intersection.as_ref().is_some_and(directory::requested) {
            return Err(Error::Order);
        }
        directory::decode_request(bytes, self.maximum).map_err(negotiation::Error::from)?;
        Err(Error::InspectionComplete)
    }
    /// Preserve the original admitted identity, negotiated scope and startup
    /// deadline before publishing this one local decision opportunity.
    fn begin_approval(&mut self) -> Result<(), Error> {
        self.attribution = Some(Arc::new(approval_context::Attribution::new(
            self.peer.as_ref().ok_or(Error::Closed)?,
            self.selected.as_ref().ok_or(Error::Order)?,
        )?));
        self.authority
            .as_mut()
            .ok_or(Error::Closed)?
            .require_approval()
            .map_err(|_| Error::Authority)?;
        self.stage(&Message::ApprovalRequired {
            request: self.config.binding.remote_session,
            deadline_us: self.until,
            role: self.role,
        })?;
        self.approval.store(WAITING, Ordering::Release);
        self.phase = Phase::Approval;
        Ok(())
    }
    fn consume(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.check()?;
        if self.phase == Phase::Selection && self.directory == DirectoryUse::Requested {
            return self.consume_directory_request(bytes);
        }
        if self.phase == Phase::Selection && self.inspection {
            if !self
                .intersection
                .as_ref()
                .is_some_and(inspection::requested)
            {
                return Err(Error::Order);
            }
            // This extension cannot select a session, request approval, or
            // reach observation authority even if the peer sends Selection.
            inspection::decode_request(bytes, self.maximum).map_err(negotiation::Error::from)?;
            return Err(Error::InspectionComplete);
        }
        match (
            self.phase,
            negotiation::decode(bytes, self.maximum, self.routes.inbound.binding)?,
        ) {
            (Phase::Hello, Message::ClientHello(offer)) => {
                let listing = directory::requested(&offer);
                self.inspection = listing || inspection::requested(&offer);
                if self.inspection {
                    let budget = if listing {
                        directory::MAX_DURATION_US
                    } else {
                        inspection::MAX_DURATION_US
                    };
                    self.until = self.until.min(self.created.saturating_add(budget));
                    self.check()?;
                }
                if listing {
                    if self.directory != DirectoryUse::Served {
                        return Err(Error::DirectoryDisabled);
                    }
                    self.directory = DirectoryUse::Requested;
                }
                // Observation-only shared service never silently downgrades a
                // controller or exposes approval/capabilities for that intent.
                if self.observation_only && offer.role != Role::Observe {
                    return Err(Error::Denied);
                }
                self.peer
                    .as_ref()
                    .ok_or(Error::Closed)?
                    .check(&self.cx, offer.role)?;
                let intersection = if listing {
                    directory::intersect(&self.config.offer, &offer)?
                } else if self.inspection {
                    inspection::intersect(&self.config.offer, &offer)?
                } else {
                    self.config.offer.intersect(&offer)?
                };
                self.maximum = (intersection.limits.max_control_message_bytes() as usize)
                    .min(negotiation::MAX_RECORD);
                self.role = offer.role;
                self.stage(&Message::HostCapabilities(intersection.clone()))?;
                self.intersection = Some(intersection);
                self.phase = Phase::Selection;
            }
            (Phase::Selection, Message::SelectedConfiguration(selection)) => {
                selection.check_against(self.intersection.as_ref().ok_or(Error::Order)?)?;
                self.maximum = (selection.limits.max_control_message_bytes() as usize)
                    .min(negotiation::MAX_RECORD);
                self.selected = Some(selection);
                self.authority
                    .as_mut()
                    .ok_or(Error::Closed)?
                    .mark_capabilities_checked()
                    .map_err(|_| Error::Authority)?;
                if self.config.require_approval {
                    self.begin_approval()?;
                } else {
                    self.open_observation()?;
                }
            }
            (Phase::Ack, Message::BindingAccepted { binding })
                if binding == self.config.binding.id =>
            {
                self.authority
                    .as_mut()
                    .ok_or(Error::Closed)?
                    .authorize_observation_delivery(HostInstant::from_micros(now(&self.cx)?))
                    .map_err(|_| Error::Authority)?;
                self.phase = Phase::Complete;
            }
            _ => return Err(Error::Order),
        }
        Ok(())
    }
    fn step(&mut self) -> Result<(), Error> {
        self.check()?;
        if self.phase == Phase::Complete {
            return Ok(());
        }
        if self.phase == Phase::Approval
            && self.len == 0
            && self.approval.load(Ordering::Acquire) == ALLOWED
        {
            self.open_observation()?;
        }
        // Take only for this synchronous call, never across an await.
        let mut transport = self.transport.take().ok_or(Error::Closed)?;
        let result: Result<Option<([u8; negotiation::MAX_RECORD], usize)>, Error> = (|| {
            let permit = self.permit()?;
            if self.len != 0 {
                match transport.send(
                    &self.cx,
                    Route::Stream(self.routes.outbound),
                    &self.bytes[..self.len],
                    self.send_by,
                    || permit.check(),
                ) {
                    Ok(()) => self.len = 0,
                    Err(quic::Error::Backpressure) => return Ok(None),
                    Err(e) => return Err(e.into()),
                }
            }
            if self.phase == Phase::Bind {
                let permit = self.permit()?;
                match transport.bind_control(
                    &self.cx,
                    self.routes,
                    self.config.binding.id,
                    self.maximum,
                    || permit.check(),
                ) {
                    Ok(routes) => {
                        self.routes = routes;
                        self.phase = Phase::Ack;
                    }
                    Err(quic::Error::Backpressure) => return Ok(None),
                    Err(e) => return Err(e.into()),
                }
            }
            let mut bytes = [0; negotiation::MAX_RECORD];
            let consumed = Cell::new(false);
            let mut len = 0;
            let permit = self.permit()?;
            transport.receive_ready(
                &self.cx,
                || permit.check(),
                |_| !consumed.get(),
                |route, record| {
                    if route != Route::Stream(self.routes.inbound) || record.len() > self.maximum {
                        return Err(());
                    }
                    bytes[..record.len()].copy_from_slice(record);
                    len = record.len();
                    consumed.set(true);
                    Ok(Disposition::Consumed)
                },
            )?;
            Ok(consumed.get().then_some((bytes, len)))
        })();
        self.transport = Some(transport);
        if let Some((bytes, len)) = result? {
            self.consume(&bytes[..len])?;
        }
        self.check()?;
        Ok(())
    }
    pub fn tick(&mut self) -> Result<(), Error> {
        let result = self.step();
        if result.is_err() {
            self.close();
        }
        result
    }
    /// Run one bounded reactor turn. Peer revalidation never refreshes the
    /// startup deadline, pending record deadline, or provisional observation.
    pub fn drive(&mut self, wait: Duration) -> impl Future<Output = Result<(), Error>> + '_ {
        let guard = Drive {
            host: self,
            completed: false,
        };
        async move {
            let mut guard = guard;
            let result = guard.host.drive_inner(wait).await;
            guard.completed = result.is_ok();
            result
        }
    }
    async fn drive_inner(&mut self, wait: Duration) -> Result<(), Error> {
        if wait > Duration::from_millis(100) {
            return Err(Error::InvalidConfiguration);
        }
        self.step()?;
        if self.is_complete() {
            return Ok(());
        }
        let current = self.check()?;
        let peer_until = self
            .peer
            .as_ref()
            .ok_or(Error::Closed)?
            .check(&self.cx, self.role)?;
        if peer_until.saturating_sub(current) < 250_000 {
            let bound = admission_refresh::Bound::new(self, peer_until)?;
            bound
                .run(
                    self.transport.as_mut().ok_or(Error::Closed)?,
                    self.peer.as_mut().ok_or(Error::Closed)?.refresh(),
                    wait,
                )
                .await?;
            self.step()?;
            return Ok(());
        }
        let peer = self.peer.as_ref().ok_or(Error::Closed)?;
        let until = self
            .observation_until
            .map_or(self.until, |d| d.min(self.until));
        let permit = Permit {
            peer,
            cx: &self.cx,
            role: self.role,
            until,
            decision: &self.approval,
            shared_source: self.shared_source.as_ref(),
        };
        let wait = wait
            .min(Duration::from_micros(until.saturating_sub(now(&self.cx)?)))
            .min(Duration::from_micros(
                peer.check(&self.cx, self.role)?
                    .saturating_sub(now(&self.cx)?),
            ));
        self.transport
            .as_mut()
            .ok_or(Error::Closed)?
            .drive(&self.cx, wait, || permit.check())
            .await?;
        self.step()
    }
    /// Transfer only after receiving `BindingAccepted` on the bound stream. No
    /// input lease, decoder acknowledgement, or usable-view evidence is created.
    pub fn finish(mut self) -> Result<OpenedSession, Error> {
        self.check()?;
        if !self.is_complete() {
            return Err(Error::Order);
        }
        let authority = self.authority.take().ok_or(Error::Closed)?;
        let peer = self.peer.as_ref().ok_or(Error::Closed)?;
        let control = peer.observation(self.cx.clone(), authority)?;
        let transport = self.transport.take().ok_or(Error::Closed)?;
        let connection = transport.binding();
        let mut result = OpenedSession {
            cx: self.cx.clone(),
            peer: self.peer.take().ok_or(Error::Closed)?,
            transport,
            connection,
            routes: self.routes,
            control,
            binding: self.config.binding,
            selected: self.selected.take().ok_or(Error::Order)?,
            closed: false,
            closure_reason: None,
            pregrant_reporting: None,
        };
        if let Some(reporting) = self.observation_reporting.take() {
            reporting.arm(&mut result)?;
        }
        self.phase = Phase::Detached;
        self.approval.store(RETIRED, Ordering::Release);
        Ok(result)
    }
    pub fn close(&mut self) {
        if self.phase == Phase::Detached {
            return;
        }
        self.phase = Phase::Closed;
        self.approval.store(RETIRED, Ordering::Release);
        if let Some(authority) = &mut self.authority {
            authority.close();
        }
        if let Some(peer) = &self.peer {
            peer.revoke();
        }
        if let Some(transport) = &mut self.transport {
            transport.close();
        }
        self.bytes.fill(0);
        self.len = 0;
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.close();
    }
}
struct Drive<'a> {
    host: &'a mut Host,
    completed: bool,
}
impl Drop for Drive<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.host.close();
        }
    }
}

/// Owns the negotiated connection and the actual observation lifetime together.
/// The enclosing broker still drives renewal, decoder startup, OS lifecycle and
/// (only after a usable view) input acquisition. Dropping this owner revokes its
/// shared observation before closing transport, even if a clone escaped.
pub struct OpenedSession {
    cx: Cx,
    peer: Peer,
    transport: QuicRecords,
    connection: ConnectionBinding,
    routes: ControlRoutes,
    control: ObservationControl,
    binding: ControlBinding,
    selected: Selection,
    closed: bool,
    closure_reason: Option<Arc<AtomicU8>>,
    pregrant_reporting: Option<quic::ClosedRegistration>,
}
impl OpenedSession {
    pub fn check(&mut self) -> Result<(), Error> {
        let result = (|| {
            if self.closed || !self.transport.is_bound_to(&self.connection) {
                return Err(Error::Closed);
            }
            self.peer.check(&self.cx, self.selected.role)?;
            self.peer.check_addresses(&self.transport)?;
            if self.transport.receive_ended(self.routes.inbound)? {
                return Err(Error::Closed);
            }
            self.control.check().map_err(|_| Error::Authority)?;
            Ok(())
        })();
        if result.is_err() {
            self.close();
        }
        result
    }
    pub const fn binding(&self) -> ControlBinding {
        self.binding
    }
    pub fn selection(&self) -> &Selection {
        &self.selected
    }
    pub fn observation(&mut self) -> Result<ObservationControl, Error> {
        self.check()?;
        Ok(self.control.clone())
    }
    /// Borrow the same connection for the session's existing control/media/input
    /// dispatchers. Never replace it; the next check rejects a changed owner.
    pub fn io(&mut self) -> Result<(&mut QuicRecords, ControlRoutes), Error> {
        self.check()?;
        Ok((&mut self.transport, self.routes))
    }
    pub async fn refresh_admission(&mut self) -> Result<(), Error> {
        self.check()?;
        let mut guard = SessionRefresh {
            session: self,
            completed: false,
        };
        guard.session.peer.refresh().await?;
        guard.session.check()?;
        guard.completed = true;
        Ok(())
    }
    pub fn close(&mut self) {
        self.closed = true;
        self.control.revoke();
        self.peer.revoke();
        self.transport.close();
    }
}
impl Drop for OpenedSession {
    fn drop(&mut self) {
        self.close();
    }
}
struct SessionRefresh<'a> {
    session: &'a mut OpenedSession,
    completed: bool,
}
impl Drop for SessionRefresh<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.session.close();
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) fn connection_test_host(
    cx: Cx,
    native: NativeQuicUdpConnection,
    offer: Offer,
    policy: Policy,
) -> Host {
    let until = now(&cx).unwrap() + 30_000_000;
    Host::start(
        cx,
        native,
        Peer::Fixture {
            alive: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            until,
            control: true,
        },
        Configuration {
            offer,
            binding: ControlBinding {
                id: 7,
                host_boot: fr_core::ids::HostBootId::from_raw(11),
                os_session: fr_core::ids::OsSessionId::from_raw(12),
                remote_session: fr_core::ids::RemoteSessionId::from_raw(13),
            },
            require_approval: true,
            startup_timeout: Duration::from_secs(2),
            authority: AuthorityPolicy::plan_defaults(),
            transport: policy,
        },
    )
    .unwrap()
}

#[cfg(test)]
pub(crate) use tests::support as test_network;

/// Test drivers confirm each submitted frame as `fr` does: a picture that is not
/// fresh evidence on a loaded machine - confirmed after its display budget
/// (`QueueExpired`) or already older than the source-age limit (`SourceStale`) -
/// counts for nothing and the next frame is confirmed instead. Any other refusal
/// (bindings, clock, protocol) still fails the test.
#[cfg(test)]
pub(crate) fn confirm_visible<T, E: std::fmt::Debug>(result: Result<T, E>) {
    if let Err(error) = result {
        let described = format!("{error:?}");
        assert!(
            ["QueueExpired", "SourceStale"]
                .iter()
                .any(|freshness| described.contains(freshness)),
            "visibility refused: {described}"
        );
    }
}

/// Service multiple original shared-viewer connections without per-viewer capture.
pub use running::hub as shared_viewers;

/// Device-attributed desktop decisions for one original startup capability.
pub mod desktop_approval;
