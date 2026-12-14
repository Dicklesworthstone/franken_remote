//! Locally selected file -> bounded disk source -> original file channel -> proof.
//!
//! The parent session owns/drives QUIC and supplies live authorization. No path
//! from the peer is opened. Each transfer is offered once, and a lost publication
//! proof is unknown, never an invitation to retry. Service before/after network I/O.
pub mod batch;
#[cfg(unix)]
mod expected;
#[cfg(unix)]
pub(crate) use expected::ExpectedSource;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use source::snapshot_selected;
#[cfg(unix)]
pub(crate) use source::{SourceSnapshot, SourceSnapshotCache, snapshot_selected_cached};
mod flight;
mod flow;
#[cfg(all(test, target_os = "linux"))]
mod reply_tests;
mod source;
mod sync;
use crate::{
    atp,
    receive::{MAX_CHUNK_BYTES, Publication},
    session::{Authority, Permission},
};
use asupersync::{
    atp::safety::validate_portable_path_component,
    bytes::BytesMut,
    codec::Decoder,
    cx::Cx,
    net::atp::{
        protocol::{AtpFrameCodec, Frame, FrameType, ProtocolVersion},
        transport_common::FileKind,
        transport_tcp::{ReceiveReceipt, TransferManifest},
    },
    time::TimerDriverHandle,
};
use fr_transport::quic::{self, ConnectionBinding, QuicRecords, files::FilesChannel};
use fr_wire::{
    WireError,
    files::{self, Body, Direction, Disposition, Message, Reason},
};
use source::{Event, Source};
use std::{fs::File, io, time::Duration};
pub(crate) use sync::SourceScope;

#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub max_file_bytes: u64,
    pub bytes_per_second: u32,
    pub transfer_lifetime: Duration,
    pub record_lifetime: Duration,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            max_file_bytes: 4 * 1024 * 1024 * 1024,
            bytes_per_second: 8 * 1024 * 1024,
            transfer_lifetime: Duration::from_mins(30),
            record_lifetime: Duration::from_secs(1),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Limits,
    Name,
    WrongConnection,
    WrongRole,
    Clock,
    Expired,
    Cancelled,
    Busy,
    Closed,
    Source,
    SourceChanged,
    Spawn,
    Worker,
    Protocol,
    Io(io::ErrorKind),
    Transport(quic::Error),
    Wire(WireError),
}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "file-send: {self:?}")
    }
}
impl std::error::Error for Error {}

/// The selected recipient reports publication; this is not independent filesystem observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    HostPublished {
        bytes: u64,
        publication: Publication,
    },
    HostRefused(Reason),
    ControllerPublished {
        bytes: u64,
        publication: Publication,
    },
    ControllerRefused(Reason),
    /// No completion request was admitted; the recipient may still own private staging.
    InterruptedBeforePublication(Error),
    /// Completion was admitted or the recipient reports uncertainty. Never auto-retry.
    PublicationUnknown,
}
impl Outcome {
    fn published(direction: Direction, bytes: u64, publication: Publication) -> Self {
        match direction {
            Direction::ToHost => Self::HostPublished { bytes, publication },
            Direction::ToController => Self::ControllerPublished { bytes, publication },
        }
    }
    fn refused(direction: Direction, reason: Reason) -> Self {
        match direction {
            Direction::ToHost => Self::HostRefused(reason),
            Direction::ToController => Self::ControllerRefused(reason),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Receipt {
    pub id: u64,
    pub outcome: Outcome,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Idle,
    /// A selected batch is waiting to start its next source under live authority.
    Queued,
    Preparing,
    AwaitingAcceptance,
    Streaming,
    AwaitingProof,
    Finished,
    Closed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub id: u64,
    /// Bytes queued into the native channel, NOT bytes published at the host.
    pub queued_bytes: u64,
    pub total_bytes: Option<u64>,
}
struct Packet {
    bytes: Vec<u8>,
    deadline: u64,
    cost: u64,
    completing: bool,
}
impl Drop for Packet {
    fn drop(&mut self) {
        self.bytes.fill(0);
    }
}
struct Transfer {
    id: u64,
    source: Source,
    stage: Stage,
    deadline: u64,
    total: Option<u64>,
    profile: u16,
    entries: Vec<(u64, u64)>,
    root: String,
    queued: u64,
    rate: u32,
    chunk: usize,
    tokens: u128,
    token_time: u64,
    ready: Option<Event>,
    packet: Option<Packet>,
    completion_admitted: bool,
    result: Option<Receipt>,
    cleanup: Option<Result<(), Error>>,
    /// A sync scan selects a particular source version. Re-hashing may never
    /// silently substitute a later version before recording its publication.
    #[cfg(unix)]
    expected_source: Option<ExpectedSource>,
}

/// Exclusive borrow prevents independent senders from recreating the channel's
/// sequence domain. A pending result/cleanup must be collected before another
/// file can start. Disk work never runs in `begin`, `service`, or `take_result`.
/// Call `cancel` before abandoning an active sender, then observe cleanup. Drop
/// only requests local source shutdown; it cannot retire a connection it does not
/// own or certify completion of a blocked kernel read.
pub struct Sender<'a> {
    lane: ChannelOwner<'a>,
    connection: ConnectionBinding,
    cx: Cx,
    clock: TimerDriverHandle,
    policy: Policy,
    source_scope: Option<SourceScope>,
    next: u64,
    flight: flight::Flight,
    batch: Option<batch::Batch>,
    transfer: Option<Transfer>,
    sync_preflight: Option<sync::Preflight>,
    closed: bool,
    paused: bool,
}
// Both entry points use the same transfer state machine and sequence domain.
// Owning the channel avoids a self-referential running session; borrowing keeps
// the existing API and its exclusive-access guarantees intact.
enum ChannelOwner<'a> {
    Borrowed(&'a mut FilesChannel),
    Owned(Box<FilesChannel>),
}
impl std::ops::Deref for ChannelOwner<'_> {
    type Target = FilesChannel;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(channel) => channel,
            Self::Owned(channel) => channel,
        }
    }
}
impl std::ops::DerefMut for ChannelOwner<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Borrowed(channel) => channel,
            Self::Owned(channel) => channel,
        }
    }
}
impl Sender<'static> {
    /// Consume the completed original channel for storage in a running session.
    /// No new attachment, authority, transfer identity or runtime is created.
    /// Call `cancel` before closing the parent and keep this owner until source
    /// cleanup/results are collected. Abandonment conservatively fences the lane.
    /// This low-level entry point relies on the caller to stop source work;
    /// native sessions use [`Self::owning_authorized`] for independent checks.
    pub fn owning(
        cx: Cx,
        q: &QuicRecords,
        lane: FilesChannel,
        policy: Policy,
    ) -> Result<Self, Error> {
        Self::with_channel(cx, q, ChannelOwner::Owned(Box::new(lane)), policy, None)
    }

    /// Bind every later local selection to this original control owner and
    /// file permission before any disk worker starts. Hashing and payload reads
    /// keep checking that immutable scope even when the parent is not serviced.
    /// Neither a later batch nor a successful publication can replace it.
    pub fn owning_authorized(
        cx: Cx,
        q: &QuicRecords,
        lane: FilesChannel,
        policy: Policy,
        authority: Authority,
        permission: Permission,
    ) -> Result<Self, Error> {
        Self::with_channel(
            cx,
            q,
            ChannelOwner::Owned(Box::new(lane)),
            policy,
            Some(SourceScope::for_sender(authority, permission)),
        )
    }
}
impl std::fmt::Debug for Sender<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileSender")
            .field("stage", &self.stage())
            .field("paused", &self.paused)
            .finish_non_exhaustive()
    }
}
impl<'a> Sender<'a> {
    /// Low-level caller-supervised source lifetime. Native controlled owners
    /// use [`Self::new_authorized`] or [`Self::owning_authorized`] instead.
    pub fn new(
        cx: Cx,
        q: &QuicRecords,
        lane: &'a mut FilesChannel,
        policy: Policy,
    ) -> Result<Self, Error> {
        Self::with_channel(cx, q, ChannelOwner::Borrowed(lane), policy, None)
    }

    /// Borrow an original file lane while retaining independent source
    /// authority for all its single-file, directory and batch selections.
    pub fn new_authorized(
        cx: Cx,
        q: &QuicRecords,
        lane: &'a mut FilesChannel,
        policy: Policy,
        authority: Authority,
        permission: Permission,
    ) -> Result<Self, Error> {
        Self::with_channel(
            cx,
            q,
            ChannelOwner::Borrowed(lane),
            policy,
            Some(SourceScope::for_sender(authority, permission)),
        )
    }
    fn with_channel(
        cx: Cx,
        q: &QuicRecords,
        lane: ChannelOwner<'a>,
        policy: Policy,
        source_scope: Option<SourceScope>,
    ) -> Result<Self, Error> {
        lane.check(q).map_err(Error::Transport)?;
        if lane.retained_send_records(q).map_err(Error::Transport)? != 0 {
            return Err(Error::Busy);
        }
        if lane.outgoing().sender != lane.outgoing().direction.source() {
            return Err(Error::WrongRole);
        }
        if policy.max_file_bytes == 0
            || policy.bytes_per_second == 0
            || policy.transfer_lifetime < Duration::from_micros(1)
            || policy.transfer_lifetime > Duration::from_secs(3600)
            || policy.record_lifetime < Duration::from_micros(1)
            || policy.record_lifetime > Duration::from_secs(1)
            || lane.limits().atp_bytes() < atp::receive::MAX_REPLY_BYTES
        {
            return Err(Error::Limits);
        }
        cx.checkpoint().map_err(|_| Error::Cancelled)?;
        let clock = cx.timer_driver().ok_or(Error::Clock)?;
        if let Some(scope) = &source_scope {
            scope.check_lane(&lane)?;
            scope.check(clock.now().as_nanos() / 1000)?;
        }
        Ok(Self {
            lane,
            connection: q.binding(),
            cx,
            clock,
            policy,
            source_scope,
            next: 1,
            flight: flight::Flight::default(),
            batch: None,
            transfer: None,
            sync_preflight: None,
            closed: false,
            paused: false,
        })
    }
    /// The containing session must reserve this route for this owner, including
    /// while a transfer is pending or its result has not yet been collected.
    pub fn owns_inbound(&self, route: quic::Route) -> bool {
        self.lane.owns_inbound(route)
    }
    pub fn stage(&self) -> Stage {
        self.transfer.as_ref().map_or(
            if self
                .batch
                .as_ref()
                .is_some_and(batch::Batch::report_complete)
            {
                Stage::Finished
            } else if self.closed {
                Stage::Closed
            } else if self.batch.is_some() {
                Stage::Queued
            } else {
                Stage::Idle
            },
            |t| t.stage,
        )
    }
    pub fn progress(&self) -> Option<Progress> {
        self.transfer.as_ref().map(|t| Progress {
            id: t.id,
            queued_bytes: t.queued,
            total_bytes: t.total,
        })
    }
    pub fn result(&self) -> Option<Receipt> {
        self.transfer.as_ref().and_then(|t| t.result)
    }
    pub fn cleanup_finished(&self) -> bool {
        self.batch
            .as_ref()
            .is_none_or(batch::Batch::no_pending_sources)
            && self.transfer.as_ref().is_none_or(|t| t.source.finished())
    }
    /// Join only an already-finished original source thread. This never blocks
    /// on a kernel read, clears a publication receipt, or needs a live session.
    /// A panic is a retained cleanup failure, not a fabricated successful drain.
    pub fn try_finish_cleanup(&mut self) -> Option<Result<(), Error>> {
        self.settle_batch();
        if self.batch.as_ref().is_some_and(|b| !b.no_pending_sources()) {
            return None;
        }
        let Some(t) = &mut self.transfer else {
            return Some(Ok(()));
        };
        if t.cleanup.is_none() {
            t.cleanup = t.source.reap();
        }
        t.cleanup
    }
    /// File is a locally approved descriptor, not a wire path. The name is only
    /// the portable destination basename. Preparation is bounded and asynchronous.
    pub fn begin(&mut self, q: &QuicRecords, file: File, name: &str) -> Result<u64, Error> {
        self.identity(q)?;
        if self.closed {
            return Err(Error::Closed);
        }
        if self.batch.is_some() {
            return Err(Error::Busy);
        }
        self.begin_until(q, file, name, None)
    }
    /// Send an explicitly selected directory descriptor as one atomic, portable
    /// ATP tree. No data is sent until the recipient accepts the directory profile.
    pub fn begin_directory(
        &mut self,
        q: &QuicRecords,
        directory: File,
        name: &str,
    ) -> Result<u64, Error> {
        self.identity(q)?;
        if self.closed {
            return Err(Error::Closed);
        }
        if self.batch.is_some() {
            return Err(Error::Busy);
        }
        self.begin_selected(q, directory, name, None, true, None)
    }
    fn begin_until(
        &mut self,
        q: &QuicRecords,
        file: File,
        name: &str,
        until: Option<u64>,
    ) -> Result<u64, Error> {
        self.begin_selected(q, file, name, until, false, None)
    }
    fn begin_selected(
        &mut self,
        q: &QuicRecords,
        file: File,
        name: &str,
        until: Option<u64>,
        directory: bool,
        expected_bytes: Option<u64>,
    ) -> Result<u64, Error> {
        self.identity(q)?;
        if self.closed {
            return Err(Error::Closed);
        }
        self.lane.check(q).map_err(Error::Transport)?;
        if self.transfer.is_some() {
            return Err(Error::Busy);
        }
        if name.len() > 255
            || name.starts_with(".fr-part-")
            || validate_portable_path_component(name).is_err()
        {
            return Err(Error::Name);
        }
        self.cx.checkpoint().map_err(|_| Error::Cancelled)?;
        let now = self.now();
        let deadline = now
            .checked_add(micros(self.policy.transfer_lifetime)?)
            .ok_or(Error::Clock)?;
        let deadline = until.map_or(deadline, |until| until.min(deadline));
        if now >= deadline {
            return Err(Error::Expired);
        }
        let next = self.next.checked_add(1).ok_or(Error::Limits)?;
        let scope = self.batch.as_ref().and_then(batch::Batch::source_scope);
        if let Some(scope) = &scope {
            scope.check(now)?;
        }
        if let Some(scope) = &self.source_scope {
            scope.check(now)?;
        }
        let source = if expected_bytes.is_some() || scope.is_some() || self.source_scope.is_some() {
            Source::spawn_selected(
                self.cx.clone(),
                source::SelectedSource {
                    file,
                    name: name.into(),
                    directory,
                    expected_bytes,
                },
                self.policy,
                deadline,
                scope,
                self.source_scope.clone(),
            )?
        } else if directory {
            Source::spawn_directory(self.cx.clone(), file, name.into(), self.policy, deadline)?
        } else {
            Source::spawn(self.cx.clone(), file, name.into(), self.policy, deadline)?
        };
        let id = self.next;
        self.next = next;
        self.transfer = Some(Transfer {
            id,
            source,
            stage: Stage::Preparing,
            deadline,
            total: None,
            profile: if directory {
                files::ATP_PORTABLE_DIRECTORY_FULL
            } else {
                files::ATP_PORTABLE_FULL
            },
            entries: Vec::new(),
            root: String::new(),
            queued: 0,
            rate: self.policy.bytes_per_second,
            chunk: 0,
            tokens: 0,
            token_time: now,
            ready: None,
            packet: None,
            completion_admitted: false,
            result: None,
            cleanup: None,
            #[cfg(unix)]
            expected_source: None,
        });
        Ok(id)
    }
    /// Collection never blocks on cleanup and releases this slot only after the
    /// original source has joined successfully. Failed cleanup keeps both the
    /// receipt and failure inspectable through `result`/`try_finish_cleanup`;
    /// it cannot reopen the sender or become a fabricated successful cleanup.
    /// A completed publication is never cancelled retroactively.
    pub fn take_result(&mut self) -> Option<Receipt> {
        if self.batch.is_some() {
            return None;
        }
        let t = self.transfer.as_mut()?;
        let result = t.result?;
        if !t.source.finished() {
            return None;
        }
        if t.cleanup.is_none() {
            t.cleanup = t.source.reap();
        }
        if t.cleanup != Some(Ok(())) {
            return None;
        }
        self.transfer = None;
        Some(result)
    }
    /// Fence source work without touching transport or losing an actual receipt.
    /// Closing sessions use this before their separate control drain/reset path.
    pub fn stop(&mut self) {
        self.fail(Error::Cancelled);
        self.settle_batch();
    }
    /// Fence the original source, then request this exact lane's retirement.
    /// Safe inside the parent's I/O authorization callback: no connection is
    /// borrowed and no replacement source, permission or deadline is created.
    /// Retained/uncertain native payload still fences the parent. Once custody
    /// returns, finish with `cancel` and collect the original cleanup/receipts.
    pub fn request_cancel(&mut self) {
        self.stop();
        self.lane.request_retirement();
    }
    /// Local file-only cancellation is out of band from bulk queue capacity.
    /// The caller can keep servicing the original desktop connection normally.
    pub fn cancel(&mut self, q: &mut QuicRecords) -> Result<(), Error> {
        let cx = self.cx.clone();
        self.cancel_on(q, &cx)
    }
    /// [`Self::cancel`] after an input fence cancelled this sender's own
    /// context: retire the lane on the caller's independent cleanup context.
    /// The native stream reset refuses a cancelled context, and a failed lane
    /// retirement closes the whole connection, so on the session's context a
    /// file-lane stop would take the closing exchange's socket with it.
    pub fn cancel_on(&mut self, q: &mut QuicRecords, cleanup: &Cx) -> Result<(), Error> {
        self.identity(q)?;
        self.stop();
        self.retire_on(q, cleanup)
    }
    pub fn service(
        &mut self,
        q: &mut QuicRecords,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Stage, Error> {
        self.identity(q)?;
        // Folder jobs retain the first prepared source while their unchanged
        // Transferring announcement drains. Ordinary service would admit an
        // offer too early or mistake that job record for an ATP flight.
        if self.sync_preflight.is_some() {
            return Err(Error::Busy);
        }
        let source_scope = self.source_scope.clone();
        let clock = self.clock.clone();
        // The caller can observe a local revoke or spend time inside its own
        // check. Recheck our immutable source owner AFTER that callback, at a
        // fresh sample, for every transport admission as well as the turn.
        let mut authorized = || {
            authorize()
                && source_scope
                    .as_ref()
                    .is_none_or(|scope| scope.check(clock.now().as_nanos() / 1000).is_ok())
        };
        if self.batch.is_some() {
            return self.service_batch(q, &mut authorized);
        }
        self.service_one(q, &mut authorized)
    }
    fn service_one(
        &mut self,
        q: &mut QuicRecords,
        authorize: &mut impl FnMut() -> bool,
    ) -> Result<Stage, Error> {
        if self.closed {
            return Ok(self.stage());
        }
        let result = self.turn(q, authorize);
        if let Err(error) = result {
            self.fail(error);
            let _ = self.retire(q);
            return Err(error);
        }
        Ok(self.stage())
    }
    // Keep receipt processing, expiry, drain and new admission in one ordered turn.
    #[allow(clippy::too_many_lines)]
    fn turn(
        &mut self,
        q: &mut QuicRecords,
        authorize: &mut impl FnMut() -> bool,
    ) -> Result<(), Error> {
        self.cx.checkpoint().map_err(|_| Error::Cancelled)?;
        self.lane.check(q).map_err(Error::Transport)?;
        if let Some(scope) = &self.source_scope {
            scope.check(self.now())?;
        }
        // A paused turn may have neither inbound traffic nor an outbound send.
        // It must still observe revocation instead of retaining a dead source.
        if !authorize() {
            return Err(Error::Cancelled);
        }
        let now = self.now();
        let expired = self
            .transfer
            .as_ref()
            .is_some_and(|t| t.result.is_none() && now >= t.deadline);
        let limits = self.lane.limits();
        let incoming = self.lane.incoming();
        let current = &mut self.transfer;
        let mut refusal = None;
        self.lane
            .dispatch(q, &self.cx, &mut *authorize, |bytes| {
                let result = current
                    .as_mut()
                    .ok_or(Error::Protocol)
                    .and_then(|t| t.reply(bytes, incoming, limits, now));
                if let Err(error) = result {
                    refusal = Some(error);
                }
                Ok(quic::Disposition::Consumed)
            })
            .map_err(Error::Transport)?;
        if let Some(error) = refusal {
            return Err(error);
        }
        // The original receive lane may already own a terminal publication
        // proof when this turn misses its transfer deadline. Reconcile that
        // evidence first, but expiry still retires the lane and stops the batch.
        // `reply` cannot accept nonterminal progress after the same deadline,
        // and nothing below may prepare, read or send expired source work.
        if expired {
            return Err(Error::Expired);
        }
        // Reconcile the original lane's fully ACKed prefix before inspecting
        // old permits. The rest retains its exact byte charge and deadline;
        // later unacknowledged records cannot keep an already delivered record
        // alive until its former deadline spuriously cancels the transfer.
        let retained = self
            .lane
            .retained_send_records(q)
            .map_err(Error::Transport)?;
        if !self.flight.reconcile(retained) {
            return Err(Error::Protocol);
        }
        // A real terminal receipt remains evidence even if a final ACK is late.
        // All retained work keeps EVERY admitted record's original expiry.
        if self.flight.expired(now) && self.transfer.as_ref().is_none_or(|t| t.result.is_none()) {
            return Err(Error::Expired);
        }
        let Some(t) = self.transfer.as_mut() else {
            return Ok(());
        };
        if let Some(receipt) = t.result {
            t.source.stop();
            if !matches!(
                receipt.outcome,
                Outcome::HostPublished { .. } | Outcome::ControllerPublished { .. }
            ) {
                self.retire(q)?;
            }
            return Ok(());
        }
        if now < t.token_time {
            return Err(Error::Clock);
        }
        t.tokens = (t.tokens + u128::from(now - t.token_time) * u128::from(t.rate))
            .min((MAX_CHUNK_BYTES as u128 + 128) * 1_000_000);
        t.token_time = now;
        // Drain admitted records and consume receipts above, but do not prepare
        // another record, admit payload/completion, or request a source read.
        if self.paused {
            return t.pause_turn(now);
        }
        t.prepare(
            self.lane.outgoing(),
            limits,
            now,
            self.policy.record_lifetime,
            self.flight.is_empty(),
        )?;
        if let Some(p) = t.packet.as_ref() {
            if now >= p.deadline {
                return Err(Error::Expired);
            }
            if !self.flight.permits(p.bytes.len()) {
                return Ok(());
            }
            match self
                .lane
                .send(q, &self.cx, &p.bytes, p.deadline, &mut *authorize)
            {
                Ok(()) => {
                    // Completion is known admitted even if a local accounting
                    // invariant ever fails. Never turn that into a retry receipt.
                    t.completion_admitted |= p.completing;
                    if !self.flight.record(p.bytes.len(), p.deadline) {
                        return Err(Error::Limits);
                    }
                    if p.cost == 0 {
                        t.stage = Stage::AwaitingAcceptance;
                    } else {
                        t.tokens -= u128::from(p.cost) * 1_000_000;
                        if p.completing {
                            t.stage = Stage::AwaitingProof;
                        } else {
                            t.queued += p.cost - 128;
                        }
                    }
                    t.packet = None;
                }
                Err(quic::Error::Backpressure) => return Ok(()),
                Err(error) => return Err(Error::Transport(error)),
            }
        }
        if t.stage == Stage::Streaming
            && self.flight.permits(limits.record_bytes())
            && t.ready.is_none()
            && t.packet.is_none()
            && !t.source.pending()
        {
            t.source.request(t.chunk)?;
        }
        Ok(())
    }
    fn fail(&mut self, error: Error) {
        self.sync_preflight = None;
        if let Some(scope) = &self.source_scope {
            scope.stop();
        }
        if let Some(batch) = &mut self.batch {
            batch.stop(batch::Stop::Local(error));
        }
        self.closed = true;
        if let Some(t) = self.transfer.as_mut() {
            t.source.stop();
            t.ready = None;
            t.packet = None;
            if t.result.is_none() {
                t.result = Some(Receipt {
                    id: t.id,
                    outcome: if t.completion_admitted {
                        Outcome::PublicationUnknown
                    } else {
                        Outcome::InterruptedBeforePublication(error)
                    },
                });
            }
            t.stage = Stage::Finished;
        }
    }
    fn retire(&mut self, q: &mut QuicRecords) -> Result<(), Error> {
        let cx = self.cx.clone();
        self.retire_on(q, &cx)
    }
    fn retire_on(&mut self, q: &mut QuicRecords, cx: &Cx) -> Result<(), Error> {
        self.closed = true;
        if q.is_closed() {
            return Ok(());
        }
        self.lane.retire(q, cx).map_err(Error::Transport)
    }
    fn identity(&self, q: &QuicRecords) -> Result<(), Error> {
        if q.is_bound_to(&self.connection) {
            Ok(())
        } else {
            Err(Error::WrongConnection)
        }
    }
    fn now(&self) -> u64 {
        self.clock.now().as_nanos() / 1000
    }
}
impl Drop for Sender<'_> {
    fn drop(&mut self) {
        if let Some(scope) = &self.source_scope {
            scope.stop();
        }
        if let Some(t) = &self.transfer {
            t.source.stop();
        }
    }
}
fn micros(d: Duration) -> Result<u64, Error> {
    u64::try_from(d.as_micros()).map_err(|_| Error::Limits)
}
#[allow(clippy::too_many_arguments)]
fn packet(
    id: u64,
    body: Body<'_>,
    context: files::Context,
    limits: files::Limits,
    now: u64,
    until: u64,
    lifetime: Duration,
    cost: u64,
    completing: bool,
) -> Result<Packet, Error> {
    let mut bytes = vec![0; limits.record_bytes()];
    let n =
        files::encode(Message { id, body }, context, limits, &mut bytes).map_err(Error::Wire)?;
    bytes.truncate(n);
    Ok(Packet {
        bytes,
        deadline: now
            .checked_add(micros(lifetime)?)
            .ok_or(Error::Clock)?
            .min(until),
        cost,
        completing,
    })
}
impl Transfer {
    fn prepared(&mut self, manifest: &TransferManifest) -> Result<(), Error> {
        #[cfg(unix)]
        if let Some(expected) = &self.expected_source
            && !expected.matches(manifest)
        {
            return Err(Error::SourceChanged);
        }
        if self.stage != Stage::Preparing
            || manifest.is_directory != (self.profile == files::ATP_PORTABLE_DIRECTORY_FULL)
        {
            return Err(Error::Protocol);
        }
        // Existing file-only trees retain profile 2 byte for byte. Empty
        // directory leaves need ATP's metadata commitment and explicit peer
        // acceptance of profile 3; never silently drop them for an old peer.
        if manifest.entries.iter().any(|entry| {
            entry
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata.file_kind == FileKind::Directory)
        }) {
            self.profile = files::ATP_PORTABLE_DIRECTORY_ENTRIES;
        }
        self.entries = manifest.entries.iter().map(|e| (e.size, 0)).collect();
        self.total = Some(manifest.total_bytes);
        self.root.clone_from(&manifest.merkle_root_hex);
        Ok(())
    }
    fn prepare(
        &mut self,
        context: files::Context,
        limits: files::Limits,
        now: u64,
        lifetime: Duration,
        drained: bool,
    ) -> Result<(), Error> {
        if self.ready.is_none() && self.packet.is_none() {
            self.ready = self.source.poll()?;
        }
        if let Some(Event::Prepared(_)) = self.ready {
            let Some(Event::Prepared(manifest)) = self.ready.take() else {
                unreachable!()
            };
            self.prepared(&manifest)?;
            let payload = serde_json::to_vec(&manifest).map_err(|_| Error::Protocol)?;
            if payload.len() > atp::receive::MAX_MANIFEST_BYTES {
                return Err(Error::Limits);
            }
            let frame = Frame::new(ProtocolVersion::CURRENT, FrameType::ObjectManifest, payload)
                .and_then(|f| f.to_wire_bytes())
                .map_err(|_| Error::Protocol)?;
            self.packet = Some(packet(
                self.id,
                Body::Offer {
                    profile: self.profile,
                    atp: &frame,
                },
                context,
                limits,
                now,
                self.deadline,
                lifetime,
                0,
                false,
            )?);
        }
        if self.packet.is_none() && self.stage == Stage::Streaming {
            let cost = match &self.ready {
                Some(Event::Chunk { bytes, .. }) => bytes.len() as u64 + 128,
                // Keep the original commit discipline: all admitted content
                // must drain before a completion record gets its own deadline.
                Some(Event::End) if drained => 128,
                _ => 0,
            };
            if cost != 0 && self.tokens >= u128::from(cost) * 1_000_000 {
                let event = self.ready.take().ok_or(Error::Protocol)?;
                let (frame, completing) = match event {
                    Event::Chunk {
                        index,
                        offset,
                        bytes,
                    } => {
                        let entry = self
                            .entries
                            .get_mut(index as usize)
                            .ok_or(Error::Protocol)?;
                        let end = offset
                            .checked_add(bytes.len() as u64)
                            .ok_or(Error::Limits)?;
                        if offset != entry.1 || end > entry.0 || bytes.len() > self.chunk {
                            return Err(Error::Protocol);
                        }
                        entry.1 = end;
                        (
                            atp::encode_entry_data(index, offset, &bytes)
                                .map_err(|_| Error::Protocol)?,
                            false,
                        )
                    }
                    Event::End => {
                        if self.total != Some(self.queued)
                            || self.entries.iter().any(|(size, sent)| size != sent)
                        {
                            return Err(Error::SourceChanged);
                        }
                        (atp::encode_complete().map_err(|_| Error::Protocol)?, true)
                    }
                    Event::Prepared(_) => return Err(Error::Protocol),
                };
                self.packet = Some(packet(
                    self.id,
                    Body::Chunk { atp: &frame },
                    context,
                    limits,
                    now,
                    self.deadline,
                    lifetime,
                    cost,
                    completing,
                )?);
            }
        }
        Ok(())
    }

    fn reply(
        &mut self,
        bytes: &[u8],
        context: files::Context,
        limits: files::Limits,
        now: u64,
    ) -> Result<(), Error> {
        let message = files::decode(bytes, context, limits).map_err(Error::Wire)?;
        if message.id != self.id || self.result.is_some() {
            return Err(Error::Protocol);
        }
        if now >= self.deadline && !matches!(message.body, Body::Complete { .. }) {
            return Err(Error::Expired);
        }
        match message.body {
            Body::Accept {
                profile,
                size,
                bytes_per_second,
                chunk_bytes,
                atp,
                ..
            } => {
                if self.stage != Stage::AwaitingAcceptance
                    || self.total != Some(size)
                    || profile != self.profile
                {
                    return Err(Error::Protocol);
                }
                let frame = frame(atp, FrameType::ObjectRequest)?;
                let v: serde_json::Value =
                    serde_json::from_slice(&frame.payload).map_err(|_| Error::Protocol)?;
                if v["mode"] != "full_object"
                    || v["sender_merkle_root_hex"] != self.root
                    || v["missing_bytes"].as_u64() != Some(size)
                    || v["shared_chunks"].as_u64() != Some(0)
                    || v["stale_chunks"].as_u64() != Some(0)
                    || !v["missing_chunks"].as_array().is_some_and(Vec::is_empty)
                {
                    return Err(Error::Protocol);
                }
                self.rate = self.rate.min(bytes_per_second);
                self.chunk = (chunk_bytes as usize).min(MAX_CHUNK_BYTES);
                self.tokens = 0;
                self.token_time = now;
                self.stage = Stage::Streaming;
            }
            Body::Complete {
                disposition,
                reason,
                published_bytes,
                atp,
            } => {
                if self.stage == Stage::Preparing {
                    return Err(Error::Protocol);
                }
                let outcome = match disposition {
                    Disposition::Refused => Outcome::refused(context.direction, reason),
                    Disposition::UnknownEffect => Outcome::PublicationUnknown,
                    Disposition::PublishedDurable | Disposition::PublishedDurabilityUnknown => {
                        if self.stage != Stage::AwaitingProof || self.total != Some(published_bytes)
                        {
                            return Err(Error::Protocol);
                        }
                        let frame = frame(atp, FrameType::Proof)?;
                        let p: ReceiveReceipt =
                            serde_json::from_slice(&frame.payload).map_err(|_| Error::Protocol)?;
                        if !p.committed
                            || !p.sha_ok
                            || !p.merkle_ok
                            || p.bytes_received != published_bytes
                            || p.files as usize != self.entries.len()
                            || p.reason.is_some()
                            || !p.committed_paths.is_empty()
                            || p.symbols_accepted != 0
                            || p.feedback_rounds != 0
                            || p.decode_count != 0
                            || p.decode_micros != 0
                        {
                            return Err(Error::Protocol);
                        }
                        Outcome::published(
                            context.direction,
                            published_bytes,
                            if disposition == Disposition::PublishedDurable {
                                Publication::Durable
                            } else {
                                Publication::DurabilityUnknown
                            },
                        )
                    }
                };
                self.result = Some(Receipt {
                    id: self.id,
                    outcome,
                });
                self.stage = Stage::Finished;
            }
            Body::Cancel(_) => return Err(Error::Cancelled),
            _ => return Err(Error::Protocol),
        }
        Ok(())
    }
}
fn frame(bytes: &[u8], kind: FrameType) -> Result<Frame, Error> {
    if bytes.len() > atp::receive::MAX_REPLY_BYTES {
        return Err(Error::Protocol);
    }
    let mut buffer = BytesMut::from(bytes);
    let frame = AtpFrameCodec::with_max_frame_size(atp::receive::MAX_REPLY_BYTES as u64)
        .decode(&mut buffer)
        .map_err(|_| Error::Protocol)?
        .ok_or(Error::Protocol)?;
    if !buffer.is_empty()
        || frame.frame_type() != kind
        || frame.version() != ProtocolVersion::CURRENT
        || !frame.header.extensions.is_empty()
    {
        return Err(Error::Protocol);
    }
    Ok(frame)
}
