//! The browser's one original subscription to the production Opus source.
//! WSS adds write custody and receiver credit outside this boundary; capture,
//! packet chronology, acknowledgement and late-packet policy stay in the same
//! `AudioSource`, `AudioRing` and `AudioLane` used by native viewers.
use super::{
    AudioFeed, AudioLane, AudioRing, ControlOffer, Error, FeedTarget, LaneAction,
    ObservationControl, wire,
};
use fr_core::audio::AudioStopReason;
use fr_wire::negotiation::browser::audio as browser_wire;
use std::sync::{Arc, Mutex};

pub(super) struct State {
    pub(super) owner: ObservationControl,
    pub(super) ring: AudioRing,
    pub(super) lane: AudioLane,
    pub(super) closed: bool,
    binding: u32,
    next_record: u64,
    pending: Option<Pending>,
}

#[derive(Clone, Copy)]
struct Pending {
    id: u64,
    action: LaneAction,
    deadline_us: u64,
}

/// One immutable canonical record. The caller retains this exact identity
/// until the entire WebSocket frame is flushed; it cannot obtain another offer
/// while this one is outstanding. Debug deliberately excludes Opus content.
pub struct BrowserAudioRecord {
    id: u64,
    bytes: Vec<u8>,
    deadline_us: u64,
    captured_us: Option<u64>,
}
impl std::fmt::Debug for BrowserAudioRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserAudioRecord")
            .field("deadline_us", &self.deadline_us)
            .field("packet", &self.captured_us.is_some())
            .finish_non_exhaustive()
    }
}
impl BrowserAudioRecord {
    pub const fn id(&self) -> u64 {
        self.id
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub const fn deadline_us(&self) -> u64 {
        self.deadline_us
    }
    /// Original request-anchored source age, not a physical device timestamp.
    pub const fn captured_us(&self) -> Option<u64> {
        self.captured_us
    }
}

impl AudioFeed {
    /// Called only after the original browser audio ticket is consumed. This
    /// creates demand, not authority; the same observation owner gates every
    /// native pull and every resumed WSS send.
    pub fn browser(owner: ObservationControl, binding: u32) -> Result<Self, Error> {
        owner.check().map_err(Error::Media)?;
        if binding == 0 {
            return Err(Error::InvalidBudget);
        }
        Ok(Self {
            target: FeedTarget::Browser(Arc::new(Mutex::new(State {
                owner,
                ring: AudioRing::new(),
                lane: AudioLane::new(),
                closed: false,
                binding,
                next_record: 1,
                pending: None,
            }))),
        })
    }

    /// Prepare at most one record; a slow WSS writer never creates a second
    /// per-viewer packet queue or refreshes a source packet's send deadline.
    pub fn browser_offer(&self, allow_packet: bool) -> Result<Option<BrowserAudioRecord>, Error> {
        let FeedTarget::Browser(shared) = &self.target else {
            return Err(Error::WrongSource);
        };
        let mut state = shared.lock().map_err(|_| Error::Poisoned)?;
        if state.closed || state.pending.is_some() {
            return Err(Error::Closed);
        }
        // Sample after waiting for the source's ring lock.
        let now = state.owner.check().map_err(Error::Media)?.as_micros();
        let State { lane, ring, .. } = &mut *state;
        let action = lane.next(ring, now);
        let (bytes, deadline_us, captured_us) = match action {
            LaneAction::Nothing => return Ok(None),
            LaneAction::Configure(_) | LaneAction::Stop(_) => {
                let offer =
                    ControlOffer::prepare(action, state.binding, now).map_err(|_| Error::Closed)?;
                (offer.bytes().to_vec(), offer.deadline_micros(), None)
            }
            LaneAction::Packet { .. } if !allow_packet => return Ok(None),
            LaneAction::Packet {
                sequence,
                generation,
            } => {
                let packet = state.ring.get(sequence).ok_or(Error::Closed)?;
                let until = packet.send_deadline(now).ok_or(Error::Closed)?;
                let unit = packet.unit;
                let size =
                    wire::packet_record_bytes(unit.payload().len()).ok_or(Error::InvalidBudget)?;
                let mut bytes = vec![0; size];
                wire::encode_packet(
                    &wire::AudioPacket {
                        direction: unit.direction(),
                        generation,
                        sequence: unit.sequence(),
                        timestamp_samples: unit.timestamp_samples(),
                        duration_samples: unit.duration_samples(),
                        payload: unit.payload(),
                    },
                    state.binding,
                    &mut bytes,
                )
                .map_err(|_| Error::InvalidBudget)?;
                (bytes, until, Some(packet.captured_us))
            }
        };
        let id = state.next_record;
        state.next_record = id.checked_add(1).ok_or(Error::Closed)?;
        state.pending = Some(Pending {
            id,
            action,
            deadline_us,
        });
        Ok(Some(BrowserAudioRecord {
            id,
            bytes,
            deadline_us,
            captured_us,
        }))
    }

    /// Recheck the original action immediately before every native socket
    /// submission. A concurrent stop, source end, acknowledgement timeout or
    /// expired packet cannot finish a partially retained WSS frame later.
    pub fn browser_record_authorized(&self, id: u64) -> Result<(), Error> {
        let FeedTarget::Browser(shared) = &self.target else {
            return Err(Error::WrongSource);
        };
        let mut state = shared.lock().map_err(|_| Error::Poisoned)?;
        state.authorize(id).map(drop)
    }

    /// Advance the existing lane only after the original whole record flushed.
    pub fn browser_record_sent(&self, id: u64) -> Result<(), Error> {
        let FeedTarget::Browser(shared) = &self.target else {
            return Err(Error::WrongSource);
        };
        let mut state = shared.lock().map_err(|_| Error::Poisoned)?;
        let now = state.authorize(id)?;
        let pending = state.pending.take().ok_or(Error::Closed)?;
        match pending.action {
            LaneAction::Configure(_) => state.lane.configuration_sent(now),
            LaneAction::Stop(_) => state.lane.stop_sent(),
            LaneAction::Packet { sequence, .. } => state.lane.packet_sent(sequence),
            LaneAction::Nothing => return Err(Error::Closed),
        }
        .map_err(|_| Error::Closed)
    }

    /// Only records read from the already attached audio socket enter here.
    /// Bad audio replies are terminal for audio, never a video/input renewal.
    pub fn browser_reply(&self, bytes: &[u8]) -> Result<(), Error> {
        let FeedTarget::Browser(shared) = &self.target else {
            return Err(Error::WrongSource);
        };
        let mut state = shared.lock().map_err(|_| Error::Poisoned)?;
        if state.closed {
            return Err(Error::Closed);
        }
        let now = state.owner.check().map_err(Error::Media)?.as_micros();
        let binding = state.binding;
        let State { lane, ring, .. } = &mut *state;
        match wire::record_kind(bytes) {
            Some(0x0061) => {
                let configured = browser_wire::decode_configured(bytes, binding)
                    .map_err(|_| Error::InvalidBudget)?;
                lane.configured(configured, ring, now)
                    .map_err(|_| Error::Closed)
            }
            Some(0x0063) => {
                let stop =
                    browser_wire::decode_stop(bytes, binding).map_err(|_| Error::InvalidBudget)?;
                // This one-use browser output never automatically reopens a
                // failed device. A new explicit connection obtains fresh consent.
                lane.viewer_stopped(stop).map_err(|_| Error::Closed)?;
                lane.close();
                Ok(())
            }
            _ => Err(Error::InvalidBudget),
        }
    }

    pub fn browser_stopped(&self) -> bool {
        let FeedTarget::Browser(shared) = &self.target else {
            return true;
        };
        shared
            .lock()
            .map_or(true, |state| state.closed || state.lane.is_stopped())
    }

    pub fn close_browser(&self) {
        if let FeedTarget::Browser(shared) = &self.target {
            let mut state = shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.closed = true;
            state.pending = None;
            state.lane.close();
            state.ring.end(AudioStopReason::SessionEnded);
        }
    }
}

impl State {
    fn authorize(&mut self, id: u64) -> Result<u64, Error> {
        if self.closed {
            return Err(Error::Closed);
        }
        let now = self.owner.check().map_err(Error::Media)?.as_micros();
        let pending = self.pending.ok_or(Error::Closed)?;
        if pending.id != id
            || now >= pending.deadline_us
            || self.lane.next(&self.ring, now) != pending.action
        {
            return Err(Error::Closed);
        }
        Ok(now)
    }
}

#[cfg(test)]
mod tests;
