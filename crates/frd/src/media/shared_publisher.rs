//! One OS-share-session source, bounded independently revocable subscribers.
//! Transports and renewal remain with their original connection tasks. Handles
//! perform only bounded synchronous work; no policy mutex crosses native IPC.
use super::{
    CaptureSource, Error as MediaError, ObservationControl, SharedCaptureUpdate, Subscription,
    decoder_startup,
};
use crate::{
    media_egress::Lane,
    media_quic::{self, NegotiatedMedia, QuicEgress},
    worker,
};
use asupersync::{cx::Cx, process::ExitStatus};
use fr_media::delivery::{BudgetUsage, MediaEpoch, SharedFramePool};
use fr_transport::quic::{ConnectionBinding, QuicRecords, Route};
use fr_wire::decoder::Binding;
use std::{
    future::{Future, poll_fn},
    pin::pin,
    sync::{Arc, Mutex, Weak},
    task::Poll,
};

pub const MAX_SUBSCRIBERS: usize = 8;
const BOOTSTRAP_US: u64 = 2_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Media(MediaError),
    Transport(media_quic::Error),
    Startup(decoder_startup::Error),
    Closed,
    Full,
    NoSubscribers,
    SlowSubscriber,
    WrongSource,
    ForeignConnection,
    InvalidBudget,
    Poisoned,
    JoinExpired,
    Recovery(crate::media_quic::replacement::Error),
    RecoveryExpired,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

struct Entry {
    connection: ConnectionBinding,
    media: Option<NegotiatedMedia>,
    view: Binding,
    recovery: Option<recovery::Recovering>,
    /// This sender found its own reference chain broken and awaits the
    /// viewer's bound recovery request.
    local_failure: Option<recovery::LocalFailure>,
    control: ObservationControl,
    sender: QuicEgress,
    failure: Option<Error>,
    join: Option<join::PendingJoin>,
    starting: Option<pending::Starting>,
    cursor: cursor::EntryCursor,
    /// Present only in effect when this viewer selected audio-down.
    audio: audio::EntryAudio,
    /// Actual video enqueue evidence, never a delivery/capacity estimate.
    send_sample: Option<adaptive::SendSample>,
    /// Exact-view receiver evidence copied by the original session owner.
    receiver_sample: adaptive::ReceiverSample,
    /// Ends this viewer's network wait when a picture is published for it.
    doorbell: Option<fr_transport::quic::Doorbell>,
    /// Whether this viewer's path holds a queue, sampled each service turn.
    path: path_queue::PathQueue,
}
impl Entry {
    fn close(&mut self, error: Error) {
        // Fence the exact subscriber BEFORE dropping its retained media. This
        // never revokes the OS source or another remote session's authority.
        if matches!(error, Error::Media(error) if error.is_geometry_changed()) {
            let _ = self.control.note_geometry_changed();
        }
        self.control.revoke();
        // Fence audio with the viewer: nothing queued may follow departure.
        self.audio.close();
        if let Some(mut starting) = self.starting.take() {
            starting.host.close();
        }
        self.sender.close();
        self.recovery = None;
        self.local_failure = None;
        self.media = None;
        self.join = None;
        self.receiver_sample = adaptive::ReceiverSample::Unknown;
        self.failure.get_or_insert(error);
    }
}
struct Members {
    entries: [Option<Entry>; MAX_SUBSCRIBERS],
    owner: ObservationControl,
    anchor: Option<Binding>,
    registry_owner: Option<Weak<()>>,
    configuration: fr_media::worker::Configuration,
    selected_catalog: Option<fr_wire::display::Catalog>,
    started: bool,
    closed: bool,
    until: u64,
    last: u64,
    /// The source's bounded serial→wire-ID map and latest cursor target.
    cursor: fr_media::cursor::HostCursor,
    /// The share's ONE bounded playback-audio packet ring (count and bytes).
    audio: fr_media::audio_delivery::AudioRing,
    /// Current fixed-size state copied only from the original adaptive source.
    quality: Option<super::quality_decision::Point>,
    /// Advances whenever a viewer's connection task admits records to its
    /// transport, which may return the source's capture credit.
    credit_epoch: u64,
    /// The source service, while it waits for that after a turn without credit.
    credit_waiter: Option<std::task::Waker>,
}
impl Members {
    /// Fanout happens only after native effects have been recorded by the source.
    fn publish_capture(
        &mut self,
        update: &SharedCaptureUpdate,
        mut refused: usize,
    ) -> CaptureReport {
        let mut delivered = 0;
        for entry in self
            .entries
            .iter_mut()
            .flatten()
            .filter(|e| e.failure.is_none())
        {
            match entry.publish(update) {
                Ok(true) => {
                    delivered += 1;
                    // Its connection task sends the picture on its next turn;
                    // end the current turn's wait so that turn comes now.
                    if let Some(doorbell) = &entry.doorbell {
                        doorbell.ring();
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    entry.close(error);
                    refused += 1;
                }
            }
        }
        self.stop_if_empty();
        CaptureReport {
            frame: update.frame().as_raw(),
            unchanged: update.is_unchanged(),
            skipped: update.is_skipped(),
            delivered,
            refused,
        }
    }
    fn selected_view(&self, view: Binding) -> bool {
        self.selected_catalog.is_none_or(|catalog| {
            catalog.displays().first().is_some_and(|display| {
                display.handle == view.display
                    && display.geometry == view.geometry
                    && self.configuration.generation == view.configuration
            })
        })
    }
    fn active(&self) -> usize {
        self.entries
            .iter()
            .flatten()
            .filter(|e| e.failure.is_none() && (e.join.is_none() || e.recovery.is_some()))
            .count()
    }
    fn stop_if_empty(&mut self) {
        if self.started && self.active() == 0 {
            // Queued late joins never keep a source alive after its original
            // cohort leaves. Initial admit_pending members retain their existing
            // startup lifetime. Fence late joins and release bootstrap aliases;
            // the original child still requires Publisher::reap.
            self.close(Error::Closed);
        }
    }
    fn close(&mut self, error: Error) {
        // A selected source records native geometry failure before its guard
        // cancels it. Preserve that evidence even when cancellation is observed
        // first by a subscriber or a dropping capture future.
        let error = if self.owner.end_reason()
            == Some(crate::input_watchdog::StopReason::GeometryChanged)
        {
            Error::Media(MediaError::Worker(worker::Error::WorkerRefused(
                fr_media::worker::Error::GeometryChanged,
            )))
        } else if matches!(error, Error::Media(error) if error.is_geometry_changed()) {
            // Only the source's recorded first cause authorizes this label
            // for its subscribers, even before an earlier stop is fenced.
            Error::Closed
        } else {
            error
        };
        for entry in self.entries.iter_mut().flatten() {
            entry.close(error);
        }
        self.closed = true;
        self.owner.revoke();
    }
    fn tick(&mut self) -> Result<(), Error> {
        if self.closed {
            return Err(Error::Closed);
        }
        let now = match self.owner.check() {
            Ok(now) => now.as_micros(),
            Err(error) => {
                self.close(Error::Media(error));
                return Err(Error::Media(error));
            }
        };
        if now < self.last || (!self.started && now >= self.until) {
            self.close(Error::Closed);
            return Err(Error::Closed);
        }
        self.last = now;
        for entry in self
            .entries
            .iter_mut()
            .flatten()
            .filter(|e| e.failure.is_none())
        {
            if let Err(error) = entry.tick(now) {
                entry.close(error);
            }
        }
        self.stop_if_empty();
        if self.closed {
            Err(Error::Closed)
        } else {
            Ok(())
        }
    }
}

/// A bounded OS-share-session publication lifetime. `owner` must be the source's
/// independent observation authority, never the first viewer's authority. The
/// actual initial shared capture establishes source AND physical-pool identity.
/// No listener, permission, controller, encoder or new runtime is created here.
///
/// Admission consumes a completed handshake or retains an unstarted shared
/// handshake in its original bounded slot; late joins wait for a fresh IDR.
/// Network tasks retain their original HostSession/QuicRecords and use their
/// non-cloneable Subscriber during capture awaits. They must keep servicing
/// parent renewal/cancellation and close that parent on a subscriber error.
pub struct Publisher {
    source: CaptureSource,
    pool: SharedFramePool,
    members: Arc<Mutex<Members>>,
    /// Fixed-size controller/history allocated once, not inflated into every
    /// future that owns a shared publication. Absent for the fixed-rate path.
    adaptive: Option<Box<adaptive::CapturePacing>>,
    /// The encoder rate following the viewers' paths, without adaptive pacing.
    path_rate: Option<Box<path_rate::PathRate>>,
    served: bool,
}
impl std::fmt::Debug for Publisher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedPublisher")
            .field("physical_usage", &self.pool.usage())
            .finish_non_exhaustive()
    }
}
impl Publisher {
    pub fn new(
        source: CaptureSource,
        owner: ObservationControl,
        pool: SharedFramePool,
        bootstrap: &SharedCaptureUpdate,
    ) -> Result<Self, Error> {
        let now = owner.check().map_err(Error::Media)?.as_micros();
        bootstrap
            .check_publisher_source(&source, &pool)
            .map_err(Error::Media)?;
        if source
            .selected_control
            .as_ref()
            .is_some_and(|c| !c.same_owner(&owner))
        {
            return Err(Error::WrongSource);
        }
        let selected_catalog = if source.selected_control.is_some() {
            Some(source.selected_catalog(&owner).map_err(Error::Media)?)
        } else {
            None
        };
        let until = now.checked_add(BOOTSTRAP_US).ok_or(Error::Closed)?;
        let configuration = source.configuration;
        Ok(Self {
            source,
            pool,
            adaptive: None,
            path_rate: None,
            served: false,
            members: Arc::new(Mutex::new(Members {
                entries: core::array::from_fn(|_| None),
                owner,
                anchor: None,
                registry_owner: None,
                configuration,
                selected_catalog,
                started: false,
                closed: false,
                until,
                last: now,
                cursor: fr_media::cursor::HostCursor::new(),
                audio: fr_media::audio_delivery::AudioRing::new(),
                quality: None,
                credit_epoch: 0,
                credit_waiter: None,
            })),
        })
    }
    pub(crate) fn initial_configuration(
        &mut self,
    ) -> Result<fr_media::worker::Configuration, Error> {
        let mut members = self.members.lock().map_err(|_| Error::Poisoned)?;
        members.tick()?;
        if members.started
            || members.anchor.is_some()
            || members.entries.iter().any(Option::is_some)
        {
            return Err(Error::WrongSource);
        }
        if members.selected_catalog.is_none() {
            return Err(Error::WrongSource);
        }
        Ok(members.configuration)
    }
    /// The parent has already authorized this display and completed its native
    /// decoder handshake. Refuse copied routes, another source, shared authority,
    /// different display scope, duplicate sessions and lagging bootstrap frames.
    /// A late join needs a separately rate-admitted IDR; no implicit force occurs.
    pub fn admit(
        &mut self,
        startup: decoder_startup::Host,
        sender: QuicEgress,
        media: NegotiatedMedia,
        transport: &QuicRecords,
    ) -> Result<Subscriber, Error> {
        let mut members = self.members.lock().map_err(|_| Error::Poisoned)?;
        members.tick()?;
        let slot = members
            .entries
            .iter()
            .position(Option::is_none)
            .ok_or(Error::Full)?;
        let (control, view) = startup.finish_stream(transport).map_err(Error::Startup)?;
        if !members.selected_view(view)
            || control.same_owner(&members.owner)
            || members.owner.belongs_to_session(view.parent.remote_session)
            || same_task(&control, &members.owner)
            || members.entries.iter().flatten().any(|e| {
                e.control.same_owner(&control)
                    || same_task(&e.control, &control)
                    || e.view.parent.remote_session == view.parent.remote_session
            })
            || members.anchor.is_some_and(|a| !same_source_view(a, view))
        {
            return Err(Error::WrongSource);
        }
        sender
            .join_shared_publisher(
                transport,
                &media,
                &self.source,
                &members.owner,
                &control,
                view,
            )
            .map_err(Error::Transport)?;
        members.anchor.get_or_insert(view);
        members.started = true;
        members.entries[slot] = Some(Entry {
            connection: transport.binding(),
            media: Some(media),
            view,
            recovery: None,
            local_failure: None,
            control,
            sender,
            failure: None,
            join: None,
            starting: None,
            cursor: cursor::EntryCursor::default(),
            audio: audio::EntryAudio::default(),
            send_sample: None,
            receiver_sample: adaptive::ReceiverSample::Unknown,
            doorbell: None,
            path: path_queue::PathQueue::default(),
        });
        Ok(Subscriber {
            members: Arc::downgrade(&self.members),
            slot,
        })
    }
    /// Service expiry even with a static display. Closed subscriber slots remain
    /// bounded and reserved until their original handles drop; there is no ID reuse.
    pub fn tick(&mut self) -> Result<usize, Error> {
        let result = self
            .members
            .lock()
            .map_err(|_| Error::Poisoned)
            .and_then(|mut m| {
                m.tick()?;
                Ok(m.active())
            });
        if result.is_err() {
            self.close();
        }
        result
    }
    pub fn physical_usage(&self) -> BudgetUsage {
        self.pool.usage()
    }
    /// The demand/ring handle for this share's optional audio source. It
    /// holds no strong reference: a closed publication ends the source.
    pub fn audio_feed(&self) -> AudioFeed {
        AudioFeed::new(Arc::downgrade(&self.members))
    }
    pub fn worker_id(&self) -> Option<u32> {
        self.source.worker_id()
    }

    /// One pre-reserved native observation for the current bounded cohort.
    /// Service all Subscriber handles on their original network tasks while this
    /// future awaits. No egress borrow or mutex is retained across native work.
    ///
    /// If every recipient lacks credit, no reference is produced. When another
    /// recipient can proceed, lagging recipients are explicitly refused BEFORE
    /// capture, not silently skipped or allowed to stall healthy viewers. Final
    /// per-viewer admission still checks revocation after native completion.
    /// Dropping even an unpolled operation terminates this publication lifetime.
    pub fn capture_next(&mut self) -> impl Future<Output = Result<CaptureReport, Error>> + '_ {
        let operation = PublicationOperation {
            publisher: self,
            complete: false,
        };
        async move {
            let mut operation = operation;
            let result = operation.publisher.capture_inner(false).await;
            // A successful capture can also retire its last recipient. End
            // native ownership immediately, not on an unrelated later packet.
            let closed = operation
                .publisher
                .members
                .lock()
                .map_or(true, |m| m.closed);
            if closed {
                operation.publisher.close();
            }
            if result.is_ok()
                || matches!(
                    result,
                    Err(Error::Media(MediaError::Backpressure) | Error::NoSubscribers)
                )
            {
                operation.complete = true;
            }
            result
        }
    }
    /// `wait_for_all`: see `Members::capture_credit`.
    async fn capture_inner(&mut self, wait_for_all: bool) -> Result<CaptureReport, Error> {
        let owner = {
            let mut members = self.members.lock().map_err(|_| Error::Poisoned)?;
            members.tick()?;
            if members.active() == 0 {
                return Err(Error::NoSubscribers);
            }
            members.owner.clone()
        };
        let prepared = self
            .source
            .prepare_shared_capture(&owner, &self.pool)
            .map_err(Error::Media)?;
        let (refused, join_until) = {
            let mut members = self.members.lock().map_err(|_| Error::Poisoned)?;
            let admitted = members.capture_credit(&prepared, wait_for_all)?;
            if let Some(adaptive) = &mut self.adaptive {
                adaptive.observe_receivers(&members)?;
            }
            if let Some(rate) = &mut self.path_rate {
                rate.observe_members(&members)?;
            }
            admitted
        };
        let bitrate = if let Some(adaptive) = &mut self.adaptive {
            // Only actual pool/member credit may begin a native rate request.
            adaptive.start(owner.check().map_err(Error::Media)?.as_micros())?;
            adaptive.capture_bitrate()
        } else if let Some(rate) = &mut self.path_rate {
            Some(rate.begin()?)
        } else {
            None
        };
        // Declare the fencing guard AFTER the native future: Rust drops it
        // first on cancellation, before the existing IPC future aborts the child.
        let mut capture = pin!(async move {
            if let Some(bitrate) = bitrate {
                prepared.capture_with_bitrate(bitrate, join_until).await
            } else {
                match join_until {
                    Some(until) => prepared.capture_for_join(until).await,
                    None => prepared.capture_if_changed(false).await,
                }
            }
        });
        let mut fence = CaptureGuard {
            members: self.members.clone(),
            complete: false,
        };
        // Borrow the pinned native future rather than moving it into await. The
        // later-declared guard therefore fences members before native Drop.
        let update = poll_fn(|task| {
            let live = self
                .members
                .lock()
                .map_err(|_| Error::Poisoned)
                .and_then(|mut m| m.tick());
            if let Err(error) = live {
                return Poll::Ready(Err(error));
            }
            if let Err(error) = Self::sample_pending_capture(
                &self.members,
                self.adaptive.as_deref_mut(),
                self.path_rate.as_deref_mut(),
            ) {
                return Poll::Ready(Err(error));
            }
            capture
                .as_mut()
                .poll(task)
                .map(|result| result.map_err(Error::Media))
        })
        .await?;
        if let Some(adaptive) = &mut self.adaptive {
            // A native rate transition already happened. Subscriber expiry or
            // egress refusal below cannot retroactively undo that effect.
            adaptive.complete_update(&owner, &update)?;
        } else if let Some(rate) = &mut self.path_rate {
            rate.complete(&owner, &update)?;
        }
        let mut members = self.members.lock().map_err(|_| Error::Poisoned)?;
        members.tick()?;
        if let Some(adaptive) = &mut self.adaptive {
            adaptive.observe_receivers(&members)?;
            if let Some(observed) = update.observed_micros() {
                adaptive.finish(members.last, observed, !update.is_unchanged())?;
            } else {
                adaptive.finish_skipped(members.last)?;
            }
            members.quality = adaptive.quality_point();
        }
        let result = members.publish_capture(&update, refused);
        drop(update);
        fence.complete = true;
        Ok(result)
    }

    /// Sample only the members/controllers while the original capture future
    /// retains its separate mutable source borrow. The caller ticks expiry
    /// first, then performs this sampling before polling native work.
    fn sample_pending_capture(
        members: &Mutex<Members>,
        adaptive: Option<&mut adaptive::CapturePacing>,
        path_rate: Option<&mut path_rate::PathRate>,
    ) -> Result<(), Error> {
        if let Some(adaptive) = adaptive {
            let mut members = members.lock().map_err(|_| Error::Poisoned)?;
            adaptive.observe_receivers(&members)?;
            let peers = members.peer_evidence(
                members.last,
                adaptive.interval_us(),
                adaptive.receiver_rescue(),
            );
            adaptive.sample(members.last, false, peers)?;
            members.quality = adaptive.quality_point();
        } else if let Some(rate) = path_rate {
            let members = members.lock().map_err(|_| Error::Poisoned)?;
            rate.observe_members(&members)?;
        }
        Ok(())
    }

    pub fn close(&mut self) {
        self.members
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .close(Error::Closed);
        self.source.worker.abort();
    }
    /// The original child remains collectable after last-subscriber departure,
    /// cancellation or source failure. Released parent bytes do not prove exit.
    pub async fn reap(
        &mut self,
        cleanup: &Cx,
        deadline: worker::Deadline,
    ) -> Result<ExitStatus, worker::Error> {
        self.close();
        self.source.worker.reap(cleanup, deadline).await
    }
}
impl Drop for Publisher {
    fn drop(&mut self) {
        self.close();
    }
}
struct PublicationOperation<'a> {
    publisher: &'a mut Publisher,
    complete: bool,
}
impl Drop for PublicationOperation<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.publisher.close();
        }
    }
}
struct CaptureGuard {
    members: Arc<Mutex<Members>>,
    complete: bool,
}
impl Drop for CaptureGuard {
    fn drop(&mut self) {
        if !self.complete {
            self.members
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .close(Error::Closed);
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureReport {
    /// Last actually encoded reference; a skipped candidate is never a frame.
    pub frame: u64,
    pub unchanged: bool,
    pub skipped: bool,
    pub delivered: usize,
    pub refused: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendReport {
    pub accepted: usize,
    pub pending: bool,
}

/// Unique membership in one source's bounded cohort, NOT a connection or input
/// grant. Cannot retain a dropped publisher, migrate to equal numeric routes,
/// or be cloned to duplicate sends. Drop removes only this viewer's state.
pub struct Subscriber {
    members: Weak<Mutex<Members>>,
    slot: usize,
}
impl std::fmt::Debug for Subscriber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedSubscriber([original owner])")
    }
}
impl Subscriber {
    fn with_entry<T>(
        &mut self,
        transport: &QuicRecords,
        use_entry: impl FnOnce(&mut Entry) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let shared = self.members.upgrade().ok_or(Error::Closed)?;
        let mut members = shared.lock().map_err(|_| Error::Poisoned)?;
        let entry = members.entries[self.slot].as_ref().ok_or(Error::Closed)?;
        if !transport.is_bound_to(&entry.connection) {
            return Err(Error::ForeignConnection);
        }
        if let Some(error) = entry.failure {
            return Err(error);
        }
        members.tick()?;
        let entry = members.entries[self.slot].as_mut().ok_or(Error::Closed)?;
        if let Some(error) = entry.failure {
            return Err(error);
        }
        let result = entry.check_media(transport).and_then(|()| use_entry(entry));
        if let Err(error) = result {
            entry.close(error);
        }
        members.stop_if_empty();
        result
    }
    /// Bounded admission of actual packets on the original transport. A pending
    /// packet is retained unchanged, and another connection can run immediately.
    /// Configuration counts against the same send budget as media. This does
    /// not drive UDP, renew observation, execute a decoder or grant input.
    #[allow(clippy::too_many_lines)]
    pub fn service(
        &mut self,
        cx: &Cx,
        transport: &mut QuicRecords,
        maximum_records: usize,
    ) -> Result<SendReport, Error> {
        if !(1..=64).contains(&maximum_records) {
            return Err(Error::InvalidBudget);
        }
        // Identity preflight borrows transport only momentarily; no caller
        // callback executes inside the group mutex.
        let shared = self.members.upgrade().ok_or(Error::Closed)?;
        let mut members = shared.lock().map_err(|_| Error::Poisoned)?;
        let entry = members.entries[self.slot].as_ref().ok_or(Error::Closed)?;
        if !transport.is_bound_to(&entry.connection) {
            return Err(Error::ForeignConnection);
        }
        if let Some(error) = entry.failure {
            return Err(error);
        }
        members.tick()?;
        let owner = members.owner.clone();
        let now = members.last;
        let Members {
            entries,
            cursor: host_cursor,
            audio: audio_ring,
            ..
        } = &mut *members;
        let entry = entries[self.slot].as_mut().ok_or(Error::Closed)?;
        if let Some(error) = entry.failure {
            return Err(error);
        }
        entry.path.observe(transport.path_load(), now);
        let result = (|| {
            entry.check_media(transport)?;
            let mut report = SendReport {
                accepted: 0,
                pending: false,
            };
            if entry.fenced() {
                entry.notify_local_failure(cx, transport)?;
                report.pending = true;
                entry.service_audio(cx, transport, audio_ring, &owner, &mut report)?;
                return Ok(report);
            }
            entry.service_startup(transport, &owner, &mut report)?;
            if !entry.service_join(transport, &owner, &mut report)? {
                report.pending = true;
                entry.service_audio(cx, transport, audio_ring, &owner, &mut report)?;
                return Ok(report);
            }
            for _ in report.accepted..maximum_records {
                if entry.starting.as_ref().is_some_and(|s| !s.seeded) {
                    break;
                }
                let first = entry.starting.as_ref().map(|s| s.first);
                let mut sent =
                    entry
                        .sender
                        .transmit_startup_authorized(cx, transport, first, || {
                            owner.check().is_ok()
                        });
                if sent == Ok(crate::media_egress::Progress::Idle) && entry.starting.is_none() {
                    sent = entry
                        .sender
                        .transmit_authorized(cx, transport, Lane::Repair, || owner.check().is_ok());
                }
                let progress = match sent {
                    Ok(progress) => progress,
                    Err(error) => {
                        // This sender's own broken chain: say so now, on the
                        // same turn, and wait for the viewer's request.
                        entry.absorb(Error::Transport(error))?;
                        entry.notify_local_failure(cx, transport)?;
                        report.pending = true;
                        entry.service_audio(cx, transport, audio_ring, &owner, &mut report)?;
                        return Ok(report);
                    }
                };
                entry.note_video_send(&progress, &owner)?;
                match progress {
                    crate::media_egress::Progress::Accepted(_) => report.accepted += 1,
                    crate::media_egress::Progress::Pending(_) => {
                        report.pending = true;
                        break;
                    }
                    crate::media_egress::Progress::Idle => break,
                }
            }
            // Bounded: at most one reliable shape and one position datagram.
            entry.service_cursor(cx, transport, host_cursor, &owner, &mut report)?;
            // Bounded: at most a few audio records; never a video failure.
            entry.service_audio(cx, transport, audio_ring, &owner, &mut report)?;
            Ok(report)
        })();
        if let Err(error) = result {
            entry.close(error);
        }
        if let Err(error) = owner.check() {
            members.close(Error::Media(error));
        }
        members.stop_if_empty();
        let waiter = if result.as_ref().is_ok_and(|report| report.accepted > 0) {
            members.credit_epoch = members.credit_epoch.wrapping_add(1);
            members.credit_waiter.take()
        } else {
            None
        };
        drop(members);
        if let Some(waker) = waiter {
            waker.wake();
        }
        result
    }
    /// One record on this viewer's audio-down reply lane (`AudioConfigured`
    /// or the viewer's `AudioStop`). `None`: not an audio record of this
    /// subscriber. Decoding and generation checks happen before any effect.
    pub fn audio_record(
        &mut self,
        route: Route,
        bytes: &[u8],
    ) -> Result<Option<fr_transport::quic::Disposition>, Error> {
        let shared = self.members.upgrade().ok_or(Error::Closed)?;
        let mut members = shared.lock().map_err(|_| Error::Poisoned)?;
        let Members {
            entries,
            audio,
            owner,
            ..
        } = &mut *members;
        let entry = entries[self.slot].as_mut().ok_or(Error::Closed)?;
        if let Some(error) = entry.failure {
            return Err(error);
        }
        entry.control.check().map_err(Error::Media)?;
        // Configuration expiry uses the same source clock as its send. A
        // receive callback can precede the next publisher service turn.
        let now = owner.check().map_err(Error::Media)?.as_micros();
        Ok(entry.audio_record(audio, route, bytes, now))
    }
    /// Consume only this subscriber's actual repair route. Other control records
    /// remain with the original session, including renewal and recovery policy.
    pub fn repair(
        &mut self,
        transport: &QuicRecords,
        route: Route,
        bytes: &[u8],
    ) -> Result<Option<media_quic::RepairAdmission>, Error> {
        self.with_entry(transport, |entry| {
            if route != entry.sender.stream_repair_route() {
                return Ok(None);
            }
            if entry.recovery.is_some() {
                return Ok(None);
            }
            if entry.starting.is_some() || entry.join.is_some() {
                return Err(Error::Startup(decoder_startup::Error::WrongState));
            }
            entry
                .sender
                .repair_on(transport, route, bytes)
                .map(Some)
                .map_err(Error::Transport)
        })
    }
}
impl Drop for Subscriber {
    fn drop(&mut self) {
        if let Some(shared) = self.members.upgrade() {
            let mut members = shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(mut entry) = members.entries[self.slot].take() {
                entry.close(Error::Closed);
            }
            members.stop_if_empty();
        }
    }
}
// Equal runtime task ownership is a definite cancellation-sharing mistake,
// even when callers constructed different numeric SessionAuthority values.
// Callers must still provide independent sibling session contexts in one runtime.
fn same_task(a: &ObservationControl, b: &ObservationControl) -> bool {
    a.cx.task_id() == b.cx.task_id() && a.cx.region_id() == b.cx.region_id()
}
fn same_source_view(a: Binding, b: Binding) -> bool {
    (
        a.parent.host_boot,
        a.parent.os_session,
        a.display,
        a.geometry,
        a.configuration,
    ) == (
        b.parent.host_boot,
        b.parent.os_session,
        b.display,
        b.geometry,
        b.configuration,
    )
}
impl Subscription {
    pub(crate) fn join_shared_source(
        &self,
        source: &CaptureSource,
        owner: &ObservationControl,
        control: &ObservationControl,
        epoch: MediaEpoch,
    ) -> Result<(), MediaError> {
        owner.check()?;
        control.check()?;
        if !self.control.same_owner(control)
            || owner.same_owner(control)
            || self.epoch != epoch
            || self.first
            || source.configuration.generation != epoch.configuration
            || self
                .capture_source
                .as_ref()
                .is_none_or(|id| !Arc::ptr_eq(id, &source.source))
            || source
                .selected_control
                .as_ref()
                .is_some_and(|c| !c.same_owner(owner))
            || self.source_progress().map(|p| p.descriptor.frame)
                != source
                    .last_capture
                    .map(fr_media::access_unit::FrameId::as_raw)
        {
            return Err(MediaError::InvalidFrame);
        }
        Ok(())
    }
}

mod adaptive;
mod audio;
mod cursor;
mod join;
pub(crate) mod path_queue;
mod path_rate;
mod pending;
mod service;
mod session;
pub use audio::{AudioFeed, AudioProfile, AudioSource, BrowserAudioRecord};
pub use join::JoinQueue;

pub(crate) mod consent;

mod recovery;
pub use recovery::RecoveryState;

mod registry;
pub(crate) use registry::Publication;
