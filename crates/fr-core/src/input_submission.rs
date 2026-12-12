//! Serialized final input boundary. No OS call is authorized by parsing alone.
//! The caller supplies an already granted session and a qualified synchronous
//! sink. A watchdog must service `maintain` while idle and use the independent
//! revoke handle when OS work stalls. An OS call already entered is irreversible.
use crate::{
    authority::{AuthorityError, ControlStatus, SessionAuthority},
    ids::{InputLeaseId, InputTicketId, RemoteSessionId},
    input::{
        DesktopPoint, InputBounds, InputCredentials, InputEvent, InputRequest, InputView,
        KeyTransition, PhysicalKey, PointerButton, PointerMode, ScrollUnit,
    },
    input_sequence::{
        InputAdmission, InputOutcome, InputSequenceError, InputSequenceLedger,
        MAX_RETAINED_INPUT_RECEIPTS,
    },
    time::HostInstant,
};
mod control;
mod held;
pub mod process;
pub mod scroll;
pub use control::ControlLease;
use core::{fmt, num::NonZeroU64};
pub use held::{Reconciliation, ReconciliationOutcome};
use scroll::{LineScroll, WheelDirection};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

/// Exact issuance metadata from one serialized transition of the original
/// native owner. No new authority or presentation is inferred from this value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IssuedTicketProof {
    pub issued_at: HostInstant,
    pub expires_at: HostInstant,
    pub authority_until: HostInstant,
    pub presented_sequence: Option<NonZeroU64>,
}

/// Explicitly qualified backend operations; absence is a refusal, not fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Capability {
    Keys,
    Repeat,
    Absolute,
    Buttons,
    Relative,
    PixelScroll,
    LineScroll,
    Text,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities(u16);
impl Capabilities {
    #[must_use]
    pub const fn with(self, capability: Capability) -> Self {
        Self(self.0 | (1 << capability as u8))
    }
    pub const fn contains(self, capability: Capability) -> bool {
        self.0 & (1 << capability as u8) != 0
    }
    pub const fn contains_all(self, required: Self) -> bool {
        self.0 & required.0 == required.0
    }
    /// What both sets permit: a host's policy and its probed executor, or a
    /// controller's wanted operations and what negotiation allows it to ask.
    #[must_use]
    pub const fn meet(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

/// One bounded native API operation. Text is one Unicode scalar, never half of
/// a surrogate pair. A button/scroll action first positions, then acts; each
/// operation has its own final clock check. Debug hides all input payloads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Key {
        key: PhysicalKey,
        transition: KeyTransition,
    },
    Absolute(DesktopPoint),
    Button {
        button: PointerButton,
        pressed: bool,
    },
    Relative {
        x: i32,
        y: i32,
    },
    Scroll {
        x: i32,
        y: i32,
        unit: ScrollUnit,
    },
    /// One native wheel-button transition. Only discrete backends request this
    /// expansion; each press AND release gets its own final authority check.
    Wheel {
        direction: WheelDirection,
        pressed: bool,
    },
    Text(char),
}
impl Operation {
    /// Release-only transitions: the only operations local cleanup may submit
    /// after revocation. Positioning, presses, scrolls and text never qualify.
    pub const fn is_release(self) -> bool {
        matches!(
            self,
            Self::Key {
                transition: KeyTransition::Release,
                ..
            } | Self::Button { pressed: false, .. }
                | Self::Wheel { pressed: false, .. }
        )
    }
}
impl fmt::Debug for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Key { .. } => "Key",
            Self::Absolute(_) => "Absolute",
            Self::Button { .. } => "Button",
            Self::Relative { .. } => "Relative",
            Self::Scroll { .. } => "Scroll",
            Self::Text(_) => "Text",
            Self::Wheel { .. } => "Wheel",
        })
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformError {
    Unsupported,
    Permission,
    GeometryChanged,
    Unavailable,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Submission {
    Submitted,
    NotSubmitted(PlatformError),
    Unknown,
    /// A separate executor sampled its own clock at or after the deadline passed
    /// to `submit_until` and made NO native call. Never retried.
    Expired,
    /// A separate executor was fenced (revoked) before its native call and made
    /// NO native call. Only release-only cleanup remains possible there.
    Fenced,
}

/// Implementations must not defer submission to another queue or perform
/// hidden retries. Potentially blocking preflight happens in `prepare`, or in
/// `submit_authorized` BEFORE invoking its final authorization callback. `submit`
/// performs one native operation; its result names OS API submission, never
/// application processing.
pub trait InputSink {
    fn prepare(&mut self, operation: Operation) -> Result<(), PlatformError>;
    fn submit(&mut self, operation: Operation) -> Submission;
    /// Submit with the exclusive authority deadline sampled by the owner's final
    /// check. An executor that runs apart from that check (another process)
    /// MUST re-check its own monotonic clock immediately before the native call
    /// and return `Expired` without calling it once `until` has passed. The
    /// default is for in-thread sinks called directly after the final check.
    fn submit_until(&mut self, operation: Operation, until: HostInstant) -> Submission {
        let _ = until;
        self.submit(operation)
    }
    /// Revalidate any prepared native target, then invoke `authorize` exactly
    /// once immediately before submission. The callback samples the original
    /// authority/clock and returns its exclusive deadline. No blocking preflight
    /// or retry may follow a successful callback. An error confirms that no
    /// native operation was submitted; preparation is cancelled by the owner.
    ///
    /// Sinks needing no final native revalidation retain the existing path.
    /// Wrappers must forward this callback to an inner sink that revalidates.
    fn submit_authorized(
        &mut self,
        operation: Operation,
        authorize: &mut dyn FnMut() -> Result<HostInstant, Refusal>,
    ) -> Result<Submission, Refusal> {
        let until = authorize()?;
        Ok(self.submit_until(operation, until))
    }
    /// A local owner outside the network path (for example a sharing indicator
    /// shown by an out-of-process executor) revoked input. Polled between
    /// operations by the native owner; true is terminal. Never grants anything.
    fn locally_revoked(&mut self) -> bool {
        false
    }
    /// The backend's own native executor was lost (for example an injector
    /// process exited or broke its private protocol). Polled like
    /// `locally_revoked`; true is terminal and never proves release.
    fn native_failed(&mut self) -> bool {
        false
    }
    /// Undo reversible preparation when final authorization fails, on unwind,
    /// or after submission. Idempotent, release-only and never a new input event.
    /// Backends must retain uncertain restoration state for local cleanup.
    fn cancel_prepared(&mut self) {}
    /// X11 has no standalone repeat event. Request two separately authorized
    /// operations instead of hiding release/press inside one native submission.
    fn repeat_requires_pair(&self) -> bool {
        false
    }
    /// Discrete wheel backends need separately authorized press/release calls.
    /// The default retains one atomic Scroll API call for other platforms.
    fn line_scroll_requires_pairs(&self) -> bool {
        false
    }
}

struct PreparedSink<'a, S: InputSink>(&'a mut S);
impl<S: InputSink> Drop for PreparedSink<'_, S> {
    fn drop(&mut self) {
        self.0.cancel_prepared();
    }
}

/// Local-only one-way cancellation. This never grants or renews a lease and
/// needs no authority/codec mutex. It cannot undo a native call already entered.
#[derive(Clone)]
pub struct RevokeHandle(Arc<AtomicBool>);
impl RevokeHandle {
    pub fn revoke(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_revoked(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}
/// Read/revoke-only access to the SAME authority used at native submission.
/// The monitor cannot grant control, create tickets, or renew a lease. Its
/// mutex protects only pure policy operations, never platform preparation,
/// submission, cleanup, or a caller-supplied clock callback.
#[derive(Clone)]
pub struct InputMonitor {
    authority: Arc<Mutex<SessionAuthority>>,
    revoke: RevokeHandle,
    lease: InputLeaseId,
    native_owner: Arc<()>,
}
impl InputMonitor {
    pub fn revoke(&self) {
        self.revoke.revoke();
    }
    pub fn is_revoked(&self) -> bool {
        self.revoke.is_revoked()
    }
    /// Check a freshly sampled clock, returning the actual authority deadline.
    /// Ticket expiry is intentionally independent: it refuses new actions but
    /// does not release a key that is still held under a live control lease.
    /// A stale view that suspends the lease refuses with `ViewUnready` WITHOUT
    /// revoking it (plan 11.3); lease, observation or suspension-limit expiry
    /// revokes terminally.
    pub fn deadline(&self, now: HostInstant) -> Result<HostInstant, Refusal> {
        match self.status(now)? {
            ControlStatus::Live { until } => Ok(until),
            ControlStatus::Suspended { .. } => Err(Refusal::Authority(AuthorityError::ViewUnready)),
        }
    }
    /// The authorization deadline (lease and observation) while control is
    /// live. The view deadline bounds input SUBMISSION; lease-scoped work that
    /// only needs the grant to stand (a clipboard item's lifetime) is capped
    /// here and still checks `deadline` before each operation. A stale view
    /// refuses with `ViewUnready`, exactly as `deadline` does.
    pub fn authorization_deadline(&self, now: HostInstant) -> Result<HostInstant, Refusal> {
        match self.status(now)? {
            ControlStatus::Live { .. } => self.with(|a| a.lease_deadline()),
            ControlStatus::Suspended { .. } => Err(Refusal::Authority(AuthorityError::ViewUnready)),
        }
    }
    /// Refusal-only fence for a clipboard publication whose original deadline
    /// is already fixed. Never wait for policy after the final clock sample or
    /// return a newer cap. A contended read retires that clipboard owner without
    /// revoking otherwise live input; terminal authority decisions still fence
    /// the native input owner before releasing the policy lock.
    pub(crate) fn publication_refusal(&self, now: HostInstant) -> Option<Refusal> {
        if self.is_revoked() {
            return Some(Refusal::Revoked);
        }
        let Ok(mut authority) = self.authority.try_lock() else {
            return Some(Refusal::AuthorityUnavailable);
        };
        if self.is_revoked() {
            return Some(Refusal::Revoked);
        }
        if authority.lease_id() != Some(self.lease)
            || !authority.is_native_owner(&self.native_owner)
        {
            return Some(Refusal::Authority(AuthorityError::StaleLease));
        }
        match authority.control_status(now) {
            Ok(ControlStatus::Live { .. }) => None,
            Ok(ControlStatus::Suspended { .. }) => {
                Some(Refusal::Authority(AuthorityError::ViewUnready))
            }
            Err(error) => {
                self.revoke();
                // A terminal suspension-limit failure must not look like a
                // resumable clipboard pause, including on its first sample.
                Some(if error == AuthorityError::ViewUnready {
                    Refusal::Revoked
                } else {
                    Refusal::Authority(error)
                })
            }
        }
    }
    /// Live or suspended control at a freshly sampled clock. Any error has
    /// already revoked this lease's native owner (terminal).
    pub fn status(&self, now: HostInstant) -> Result<ControlStatus, Refusal> {
        let result = self.with(|a| {
            // Fence before releasing the policy lock on a terminal decision: a
            // concurrent renewal cannot install authority after it.
            a.control_status(now).inspect_err(|_| self.revoke())
        });
        if result.is_err() {
            self.revoke();
        }
        result
    }
    /// The native owner released every held key and button after a lapse.
    pub fn confirm_suspension_release(&self) -> Result<(), Refusal> {
        self.with(|a| a.confirm_suspension_release(self.lease))
    }
    /// Read-only final check for publishing this native owner's original grant.
    /// The retained owner identity must still match, including after revocation
    /// or a replacement grant with deliberately equal numeric credentials.
    /// An overtaken clock sample cannot move the shared authority backwards.
    pub fn authorize_ticket(&self, ticket: InputTicketId, now: HostInstant) -> Result<(), Refusal> {
        self.with(|a| {
            let at = a.serialized_time(now);
            a.authorize_submission(self.lease, ticket, at)
        })
    }
    fn with_time<T>(
        &self,
        clock: &mut HostInstant,
        sampled: HostInstant,
        f: impl FnOnce(&mut SessionAuthority, HostInstant) -> Result<T, AuthorityError>,
    ) -> Result<T, Refusal> {
        if sampled < *clock {
            self.revoke();
            return Err(Refusal::Authority(AuthorityError::ClockRegression));
        }
        *clock = sampled;
        self.with(|authority| {
            let now = authority.serialized_time(sampled);
            f(authority, now)
        })
    }
    fn with<T>(
        &self,
        f: impl FnOnce(&mut SessionAuthority) -> Result<T, AuthorityError>,
    ) -> Result<T, Refusal> {
        if self.is_revoked() {
            return Err(Refusal::Revoked);
        }
        let mut authority = self.authority.lock().map_err(|_| {
            self.revoke();
            Refusal::AuthorityUnavailable
        })?;
        if self.is_revoked() {
            return Err(Refusal::Revoked);
        }
        if authority.lease_id() != Some(self.lease)
            || !authority.is_native_owner(&self.native_owner)
        {
            return Err(Refusal::Authority(AuthorityError::StaleLease));
        }
        f(&mut authority).map_err(Refusal::Authority)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Authority(AuthorityError),
    Sequence(InputSequenceError),
    StaleSession,
    StaleLease,
    StaleView,
    OutOfBounds,
    Unsupported,
    InvalidTransition,
    RelativeOverflow,
    ModeMismatch,
    Revoked,
    Platform(PlatformError),
    UnknownEffect,
    AuthorityUnavailable,
    /// The final clock check found the original submission deadline passed;
    /// no native call was made. Never transparently retried.
    ExpiredAtBoundary,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Receipt {
    pub sequence: u64,
    pub outcome: InputOutcome,
    /// Confirmed native operations, not characters, clicks or semantic effects.
    pub submitted_operations: u32,
    pub refusal: Option<Refusal>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum Dispatch {
    Completed(Receipt),
    ConsumedWithoutReceipt,
    ObsoletePointer,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct Cleanup {
    pub submitted_releases: u16,
    /// Rejected/unknown releases remain tracked for later local-only cleanup.
    pub remaining: u16,
}

/// The granted view at the latest reference-recovery generation the media
/// owner installed. Geometry, viewport and configuration never move here.
fn follow_recovery(view: &mut InputView, authority: &SessionAuthority) {
    if let Some(generation) = authority.recovery_generation()
        && generation.supersedes(view.recovery)
    {
        view.recovery = generation;
    }
}

/// Owns one already granted input lease, its replay ledger, and synthetic held
/// state. Never reconstruct it to resume an old lease. No Clone or secret Debug.
/// The enclosing OS share-session owner still arbitrates the global controller.
pub struct InputSession {
    authority: InputMonitor,
    session: RemoteSessionId,
    lease: InputLeaseId,
    view: InputView,
    bounds: InputBounds,
    capabilities: Capabilities,
    ledger: InputSequenceLedger,
    receipts: [Option<Receipt>; MAX_RETAINED_INPUT_RECEIPTS],
    receipt_cursor: usize,
    revoke: RevokeHandle,
    keys: [bool; 256],
    buttons: [bool; 5],
    wheel: Option<WheelDirection>,
    pointer_floor: Option<u64>,
    mode: PointerMode,
    mode_epoch: u64,
    cumulative: (i64, i64),
    reconciliation_floor: Option<u64>,
    reconciliation: Option<Reconciliation>,
    clock: HostInstant,
    control_taken: bool,
}
impl InputSession {
    pub fn new(
        authority: SessionAuthority,
        credentials: InputCredentials,
        bounds: InputBounds,
        capabilities: Capabilities,
        now: HostInstant,
    ) -> Result<Self, Refusal> {
        Self::from_shared_authority(
            Arc::new(Mutex::new(authority)),
            credentials,
            bounds,
            capabilities,
            now,
        )
    }
    /// Attach native input to the SAME locally approved authority used by media.
    /// This neither grants a lease nor marks a view ready. The local OS-session
    /// owner must reserve the single native seat and retain the shared authority;
    /// callers must use one host-monotonic clock domain across all participants.
    /// The mutex protects pure policy only, never caller clocks or native calls.
    pub fn from_shared_authority(
        shared: Arc<Mutex<SessionAuthority>>,
        credentials: InputCredentials,
        bounds: InputBounds,
        capabilities: Capabilities,
        now: HostInstant,
    ) -> Result<Self, Refusal> {
        let native_owner = {
            let mut authority = shared.lock().map_err(|_| Refusal::AuthorityUnavailable)?;
            if authority.session() != credentials.session {
                return Err(Refusal::StaleSession);
            }
            let at = authority.serialized_time(now);
            authority
                .authorize_submission(credentials.lease, credentials.ticket, at)
                .map_err(Refusal::Authority)?;
            authority
                .claim_native_owner(credentials.lease)
                .map_err(Refusal::Authority)?
        };
        let revoke = RevokeHandle(Arc::new(AtomicBool::new(false)));
        let authority = InputMonitor {
            authority: shared,
            revoke: revoke.clone(),
            lease: credentials.lease,
            native_owner,
        };
        Ok(Self {
            authority,
            session: credentials.session,
            lease: credentials.lease,
            view: credentials.view,
            bounds,
            capabilities,
            ledger: InputSequenceLedger::new(credentials.lease, MAX_RETAINED_INPUT_RECEIPTS)
                .map_err(Refusal::Sequence)?,
            receipts: [None; MAX_RETAINED_INPUT_RECEIPTS],
            receipt_cursor: 0,
            revoke,
            keys: [false; 256],
            buttons: [false; 5],
            wheel: None,
            pointer_floor: None,
            mode: PointerMode::Absolute,
            mode_epoch: 0,
            cumulative: (0, 0),
            reconciliation_floor: None,
            reconciliation: None,
            clock: now,
            control_taken: false,
        })
    }
    /// Scope of this already admitted native owner: its granted view, at the
    /// latest reference-recovery generation seen when a ticket was issued.
    /// Naming a ticket here does not issue it; the authority must first accept
    /// `issue_ticket`.
    pub fn ticket_credentials(&self, ticket: InputTicketId) -> InputCredentials {
        InputCredentials {
            session: self.session,
            lease: self.lease,
            ticket,
            view: self.view,
        }
    }
    /// Immutable locally granted geometry for native factory validation.
    pub const fn bounds(&self) -> InputBounds {
        self.bounds
    }
    /// The negotiated operations, which may be a subset of native support.
    pub const fn capabilities(&self) -> Capabilities {
        self.capabilities
    }
    pub fn monitor(&self) -> InputMonitor {
        self.authority.clone()
    }
    pub fn revoke_handle(&self) -> RevokeHandle {
        self.revoke.clone()
    }
    /// Fence first. Cleanup is explicit and may remain uncertain after a failed OS call.
    pub fn revoke(&mut self) {
        self.revoke.revoke();
        self.ledger.fence();
    }
    /// Focus loss, view/configuration/mapping replacement and worker failure
    /// require a new grant. Restoring pixels never resurrects this input owner.
    pub fn invalidate_view(&mut self) {
        self.revoke();
    }
    pub fn suspend(&mut self) {
        self.revoke();
    }
    pub fn issue_observation_challenge(
        &mut self,
        nonce: u128,
        now: HostInstant,
    ) -> Result<HostInstant, Refusal> {
        self.check_active()?;
        self.authority.with_time(&mut self.clock, now, |a, at| {
            a.issue_observation_challenge(nonce, at)
        })
    }
    pub fn renew_observation(
        &mut self,
        nonce: u128,
        now: HostInstant,
    ) -> Result<HostInstant, Refusal> {
        self.check_active()?;
        self.authority.with_time(&mut self.clock, now, |a, at| {
            a.respond_observation_challenge(nonce, at)
        })
    }
    pub fn issue_control_challenge(
        &mut self,
        nonce: u128,
        now: HostInstant,
    ) -> Result<HostInstant, Refusal> {
        self.check_active()?;
        self.authority.with_time(&mut self.clock, now, |a, at| {
            a.issue_control_challenge(nonce, at)
        })
    }
    pub fn renew_control(&mut self, nonce: u128, now: HostInstant) -> Result<HostInstant, Refusal> {
        self.check_active()?;
        self.authority.with_time(&mut self.clock, now, |a, at| {
            a.respond_control_challenge(self.lease, nonce, at)
        })
    }
    /// The local authority supplies a fresh unpredictable ID. This is NOT an
    /// automatic retry API: consumed actions remain consumed after renewal.
    pub fn issue_ticket(
        &mut self,
        ticket: InputTicketId,
        now: HostInstant,
    ) -> Result<HostInstant, Refusal> {
        self.issue_ticket_timed(ticket, now).map(|(_, until)| until)
    }
    /// The serialization-time issuance sample and its actual exclusive expiry.
    /// A competing authority writer may overtake a pre-lock native sample; wire
    /// metadata must use the same effective time as the policy, never invent a TTL.
    pub fn issue_ticket_timed(
        &mut self,
        ticket: InputTicketId,
        now: HostInstant,
    ) -> Result<(HostInstant, HostInstant), Refusal> {
        self.issue_ticket_authority_timed(ticket, now)
            .map(|(issued, until, _)| (issued, until))
    }
    /// Issue on the original owner and snapshot its actual authorization in
    /// the SAME serialized transition. The third value is the existing lease
    /// and observation cap, independent of the shorter input/view deadlines.
    /// This reports authority; it neither renews it nor extends any old ticket.
    pub fn issue_ticket_authority_timed(
        &mut self,
        ticket: InputTicketId,
        now: HostInstant,
    ) -> Result<(HostInstant, HostInstant, HostInstant), Refusal> {
        self.issue_ticket_proof_timed(ticket, now)
            .map(|proof| (proof.issued_at, proof.expires_at, proof.authority_until))
    }
    /// Snapshot only an applied presentation report, alongside the existing
    /// ticket/lease deadlines. Legacy readiness can issue an ordinary ticket
    /// but carries no presentation acknowledgement.
    pub fn issue_ticket_proof_timed(
        &mut self,
        ticket: InputTicketId,
        now: HostInstant,
    ) -> Result<IssuedTicketProof, Refusal> {
        self.issue_ticket_snapshot(ticket, now, false)
    }
    /// Strict negotiated readiness issuance: without an applied report, refuse
    /// before allocating a ticket. This shares the original owner, lock and
    /// final issuance time with the ordinary ticket path.
    pub fn issue_readiness_ticket_timed(
        &mut self,
        ticket: InputTicketId,
        now: HostInstant,
    ) -> Result<IssuedTicketProof, Refusal> {
        self.issue_ticket_snapshot(ticket, now, true)
    }
    fn issue_ticket_snapshot(
        &mut self,
        ticket: InputTicketId,
        now: HostInstant,
        require_presented: bool,
    ) -> Result<IssuedTicketProof, Refusal> {
        self.check_active()?;
        let view = &mut self.view;
        let lease = self.lease;
        self.authority.with_time(&mut self.clock, now, |a, at| {
            follow_recovery(view, a);
            let expires_at = if require_presented {
                a.issue_presented_input_ticket(lease, ticket, at)?
            } else {
                a.issue_input_ticket(lease, ticket, at)?
            };
            Ok(IssuedTicketProof {
                issued_at: at,
                expires_at,
                authority_until: a.lease_deadline()?,
                presented_sequence: a.presented_sequence(),
            })
        })
    }
    /// Service independently during idle, not only when a packet arrives.
    /// Ticket expiry rejects actions. A stale view suspends the lease: held
    /// state is released (without revoking) and, once nothing is held, the
    /// release is confirmed so fresh readiness may revive input (plan 11.3).
    /// Lease, observation or suspension-limit expiry revokes and cleans up.
    /// A runtime watchdog must call this; this type starts no timer itself.
    pub fn maintain(&mut self, now: HostInstant, sink: &mut impl InputSink) -> Cleanup {
        if !self.revoke.is_revoked() {
            match self
                .authority
                .with_time(&mut self.clock, now, SessionAuthority::control_status)
            {
                Ok(ControlStatus::Live { .. }) => {}
                Ok(ControlStatus::Suspended { released, .. }) => {
                    let cleanup = self.release_held(sink);
                    if cleanup.remaining == 0 && !released {
                        // A failed confirmation leaves the suspension pending:
                        // readiness stays refused, which is the safe side.
                        let _ = self.authority.confirm_suspension_release();
                    }
                    return cleanup;
                }
                Err(_) => self.revoke(),
            }
        }
        if self.revoke.is_revoked() {
            self.cleanup(sink)
        } else {
            Cleanup {
                submitted_releases: 0,
                remaining: self.held_count(),
            }
        }
    }
    /// Release-only, bounded local cleanup. No remote ticket can create presses
    /// here. Uncertain releases stay tracked. Local physical-key collisions are
    /// a platform trust limitation, not claimed to be perfectly attributable.
    pub fn cleanup(&mut self, sink: &mut impl InputSink) -> Cleanup {
        self.revoke();
        self.release_held(sink)
    }
    /// The release-only part of cleanup, WITHOUT fencing this owner: a
    /// suspended lease keeps its identity and ledger. No press is possible.
    pub fn release_held(&mut self, sink: &mut impl InputSink) -> Cleanup {
        let mut submitted = 0;
        if let Some(direction) = self.wheel {
            let prepared = PreparedSink(sink);
            let op = Operation::Wheel {
                direction,
                pressed: false,
            };
            if prepared.0.prepare(op).is_ok() && prepared.0.submit(op) == Submission::Submitted {
                self.wheel = None;
                submitted += 1;
            }
        }
        for index in 0..self.keys.len() {
            if self.keys[index] {
                let key = PhysicalKey::new(u16::try_from(index).expect("fixed key array"));
                if let Some(key) = key {
                    let op = Operation::Key {
                        key,
                        transition: KeyTransition::Release,
                    };
                    if sink.prepare(op).is_ok() && sink.submit(op) == Submission::Submitted {
                        self.keys[index] = false;
                        submitted += 1;
                    }
                }
            }
        }
        for (index, button) in [
            PointerButton::Primary,
            PointerButton::Secondary,
            PointerButton::Middle,
            PointerButton::Back,
            PointerButton::Forward,
        ]
        .into_iter()
        .enumerate()
        {
            if self.buttons[index] {
                let op = Operation::Button {
                    button,
                    pressed: false,
                };
                if sink.prepare(op).is_ok() && sink.submit(op) == Submission::Submitted {
                    self.buttons[index] = false;
                    submitted += 1;
                }
            }
        }
        Cleanup {
            submitted_releases: submitted,
            remaining: self.held_count(),
        }
    }
    /// Read an already recorded reliable result without admitting or retrying
    /// an action. Used by native supervision after an unwind to retain the
    /// confirmed operation prefix. Eviction remains explicit; no input content.
    pub fn retained_receipt(&self, sequence: u64) -> Option<Receipt> {
        self.receipts
            .iter()
            .flatten()
            .find(|r| r.sequence == sequence)
            .copied()
    }
    pub fn held_count(&self) -> u16 {
        u16::try_from(
            self.keys
                .iter()
                .chain(&self.buttons)
                .filter(|held| **held)
                .count()
                + usize::from(self.wheel.is_some()),
        )
        .expect("fixed held arrays")
    }
    pub fn dispatch(
        &mut self,
        request: InputRequest<'_>,
        sink: &mut impl InputSink,
        mut clock: impl FnMut() -> HostInstant,
    ) -> Result<Dispatch, Refusal> {
        if request.credentials.session != self.session {
            return Err(Refusal::StaleSession);
        }
        if request.credentials.lease != self.lease {
            return Err(Refusal::StaleLease);
        }
        let pointer = request.event.is_pointer();
        if pointer {
            if self
                .pointer_floor
                .is_some_and(|floor| request.sequence <= floor)
            {
                return Ok(Dispatch::ObsoletePointer);
            }
            self.check_active()?;
            self.pointer_floor = Some(request.sequence);
        } else {
            match self.ledger.admit(self.lease, request.sequence) {
                Ok(InputAdmission::Admitted) => {}
                Ok(InputAdmission::Completed(_)) => {
                    return Ok(self
                        .receipts
                        .iter()
                        .flatten()
                        .find(|r| r.sequence == request.sequence)
                        .copied()
                        .map_or(Dispatch::ConsumedWithoutReceipt, Dispatch::Completed));
                }
                Ok(InputAdmission::ConsumedWithoutReceipt | InputAdmission::InFlight) => {
                    return Ok(Dispatch::ConsumedWithoutReceipt);
                }
                Err(error) => {
                    if self.ledger.is_fenced() {
                        self.revoke();
                    }
                    return Err(Refusal::Sequence(error));
                }
            }
        }
        let mut attempt = Attempt {
            owner: self,
            request,
            pointer,
            submitted: 0,
            uncertain: false,
            completed: false,
        };
        let result = attempt.execute(sink, &mut clock);
        Ok(Dispatch::Completed(attempt.finish(result)))
    }
    fn check_active(&self) -> Result<(), Refusal> {
        if self.revoke.is_revoked() || self.ledger.is_fenced() {
            Err(Refusal::Revoked)
        } else {
            Ok(())
        }
    }
    /// Policy authorization, returning the exclusive deadline for this exact
    /// submission (ticket, lease, observation and bounded view, whichever is
    /// earliest). A separate executor must not submit at or after it.
    fn check(
        &mut self,
        credentials: InputCredentials,
        now: HostInstant,
    ) -> Result<HostInstant, Refusal> {
        self.check_active()?;
        // A recovery can replace the view while this input waits for policy.
        // Check the current recovery generation and the submission deadline
        // under ONE authority lock. A separate preflight lock could accept an
        // obsolete view after recovery advances between the two acquisitions.
        let view = &mut self.view;
        let lease = self.lease;
        self.authority.with_time(&mut self.clock, now, |a, at| {
            follow_recovery(view, a);
            if credentials.view != *view {
                return Ok(Err(Refusal::StaleView));
            }
            Ok(a.submission_deadline(lease, credentials.ticket, at)
                .map_err(Refusal::Authority))
        })?
    }
    fn check_submission(
        &mut self,
        credentials: InputCredentials,
        clock: &mut impl FnMut() -> HostInstant,
    ) -> Result<HostInstant, Refusal> {
        let until = self.check(credentials, clock())?;
        // Policy-lock contention can outlive the pre-lock clock sample even
        // when no policy writer advances its serialized time. Sample again
        // AFTER releasing every lock, preserving this exact exclusive deadline:
        // another policy check could block again or replace the original cap.
        let sampled = clock();
        if sampled < self.clock {
            self.revoke();
            return Err(Refusal::Authority(AuthorityError::ClockRegression));
        }
        self.clock = sampled;
        self.check_active()?;
        if sampled >= until {
            return Err(Refusal::ExpiredAtBoundary);
        }
        Ok(until)
    }
    fn require(&self, cap: Capability) -> Result<(), Refusal> {
        if self.capabilities.contains(cap) {
            Ok(())
        } else {
            Err(Refusal::Unsupported)
        }
    }
    fn position(&self, position: DesktopPoint) -> Result<(), Refusal> {
        self.require(Capability::Absolute)?;
        if self.mode != PointerMode::Absolute {
            return Err(Refusal::ModeMismatch);
        }
        if !self.bounds.contains(position) {
            return Err(Refusal::OutOfBounds);
        }
        Ok(())
    }
    fn barrier(&mut self, barrier: u64) {
        self.pointer_floor = Some(self.pointer_floor.map_or(barrier, |old| old.max(barrier)));
    }
    fn record(&mut self, receipt: Receipt, pointer: bool) {
        if !pointer {
            let recorded =
                self.ledger
                    .record_outcome(self.lease, receipt.sequence, receipt.outcome);
            if recorded.is_err() {
                self.revoke();
            }
            self.receipts[self.receipt_cursor] = Some(receipt);
            self.receipt_cursor = (self.receipt_cursor + 1) % self.receipts.len();
        }
        let live = matches!(
            receipt.outcome,
            InputOutcome::SubmittedToOs | InputOutcome::AppliedLocally
        ) || (pointer && stale_pointer(receipt));
        if !live {
            self.revoke();
        }
    }
}

/// Pointer state refused before any native call because the view or ticket it
/// was decided on is no longer current. A stale view suspends input (plan
/// 11.3) and a recovery makes older views stale (plan 12.3); pointer state is
/// latest-wins and fences no dependent input, so such a refusal drops it and
/// control continues. Before this, one pointer datagram still in flight when
/// a narrowed downlink delayed the view's evidence ended the session (fr-7al9).
/// Lease, observation and clock failures, platform refusals and unknown
/// effects still end the owner, as does any refused ordered action.
/// `ExpiredAtBoundary` is the exception: the earliest of the ticket, lease,
/// observation and view bounds passed after the check admitted the pointer
/// (at the second clock sample, or in an executor's own sample, with no native
/// call). If that bound was the lease or the observation, the next input that
/// is checked is refused with that cause, which ends the owner.
fn stale_pointer(receipt: Receipt) -> bool {
    receipt.submitted_operations == 0
        && matches!(
            receipt.outcome,
            InputOutcome::RejectedBeforeSubmission | InputOutcome::ExpiredBeforeSubmission
        )
        && matches!(
            receipt.refusal,
            Some(
                Refusal::StaleView
                    | Refusal::ExpiredAtBoundary
                    | Refusal::Authority(
                        AuthorityError::ViewUnready
                            | AuthorityError::TicketInvalid
                            | AuthorityError::TicketExpired
                    )
            )
        )
}

impl Drop for InputSession {
    fn drop(&mut self) {
        // Monitors cannot outlive the submission owner as live authority.
        // Native release remains an explicit, separately acknowledged operation.
        self.revoke.revoke();
    }
}

struct Attempt<'a, 'event> {
    owner: &'a mut InputSession,
    request: InputRequest<'event>,
    pointer: bool,
    submitted: u32,
    uncertain: bool,
    completed: bool,
}
impl Attempt<'_, '_> {
    fn one(
        &mut self,
        op: Operation,
        sink: &mut impl InputSink,
        clock: &mut impl FnMut() -> HostInstant,
    ) -> Result<(), Refusal> {
        // Install the cleanup guard before prepare: even preparation can panic
        // after acquiring reversible platform state. No native press is allowed
        // in prepare, and a stale ticket must not leave that state stranded.
        let prepared = PreparedSink(sink);
        prepared.0.prepare(op).map_err(Refusal::Platform)?;
        // Track a possible press BEFORE invoking the platform. Even a panic or
        // an unknown native result must leave enough state for release cleanup.
        // Do not track it until final native revalidation AND authorization have
        // succeeded: neither a failed callback nor a preflight panic is a press.
        let previous = match op {
            Operation::Key {
                key,
                transition: KeyTransition::Press,
            } => Some(self.owner.keys[usize::from(key.usage())]),
            Operation::Button {
                button,
                pressed: true,
            } => Some(self.owner.buttons[button as usize - 1]),
            _ => None,
        };
        let previous_wheel = self.owner.wheel;
        let result = prepared.0.submit_authorized(op, &mut || {
            let until = self
                .owner
                .check_submission(self.request.credentials, clock)?;
            self.track(op, true);
            self.uncertain = true;
            Ok(until)
        });
        let refusal = match result {
            Ok(Submission::Submitted) => {
                self.uncertain = false;
                self.submitted += 1;
                self.track(op, false);
                return Ok(());
            }
            Ok(Submission::Unknown) => return Err(Refusal::UnknownEffect),
            // Each names a confirmed absence of the native call, like
            // NotSubmitted: restore the pessimistic press tracking below.
            Ok(Submission::NotSubmitted(error)) => Refusal::Platform(error),
            Ok(Submission::Expired) => Refusal::ExpiredAtBoundary,
            Ok(Submission::Fenced) => Refusal::Revoked,
            Err(error) => error,
        };
        self.uncertain = false;
        if matches!(op, Operation::Wheel { pressed: true, .. }) {
            self.owner.wheel = previous_wheel;
        }
        if let Some(old) = previous {
            match op {
                Operation::Key { key, .. } => {
                    self.owner.keys[usize::from(key.usage())] = old;
                }
                Operation::Button { button, .. } => {
                    self.owner.buttons[button as usize - 1] = old;
                }
                _ => {}
            }
        }
        Err(refusal)
    }
    fn track(&mut self, op: Operation, before: bool) {
        match op {
            Operation::Wheel {
                direction,
                pressed: true,
            } => self.owner.wheel = Some(direction),
            Operation::Wheel { pressed: false, .. } if !before => self.owner.wheel = None,
            Operation::Key {
                key,
                transition: KeyTransition::Press,
            } => self.owner.keys[usize::from(key.usage())] = true,
            Operation::Key {
                key,
                transition: KeyTransition::Release,
            } if !before => self.owner.keys[usize::from(key.usage())] = false,
            Operation::Button {
                button,
                pressed: true,
            } => self.owner.buttons[button as usize - 1] = true,
            Operation::Button {
                button,
                pressed: false,
            } if !before => self.owner.buttons[button as usize - 1] = false,
            _ => {}
        }
    }
    fn key_transition(
        &mut self,
        key: PhysicalKey,
        transition: KeyTransition,
        sink: &mut impl InputSink,
        clock: &mut impl FnMut() -> HostInstant,
    ) -> Result<(), Refusal> {
        self.owner.require(Capability::Keys)?;
        let held = self.owner.keys[usize::from(key.usage())];
        match transition {
            KeyTransition::Repeat => {
                self.owner.require(Capability::Repeat)?;
                if !held {
                    return Err(Refusal::InvalidTransition);
                }
            }
            KeyTransition::Press if held => return Err(Refusal::InvalidTransition),
            KeyTransition::Release if !held => return Err(Refusal::InvalidTransition),
            _ => {}
        }
        if transition == KeyTransition::Repeat && sink.repeat_requires_pair() {
            self.one(
                Operation::Key {
                    key,
                    transition: KeyTransition::Release,
                },
                sink,
                clock,
            )?;
            self.one(
                Operation::Key {
                    key,
                    transition: KeyTransition::Press,
                },
                sink,
                clock,
            )
        } else {
            self.one(Operation::Key { key, transition }, sink, clock)
        }
    }
    fn wheel_steps(
        &mut self,
        discrete: LineScroll,
        sink: &mut impl InputSink,
        clock: &mut impl FnMut() -> HostInstant,
    ) -> Result<(), Refusal> {
        for direction in discrete.steps() {
            for pressed in [true, false] {
                self.one(Operation::Wheel { direction, pressed }, sink, clock)?;
            }
        }
        Ok(())
    }
    fn execute(
        &mut self,
        sink: &mut impl InputSink,
        clock: &mut impl FnMut() -> HostInstant,
    ) -> Result<(), Refusal> {
        self.owner.check(self.request.credentials, clock())?;
        match self.request.event {
            InputEvent::Key { key, transition } => {
                self.key_transition(key, transition, sink, clock)
            }
            InputEvent::Pointer { position } => {
                self.owner.position(position)?;
                self.one(Operation::Absolute(position), sink, clock)
            }
            InputEvent::Button {
                button,
                pressed,
                position,
                barrier,
            } => {
                self.owner.require(Capability::Buttons)?;
                self.owner.position(position)?;
                if self.owner.buttons[button as usize - 1] == pressed {
                    return Err(Refusal::InvalidTransition);
                }
                self.owner.barrier(barrier);
                self.one(Operation::Absolute(position), sink, clock)?;
                self.one(Operation::Button { button, pressed }, sink, clock)
            }
            InputEvent::Scroll {
                position,
                barrier,
                x,
                y,
                unit,
            } => {
                self.owner.require(match unit {
                    ScrollUnit::Pixels => Capability::PixelScroll,
                    ScrollUnit::Lines => Capability::LineScroll,
                })?;
                self.owner.position(position)?;
                // Validate the entire native work bound before even positioning.
                // A fractional/oversized request cannot leave a partial move.
                let discrete = if unit == ScrollUnit::Lines && sink.line_scroll_requires_pairs() {
                    Some(LineScroll::new(x, y).ok_or(Refusal::Unsupported)?)
                } else {
                    None
                };
                self.owner.barrier(barrier);
                self.one(Operation::Absolute(position), sink, clock)?;
                if let Some(discrete) = discrete {
                    self.wheel_steps(discrete, sink, clock)
                } else {
                    self.one(Operation::Scroll { x, y, unit }, sink, clock)
                }
            }
            InputEvent::Text(text) => {
                self.owner.require(Capability::Text)?;
                if text.is_empty() || text.len() > crate::input::MAX_COMMITTED_TEXT_BYTES {
                    return Err(Refusal::Unsupported);
                }
                for scalar in text.chars() {
                    self.one(Operation::Text(scalar), sink, clock)?;
                }
                Ok(())
            }
            InputEvent::Relative {
                mode_epoch,
                cumulative_x,
                cumulative_y,
            } => {
                self.owner.require(Capability::Relative)?;
                if self.owner.mode != PointerMode::Relative || mode_epoch != self.owner.mode_epoch {
                    return Err(Refusal::ModeMismatch);
                }
                let delta = |new: i64, old: i64| {
                    new.checked_sub(old)
                        .and_then(|n| i32::try_from(n).ok())
                        .ok_or(Refusal::RelativeOverflow)
                };
                let x = delta(cumulative_x, self.owner.cumulative.0)?;
                let y = delta(cumulative_y, self.owner.cumulative.1)?;
                if x != 0 || y != 0 {
                    self.one(Operation::Relative { x, y }, sink, clock)?;
                }
                self.owner.cumulative = (cumulative_x, cumulative_y);
                Ok(())
            }
            InputEvent::Mode { mode, epoch } => {
                self.owner.require(match mode {
                    PointerMode::Absolute => Capability::Absolute,
                    PointerMode::Relative => Capability::Relative,
                })?;
                if epoch <= self.owner.mode_epoch || self.owner.held_count() != 0 {
                    return Err(Refusal::InvalidTransition);
                }
                self.owner.mode = mode;
                self.owner.mode_epoch = epoch;
                self.owner.cumulative = (0, 0);
                // A new ticket binds the new mode. Old absolute datagrams do not
                // carry a mode epoch, so they MUST NOT survive this transition.
                self.owner
                    .authority
                    .with(|a| a.invalidate_input_tickets(self.owner.lease))?;
                Ok(())
            }
        }
    }
    fn receipt(&self, result: Result<(), Refusal>) -> Receipt {
        let outcome = if self.uncertain {
            InputOutcome::EffectUnknown
        } else if result.is_ok() {
            if self.submitted == 0 {
                InputOutcome::AppliedLocally
            } else {
                InputOutcome::SubmittedToOs
            }
        } else if self.submitted > 0 {
            InputOutcome::PartiallySubmittedToOs
        } else {
            match result {
                Err(
                    Refusal::Authority(
                        AuthorityError::TicketExpired
                        | AuthorityError::LeaseExpired
                        | AuthorityError::ObservationExpired,
                    )
                    | Refusal::ExpiredAtBoundary,
                ) => InputOutcome::ExpiredBeforeSubmission,
                Err(Refusal::Revoked) => InputOutcome::CancelledBeforeSubmission,
                _ => InputOutcome::RejectedBeforeSubmission,
            }
        };
        Receipt {
            sequence: self.request.sequence,
            outcome,
            submitted_operations: self.submitted,
            refusal: result.err(),
        }
    }
    fn finish(mut self, result: Result<(), Refusal>) -> Receipt {
        let receipt = self.receipt(result);
        self.owner.record(receipt, self.pointer);
        self.completed = true;
        receipt
    }
}
impl Drop for Attempt<'_, '_> {
    fn drop(&mut self) {
        if !self.completed {
            let receipt = self.receipt(Err(if self.uncertain {
                Refusal::UnknownEffect
            } else {
                Refusal::Revoked
            }));
            self.owner.record(receipt, self.pointer);
        }
    }
}
