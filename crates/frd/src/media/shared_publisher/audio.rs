//! Host playback audio for ONE OS share (plan §15.4; PROTOCOL.md 0x0060-0x0063).
//!
//! `frd run --audio` is the local enable. It only arms a demand-driven source:
//! the separate `fr-media-worker --audio` process starts when at least one
//! admitted, streaming viewer that selected audio-down is attached, and is
//! stopped and reaped when none remains. frd links neither libpulse nor
//! libopus; it receives already encoded packets over the bounded private IPC.
//!
//! Packets enter the share's single bounded [`AudioRing`]; each viewer's
//! [`AudioLane`] sends `AudioConfiguration`, waits for that viewer's matching
//! `AudioConfigured`, then sends only newer packets as datagrams on its own
//! audio-down route. Every send rechecks the source's and that viewer's
//! observation authority. Audio never touches frame IDs, source progress,
//! recovery or view readiness: it is not capture freshness evidence.
use super::{Entry, Error, Members, ObservationControl, SendReport};
use crate::{
    media_quic::AudioLanes,
    worker::{self, Deadline, Launch, Retirement, Worker},
};
use asupersync::{cx::Cx, time::sleep_until, types::Time};
use fr_core::audio::{AudioChannels, AudioGeneration, AudioStopReason};
use fr_media::{
    audio_delivery::{AudioLane, AudioRing, LaneAction, SourceStream, control::ControlOffer},
    worker::{
        Kind, Role,
        audio::{Capture, Monitor, Source, decode_batch},
    },
};
use fr_transport::quic::{self, Disposition, QuicRecords, Route};
use fr_wire::audio as wire;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

mod browser;
mod exclusive;
mod pull;
pub use browser::BrowserAudioRecord;

/// Pull cadence: half of the 20 ms packet duration.
const PULL_US: u64 = 10_000;
/// Deadlines for the private worker exchanges (supervision, not latency).
const START_TIMEOUT: Duration = Duration::from_secs(3);
const PULL_TIMEOUT: Duration = Duration::from_millis(500);
const STOP_TIMEOUT: Duration = Duration::from_secs(1);
/// Records per viewer service turn: bounded, no catch-up burst.
const RECORDS_PER_TURN: usize = 4;
const FRAME_MS: u16 = 20;
const JITTER_MS: u16 = 20;
const BITRATE: u32 = 96_000;
/// Opus payload ceiling: an `AudioPacket` record must fit the 1150-byte
/// negotiated datagram cap (56 bytes of record overhead).
pub const MAX_PACKET_BYTES: u16 = 1000;

/// The operator's local audio choices. Never peer-selectable.
#[derive(Clone)]
pub struct AudioProfile {
    image: PathBuf,
    display: String,
    source: Source,
    channels: AudioChannels,
    /// Qualified host randomness for each child's private IPC epoch.
    entropy: crate::session_startup::shared_viewers::Entropy,
    /// The current audio child's launch receipt, for the share's cleanup.
    retired: Arc<Mutex<Option<Retirement>>>,
}
impl std::fmt::Debug for AudioProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioProfile")
            .field("source", &self.source)
            .field("channels", &self.channels)
            .finish_non_exhaustive()
    }
}
impl AudioProfile {
    /// `image` is the absolute worker image; `display` only satisfies the
    /// private launch contract (the audio role opens no X connection).
    pub fn new(
        image: PathBuf,
        display: String,
        server: String,
        monitor: Monitor,
        entropy: crate::session_startup::shared_viewers::Entropy,
        retired: Arc<Mutex<Option<Retirement>>>,
    ) -> Result<Self, Error> {
        Self::with_source(
            image,
            display,
            Source::Pulse { server, monitor },
            entropy,
            retired,
        )
    }

    /// Select one explicit platform source. Native system playback is a
    /// different scope from a Pulse server, never encoded as a server name.
    pub fn with_source(
        image: PathBuf,
        display: String,
        source: Source,
        entropy: crate::session_startup::shared_viewers::Entropy,
        retired: Arc<Mutex<Option<Retirement>>>,
    ) -> Result<Self, Error> {
        let profile = Self {
            image,
            display,
            source,
            channels: AudioChannels::Stereo,
            entropy,
            retired,
        };
        // Validate the complete worker configuration once, up front.
        profile
            .capture(AudioGeneration::from_raw(1))
            .validate()
            .map_err(|_| Error::InvalidBudget)?;
        if !profile.image.is_absolute()
            || matches!(profile.source, Source::MacSystem | Source::WindowsEndpoint)
                && !profile.display.is_empty()
        {
            return Err(Error::InvalidBudget);
        }
        Ok(profile)
    }
    fn capture(&self, generation: AudioGeneration) -> Capture {
        Capture {
            generation,
            channels: self.channels,
            frame_duration_ms: FRAME_MS,
            bitrate: BITRATE,
            max_packet_bytes: MAX_PACKET_BYTES,
            source: self.source.clone(),
        }
    }
    fn stream(&self, generation: AudioGeneration) -> SourceStream {
        SourceStream {
            generation,
            channels: self.channels,
            frame_duration_ms: FRAME_MS,
            max_packet_bytes: MAX_PACKET_BYTES,
            jitter_target_ms: JITTER_MS,
        }
    }
    fn launch(&self, epoch: u128) -> Result<Launch, worker::Error> {
        match &self.source {
            Source::Pulse { .. } => {
                Launch::new(&self.image, &self.display, None, Role::Audio, epoch)
            }
            Source::MacSystem => {
                #[cfg(target_os = "macos")]
                if self.display.is_empty() {
                    return Launch::macos_audio(&self.image, epoch);
                }
                Err(worker::Error::InvalidLaunch)
            }
            Source::WindowsEndpoint => {
                #[cfg(windows)]
                if self.display.is_empty() {
                    return Launch::windows_audio(&self.image, epoch);
                }
                Err(worker::Error::InvalidLaunch)
            }
        }
    }
}

/// Per-viewer audio state, bound to the exact attachment it was created on.
#[derive(Debug, Default)]
pub(super) struct EntryAudio {
    lane: AudioLane,
    lanes: Option<AudioLanes>,
    /// Exactly one UNADMITTED reliable record, with its first preparation
    /// deadline. Native transport owns a record after acceptance; this slot
    /// never retracts or disguises expiry of already retained output.
    control_offer: Option<ControlOffer>,
}
impl EntryAudio {
    /// Departure/teardown fence: no further configuration, packet or stop.
    pub(super) fn close(&mut self) {
        self.lane.close();
        self.control_offer = None;
    }
    fn prepare_control(&mut self, action: LaneAction, binding: u32, now: u64) -> Result<(), ()> {
        if self
            .control_offer
            .as_ref()
            .is_none_or(|offer| !offer.matches(action, binding))
        {
            // The actual lane state may supersede an unadmitted configuration
            // with a stop or a newer epoch. No bytes of the old offer escaped.
            self.control_offer = Some(ControlOffer::prepare(action, binding, now).map_err(|_| ())?);
        }
        self.control_offer
            .as_mut()
            .ok_or(())?
            .authorize(action, binding, now)
            .map_err(|_| ())
    }
    /// Even an idle lane must observe optional retirement before preserving
    /// source demand. Callers have already checked the original connection.
    /// `false`: the lane is closed now (a retired route or ended replies).
    fn lane_open(&mut self, transport: &QuicRecords, lanes: AudioLanes) -> Result<bool, Error> {
        if !transport.has_route(Route::Stream(lanes.control))
            || !transport.has_route(Route::Stream(lanes.replies))
            || !transport.has_route(Route::Datagram(lanes.packets))
        {
            self.close();
            return Ok(false);
        }
        match transport.receive_ended(lanes.replies) {
            Ok(false) => Ok(true),
            Ok(true) => {
                self.close();
                Ok(false)
            }
            Err(error) => {
                self.close();
                Err(Error::Transport(crate::media_quic::Error::Transport(error)))
            }
        }
    }
    /// The same bounded lane service for shared and exclusive publications.
    /// Native work never runs under this synchronous transport callback.
    #[allow(clippy::too_many_arguments)]
    fn service(
        &mut self,
        cx: &Cx,
        transport: &mut QuicRecords,
        ring: &AudioRing,
        lanes: AudioLanes,
        owner: &ObservationControl,
        control: &ObservationControl,
        report: &mut SendReport,
    ) -> Result<(), Error> {
        if self.lane.is_stopped() {
            return Ok(());
        }
        if self.lanes.is_some_and(|l| l != lanes)
            || wire::packet_record_bytes(usize::from(MAX_PACKET_BYTES))
                .is_none_or(|n| n > lanes.packet_maximum)
        {
            self.close();
            return Ok(());
        }
        self.lanes = Some(lanes);
        let mut authorize = || owner.check().is_ok() && control.check().is_ok();
        if let Err(error) = transport.tick(cx, &mut authorize) {
            self.close();
            return Err(Error::Transport(crate::media_quic::Error::Transport(error)));
        }
        if !self.lane_open(transport, lanes)? {
            return Ok(());
        }
        for _ in 0..RECORDS_PER_TURN {
            let now = owner.check().map_err(Error::Media)?.as_micros();
            let action = self.lane.next(ring, now);
            let control_record = matches!(action, LaneAction::Configure(_) | LaneAction::Stop(_));
            let sent = if control_record {
                if self.prepare_control(action, lanes.binding, now).is_err() {
                    // Only an unadmitted optional record expired. Fence its
                    // audio lane; retain the independent video/input owners.
                    self.close();
                    return Ok(());
                }
                let offer = self
                    .control_offer
                    .as_ref()
                    .expect("prepared control record");
                transport.send(
                    cx,
                    Route::Stream(lanes.control),
                    offer.bytes(),
                    offer.deadline_micros(),
                    &mut authorize,
                )
            } else {
                self.control_offer = None;
                let (route, record, deadline) = match audio_packet(action, ring, lanes, now) {
                    Ok(Some(send)) => send,
                    Ok(None) => return Ok(()),
                    Err(_) => {
                        self.close();
                        return Ok(());
                    }
                };
                transport.send(cx, route, &record, deadline, &mut authorize)
            };
            match sent {
                Ok(()) => {
                    self.control_offer = None;
                    report.accepted += 1;
                    let result = match action {
                        LaneAction::Configure(_) => self.lane.configuration_sent(now),
                        LaneAction::Stop(_) => self.lane.stop_sent(),
                        LaneAction::Packet { sequence, .. } => self.lane.packet_sent(sequence),
                        LaneAction::Nothing => Ok(()),
                    };
                    if result.is_err() {
                        self.close();
                        return Ok(());
                    }
                }
                Err(quic::Error::Backpressure) => {
                    report.pending = true;
                    return Ok(());
                }
                // The final admission check can retire the pair after the
                // pre-service check. Only this original pair's expiry witness
                // permits treating WrongRoute as an optional audio failure.
                Err(quic::Error::WrongRoute | quic::Error::Expired)
                    if transport.audio_receive_expired(lanes.replies) == Ok(true)
                        || transport.audio_send_expired(lanes.replies) == Ok(true) =>
                {
                    self.close();
                    return Ok(());
                }
                // Allocation/authority checks may consume the last instant of
                // this packet's original lifetime. An admission-only expiry
                // leaves QUIC open and admitted no bytes: next turn the lane
                // drops/counts the obsolete packet. A transport deadline that
                // closed QUIC is still a session failure, never swallowed here.
                Err(quic::Error::Expired)
                    if matches!(action, LaneAction::Packet { .. }) && !transport.is_closed() =>
                {
                    return Ok(());
                }
                Err(quic::Error::Expired) if control_record && !transport.is_closed() => {
                    self.close();
                    return Ok(());
                }
                Err(error) => {
                    return Err(Error::Transport(crate::media_quic::Error::Transport(error)));
                }
            }
        }
        Ok(())
    }
    /// Only the original reliable reply route may change this lane's state.
    fn receive(
        &mut self,
        ring: &AudioRing,
        route: Route,
        bytes: &[u8],
        now: u64,
    ) -> Option<Disposition> {
        let lanes = self.lanes?;
        if route != Route::Stream(lanes.replies) {
            return None;
        }
        match wire::record_kind(bytes) {
            Some(0x0061) => match wire::decode_configured(bytes, lanes.binding) {
                Ok(ack) => {
                    let _ = self.lane.configured(ack, ring, now);
                }
                Err(_) => self.close(),
            },
            Some(0x0063) => match wire::decode_stop(bytes, lanes.binding) {
                Ok(stop) => {
                    let _ = self.lane.viewer_stopped(stop);
                }
                Err(_) => self.close(),
            },
            _ => self.close(),
        }
        Some(Disposition::Consumed)
    }
}
impl Entry {
    fn audio_demand(&self) -> bool {
        // Once attached, audio observation outlives video-only recovery. In
        // particular, media is temporarily None while its three video roles
        // are replaced; that cannot withdraw this viewer's audio demand.
        self.failure.is_none()
            && self.control.check().is_ok()
            && self.audio.lanes.is_some()
            && self.audio.lane.wants_audio()
    }
    /// Bounded: at most `RECORDS_PER_TURN` audio records. A broken audio lane
    /// fences audio only; it never ends this viewer's video.
    pub(super) fn service_audio(
        &mut self,
        cx: &Cx,
        transport: &mut QuicRecords,
        ring: &AudioRing,
        owner: &ObservationControl,
        report: &mut SendReport,
    ) -> Result<(), Error> {
        if self.failure.is_some() || self.audio.lane.is_stopped() {
            return Ok(());
        }
        let lanes = if let Some(lanes) = self.audio.lanes {
            lanes
        } else {
            // Preserve first-start admission: pending/late-joining video never
            // starts a new audio source. Only an already established audio
            // attachment continues through the later recovery boundary.
            if self.join.is_some() || self.starting.is_some() || self.fenced() {
                return Ok(());
            }
            let media = self.media.as_ref().ok_or(Error::Closed)?;
            match media.audio_lanes(transport) {
                Ok(Some(lanes)) => lanes,
                Ok(None) => return Ok(()),
                Err(_) => {
                    self.audio.close();
                    return Ok(());
                }
            }
        };
        // The original connection was checked by Subscriber before this turn.
        // Retained audio wiring cannot keep a retired route alive, even while
        // the replacement temporarily owns the negotiated media descriptor.
        if transport.is_closed()
            || !transport.has_route(Route::Stream(lanes.control))
            || !transport.has_route(Route::Stream(lanes.replies))
            || !transport.has_route(Route::Datagram(lanes.packets))
        {
            self.audio.close();
            return Ok(());
        }
        self.audio
            .service(cx, transport, ring, lanes, owner, &self.control, report)
    }
    /// One reliable record on this viewer's audio reply lane. Records for
    /// other routes are not ours; malformed records fence audio only.
    pub(super) fn audio_record(
        &mut self,
        ring: &AudioRing,
        route: Route,
        bytes: &[u8],
        now: u64,
    ) -> Option<Disposition> {
        self.audio.receive(ring, route, bytes, now)
    }
}

/// A packet keeps its capture-anchored deadline. Reliable control records use
/// the retained `ControlOffer` above; retries never manufacture a new lifetime.
fn audio_packet(
    action: LaneAction,
    ring: &AudioRing,
    lanes: AudioLanes,
    now: u64,
) -> Result<Option<(Route, Vec<u8>, u64)>, Error> {
    Ok(match action {
        LaneAction::Nothing => None,
        LaneAction::Configure(_) | LaneAction::Stop(_) => return Err(Error::InvalidBudget),
        LaneAction::Packet {
            sequence,
            generation,
        } => {
            let stamped = ring.get(sequence).ok_or(Error::Closed)?;
            let Some(deadline) = stamped.send_deadline(now) else {
                // Obsolete work is dropped, not given another transport lifetime
                // and not promoted to a video/session failure.
                return Ok(None);
            };
            let packet = stamped.unit;
            let bytes = wire::packet_record_bytes(packet.payload().len())
                .filter(|&n| n <= lanes.packet_maximum)
                .ok_or(Error::InvalidBudget)?;
            let mut record = vec![0; bytes];
            wire::encode_packet(
                &wire::AudioPacket {
                    direction: packet.direction(),
                    generation,
                    sequence: packet.sequence(),
                    timestamp_samples: packet.timestamp_samples(),
                    duration_samples: packet.duration_samples(),
                    payload: packet.payload(),
                },
                lanes.binding,
                &mut record,
            )
            .map_err(|_| Error::InvalidBudget)?;
            Some((Route::Datagram(lanes.packets), record, deadline))
        }
    })
}

impl Members {
    pub(super) fn audio_demand(&self) -> bool {
        self.entries.iter().flatten().any(Entry::audio_demand)
    }
}

/// The source side's handle on the share's demand, clock and ONE packet ring.
/// Both publisher forms use the same source and lane state machines.
#[derive(Clone)]
pub struct AudioFeed {
    target: FeedTarget,
}
#[derive(Clone)]
enum FeedTarget {
    Shared(Weak<Mutex<Members>>),
    Exclusive(Arc<Mutex<exclusive::State>>),
    Browser(Arc<Mutex<browser::State>>),
}
impl std::fmt::Debug for AudioFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AudioFeed([share audio])")
    }
}
impl AudioFeed {
    pub(super) const fn new(members: Weak<Mutex<Members>>) -> Self {
        Self {
            target: FeedTarget::Shared(members),
        }
    }
    fn with_ring<T>(&self, action: impl FnOnce(&mut AudioRing) -> T) -> Result<T, Error> {
        match &self.target {
            FeedTarget::Shared(weak) => {
                let shared = weak.upgrade().ok_or(Error::Closed)?;
                let mut members = shared.lock().map_err(|_| Error::Poisoned)?;
                if members.closed {
                    return Err(Error::Closed);
                }
                Ok(action(&mut members.audio))
            }
            FeedTarget::Exclusive(shared) => {
                let mut state = shared.lock().map_err(|_| Error::Poisoned)?;
                if state.closed {
                    return Err(Error::Closed);
                }
                Ok(action(&mut state.ring))
            }
            FeedTarget::Browser(shared) => {
                let mut state = shared.lock().map_err(|_| Error::Poisoned)?;
                if state.closed {
                    return Err(Error::Closed);
                }
                Ok(action(&mut state.ring))
            }
        }
    }
    fn owner(&self) -> Result<ObservationControl, Error> {
        match &self.target {
            FeedTarget::Shared(weak) => {
                let shared = weak.upgrade().ok_or(Error::Closed)?;
                let members = shared.lock().map_err(|_| Error::Poisoned)?;
                if members.closed {
                    return Err(Error::Closed);
                }
                Ok(members.owner.clone())
            }
            FeedTarget::Exclusive(shared) => {
                let state = shared.lock().map_err(|_| Error::Poisoned)?;
                if state.closed {
                    return Err(Error::Closed);
                }
                Ok(state.owner.clone())
            }
            FeedTarget::Browser(shared) => {
                let state = shared.lock().map_err(|_| Error::Poisoned)?;
                if state.closed {
                    return Err(Error::Closed);
                }
                Ok(state.owner.clone())
            }
        }
    }
    fn demand(&self) -> Result<bool, Error> {
        match &self.target {
            FeedTarget::Shared(weak) => {
                let shared = weak.upgrade().ok_or(Error::Closed)?;
                let members = shared.lock().map_err(|_| Error::Poisoned)?;
                Ok(!members.closed && members.audio_demand())
            }
            FeedTarget::Exclusive(shared) => {
                let state = shared.lock().map_err(|_| Error::Poisoned)?;
                Ok(!state.closed && state.audio.lane.wants_audio())
            }
            FeedTarget::Browser(shared) => {
                let state = shared.lock().map_err(|_| Error::Poisoned)?;
                Ok(!state.closed && state.lane.wants_audio())
            }
        }
    }
}

/// The demand-driven source loop for one share. Dropping it (share teardown)
/// kills the live audio child; its launch receipt stays in the profile's slot
/// for the share's cleanup to reap.
pub struct AudioSource {
    profile: AudioProfile,
    feed: AudioFeed,
    worker: Option<Worker>,
    stream: Option<SourceStream>,
    next_generation: u64,
    admission: Option<pull::Admission>,
    unreaped: bool,
    failed: bool,
}
impl std::fmt::Debug for AudioSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioSource")
            .field("live", &self.worker.is_some())
            .field("failed", &self.failed)
            .field("admission", &self.admission)
            .finish_non_exhaustive()
    }
}
impl AudioSource {
    pub fn new(profile: AudioProfile, feed: AudioFeed) -> Self {
        Self {
            profile,
            feed,
            worker: None,
            stream: None,
            next_generation: 1,
            admission: None,
            unreaped: false,
            failed: false,
        }
    }
    /// Run until the share closes. Audio failures become per-viewer stops.
    pub async fn serve(mut self) -> Result<(), Error> {
        loop {
            let owner = self.feed.owner()?;
            let cx = owner.context();
            let now = owner.check().map_err(Error::Media)?.as_micros();
            let demand = self.feed.demand()?;
            match (self.worker.is_some(), demand) {
                (false, true) if !self.failed && !self.unreaped => self.start(&cx).await?,
                (true, true) => self.pull(&cx).await?,
                (true, false) => self.stop(&cx, AudioStopReason::HostDisabled).await?,
                _ => {}
            }
            let wake = now.saturating_add(PULL_US).saturating_mul(1000);
            sleep_until(Time::from_nanos(wake)).await;
        }
    }
    async fn start(&mut self, cx: &Cx) -> Result<(), Error> {
        let generation = AudioGeneration::from_raw(self.next_generation);
        self.next_generation += 1;
        let stream = self.profile.stream(generation);
        let capture = self.profile.capture(generation);
        let launch = self
            .profile
            .launch((self.profile.entropy)().map_err(|()| Error::Closed)?)
            .and_then(Launch::retain_cleanup);
        let result = match launch {
            Ok((launch, retirement)) => {
                *self.profile.retired.lock().map_err(|_| Error::Poisoned)? = Some(retirement);
                self.unreaped = true;
                let deadline = Deadline::after(cx, START_TIMEOUT).map_err(media)?;
                Worker::start_audio(cx, launch, &capture, deadline).await
            }
            Err(error) => Err(error),
        };
        let Ok(worker) = result else {
            self.failed = true;
            return self
                .feed
                .with_ring(|ring| ring.fail(stream, AudioStopReason::HostDisabled));
        };
        self.worker = Some(worker);
        self.stream = Some(stream);
        self.admission = Some(pull::Admission::new(stream));
        self.feed
            .with_ring(|ring| ring.start(stream))?
            .map_err(|_| Error::Closed)
    }
    async fn pull(&mut self, cx: &Cx) -> Result<(), Error> {
        let (Some(worker), Some(stream)) = (self.worker.as_mut(), self.stream) else {
            return Ok(());
        };
        // Fix the admission anchor BEFORE worker IPC/encoding. A slow reply
        // consumes this budget; successful receipt cannot refresh old sound.
        let requested = self
            .feed
            .owner()?
            .check()
            .map_err(Error::Media)?
            .as_micros();
        let capture = self.profile.capture(stream.generation);
        let deadline = Deadline::after(cx, PULL_TIMEOUT).map_err(media)?;
        let batch = worker
            .request_with_response_capacity(
                cx,
                Kind::ReadAudio,
                Vec::new(),
                Some(fr_media::worker::audio::MAX_BATCH_BYTES),
                deadline,
            )
            .await
            .map_err(|_| ())
            .and_then(|reply| decode_batch(reply.body(), &capture).map_err(|_| ()));
        let Ok(batch) = batch else {
            self.failed = true;
            return self.stop(cx, AudioStopReason::DeviceChanged).await;
        };
        let owner = self.feed.owner()?;
        let completed = owner.check().map_err(Error::Media)?.as_micros();
        let admission = self.admission.as_mut().ok_or(Error::Closed)?;
        let result = self
            .feed
            .with_ring(|ring| admission.admit(batch, ring, requested, completed))?;
        if result.is_err() {
            // Invalid chronology is an audio-source failure, never a clock
            // repair or a fresh generation invented from the offending bytes.
            self.failed = true;
            return self.stop(cx, AudioStopReason::DeviceChanged).await;
        }
        Ok(())
    }
    async fn stop(&mut self, cx: &Cx, reason: AudioStopReason) -> Result<(), Error> {
        // Fence lanes BEFORE native cleanup: queued packets are discarded now.
        self.feed.with_ring(|ring| {
            if reason == AudioStopReason::HostDisabled && !self.failed {
                ring.idle();
            } else {
                ring.end(reason);
            }
        })?;
        self.stream = None;
        self.admission = None;
        if let Some(mut worker) = self.worker.take() {
            if let Ok(deadline) = Deadline::after(cx, STOP_TIMEOUT) {
                if worker
                    .request(cx, Kind::Stop, Vec::new(), deadline)
                    .await
                    .is_err()
                {
                    worker.abort();
                }
                if let Ok(deadline) = Deadline::after(cx, STOP_TIMEOUT)
                    && worker.reap(cx, deadline).await.is_ok()
                {
                    self.unreaped = false;
                }
            } else {
                worker.abort();
            }
        }
        Ok(())
    }
}
impl Drop for AudioSource {
    fn drop(&mut self) {
        let _ = self
            .feed
            .with_ring(|ring| ring.end(AudioStopReason::SessionEnded));
        if let Some(worker) = &mut self.worker {
            worker.abort();
        }
    }
}

fn media(error: worker::Error) -> Error {
    Error::Media(crate::media::Error::Worker(error))
}

#[cfg(test)]
mod deadlines;

#[cfg(test)]
mod profile_tests;
