//! Original browser playback custody. Protocol and timing decisions stay in
//! Rust; JavaScript owns only the exact native decoder, PCM and output handles.
use crate::credit::BrowserCreditTracker;
use fr_core::limits::ProtocolLimits;
use fr_media::freshness::ClockCorrelation;
use fr_wire::{
    Kind, audio as native,
    input::{InputDelivery::Reliable, InputDirection::HostToViewer, InputDirection::ViewerToHost},
    negotiation::{ControlBinding, Selection, browser::audio as wire},
    receiver_pressure::{ChannelRole, RECORD_BYTES},
};
use serde::Serialize;

const MAX_CALLBACK: u64 = 9_007_199_254_740_991;
const MAX_PLAYBACK_HORIZON_US: u64 = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioError {
    Cancelled,
    State,
    Session,
    Clock,
    Binding,
    Configuration,
    Packet,
    Capacity,
    Expired,
    NotOffered,
    DecoderUnavailable,
    Stopped,
    Cleanup,
}
impl AudioError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Cancelled => "browser_audio_owner_retired",
            Self::State => "browser_audio_state_invalid",
            Self::Session => "browser_audio_observation_ended",
            Self::Clock => "browser_audio_clock_invalid",
            Self::Binding => "browser_audio_binding_invalid",
            Self::Configuration => "browser_audio_configuration_invalid",
            Self::Packet => "browser_audio_packet_invalid",
            Self::Capacity => "browser_audio_capacity",
            Self::Expired => "browser_audio_startup_expired",
            Self::NotOffered => "browser_audio_not_offered",
            Self::DecoderUnavailable => "browser_audio_decoder_unavailable",
            Self::Stopped => "browser_audio_stopped",
            Self::Cleanup => "browser_audio_cleanup_incomplete",
        }
    }
}
impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}
impl std::error::Error for AudioError {}

/// This value is produced only by the original desktop's observation owner.
pub(crate) struct Authority {
    pub parent: ControlBinding,
    pub limits: ProtocolLimits,
    pub clock: ClockCorrelation,
    pub observation_until: u64,
    pub video_binding: Option<u32>,
}
#[derive(Debug, Serialize)]
pub struct AudioSnapshot {
    pub requested: bool,
    pub selected: bool,
    pub state_label: &'static str,
    pub refusal_code: Option<&'static str>,
    pub cleanup_complete: bool,
    pub inflight_packets: usize,
    pub inflight_bytes: u64,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Configuration {
    pub generation: String,
    pub channels: u8,
    pub sample_rate: u32,
    pub frame_duration_ms: u16,
    pub jitter_target_ms: u16,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Packet {
    pub callback: u64,
    pub generation: String,
    /// Non-reused local `WebCodecs` callback identity, not a cross-host timestamp.
    pub timestamp_us: u64,
    /// Exact host sample counter, independent of the local callback identity.
    pub timestamp_samples: String,
    pub duration_us: u32,
    pub channels: u8,
    pub frames: u32,
    pub sample_rate: u32,
    pub payload: Vec<u8>,
}
struct Slot {
    callback: u64,
    timestamp_samples: u64,
    until: u64,
    payload: Option<Vec<u8>>,
    escaped: bool,
}
#[derive(Clone, Copy)]
enum Feedback {
    Configuration,
    Pressure,
}

// Every boolean denotes a distinct native/transport receipt. Closing authority
// cannot pretend native PCM, decoder work or AudioContext have been disposed.
#[allow(clippy::struct_excessive_bools)]
#[derive(Default)]
pub(crate) struct AudioOwner {
    requested: bool,
    negotiated: bool,
    selected: bool,
    stopped: bool,
    failure: Option<AudioError>,
    native_owned: bool,
    original_start: Option<u64>,
    awaiting_grant_until: Option<u64>,
    grant: Option<wire::Grant>,
    until: Option<u64>,
    attach_taken: bool,
    attached: bool,
    configuration: Option<native::AudioConfiguration>,
    configuration_taken: bool,
    configured: bool,
    configuration_queued: bool,
    pending_configuration: Option<Vec<u8>>,
    pressure: Option<[u8; RECORD_BYTES]>,
    feedback_taken: Option<Feedback>,
    credits: Option<BrowserCreditTracker>,
    slots: Vec<Slot>,
    next_callback: u64,
    last_sequence: Option<u64>,
    sample_end: Option<u64>,
    captured_floor: Option<u64>,
}
impl AudioOwner {
    pub fn request(&mut self, enabled: bool, original_start: u64) -> Result<(), AudioError> {
        if self.negotiated || self.grant.is_some() || self.stopped {
            return Err(AudioError::State);
        }
        if self.requested && !enabled {
            self.stop(AudioError::Stopped);
            return Ok(());
        }
        if enabled {
            if self
                .original_start
                .is_some_and(|start| start != original_start)
            {
                return Err(AudioError::State);
            }
            let until = original_start
                .checked_add(u64::from(ProtocolLimits::ABSOLUTE.max_handshake_duration_ms()) * 1000)
                .ok_or(AudioError::Clock)?;
            self.original_start = Some(original_start);
            self.awaiting_grant_until.get_or_insert(until);
        }
        self.requested = enabled;
        // The Connect gesture may already own an AudioContext. Even before
        // configuration, positive native disposal is required before reuse.
        self.native_owned |= enabled;
        Ok(())
    }
    pub const fn requested(&self) -> bool {
        self.requested
    }
    pub const fn selected(&self) -> bool {
        self.selected
    }
    /// Called only after the original desktop validates its one approval
    /// notice. Its existing longer ceiling uses the SAME attempt start.
    pub fn awaiting_approval(&mut self, now: u64) -> Result<(), AudioError> {
        if !self.requested {
            return Ok(());
        }
        self.tick(now)?;
        if self.grant.is_some() {
            return self.fail(AudioError::State);
        }
        let until = self
            .original_start
            .ok_or(AudioError::State)?
            .checked_add(fr_wire::negotiation::browser::APPROVAL_STARTUP_BUDGET_US)
            .ok_or(AudioError::Clock)?;
        self.awaiting_grant_until = Some(until);
        Ok(())
    }
    pub fn needs_attach(&self) -> bool {
        self.selected && !self.stopped && self.grant.is_some() && !self.attach_taken
    }
    pub fn negotiate(&mut self, selection: &Selection) {
        if !self.requested || self.negotiated {
            return;
        }
        self.negotiated = true;
        self.selected = wire::selected(selection);
        if !self.selected {
            self.stop(AudioError::NotOffered);
        }
    }
    pub fn configuration_pending(&self) -> bool {
        self.configuration.is_some() && !self.configuration_taken && !self.stopped
    }
    pub fn feedback_pending(&self) -> bool {
        !self.stopped
            && self.feedback_taken.is_none()
            && (self.pending_configuration.is_some() || self.pressure.is_some())
    }
    pub fn packet_pending(&self) -> bool {
        !self.stopped && self.slots.iter().any(|slot| slot.payload.is_some())
    }
    pub fn owns_callback(&self, callback: u64) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.callback == callback && slot.escaped)
    }
    pub fn cleanup_complete(&self) -> bool {
        !self.native_owned && self.slots.is_empty()
    }
    pub fn snapshot(&self) -> AudioSnapshot {
        AudioSnapshot {
            requested: self.requested,
            selected: self.selected,
            state_label: if !self.requested {
                "disabled"
            } else if self.stopped {
                "stopped"
            } else if !self.negotiated {
                "awaiting_selection"
            } else if !self.attach_taken {
                "awaiting_attachment"
            } else if !self.attached {
                "attaching"
            } else if !self.configuration_taken {
                "awaiting_configuration"
            } else if !self.configuration_queued {
                "configuring"
            } else {
                "ready"
            },
            refusal_code: self.failure.map(AudioError::code),
            cleanup_complete: self.cleanup_complete(),
            inflight_packets: self.slots.len(),
            inflight_bytes: self
                .credits
                .as_ref()
                .map_or(0, BrowserCreditTracker::outstanding_bytes),
        }
    }
    fn live(&self) -> Result<(), AudioError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        if !self.requested || self.stopped {
            return Err(AudioError::Stopped);
        }
        if !self.selected {
            return Err(AudioError::NotOffered);
        }
        Ok(())
    }
    pub fn tick(&mut self, now: u64) -> Result<(), AudioError> {
        self.live()?;
        if self.grant.is_none() && self.awaiting_grant_until.is_some_and(|until| now >= until) {
            return self.fail(AudioError::Expired);
        }
        if !self.configuration_queued && self.until.is_some_and(|until| now >= until) {
            return self.fail(AudioError::Expired);
        }
        Ok(())
    }
    pub fn grant(&mut self, bytes: &[u8], auth: &Authority, now: u64) -> Result<(), AudioError> {
        self.tick(now)?;
        if self.grant.is_some() {
            return self.fail(AudioError::Binding);
        }
        let message = wire::decode_attachment(
            bytes,
            auth.parent,
            auth.parent.id,
            &auth.limits,
            HostToViewer,
            Reliable,
        )
        .map_err(|_| AudioError::Binding)?;
        let wire::Attachment::Ticket(grant) = message else {
            return self.fail(AudioError::Binding);
        };
        if auth.video_binding.is_none() || Some(grant.channel_binding) == auth.video_binding {
            return self.fail(AudioError::Binding);
        }
        let until = auth
            .clock
            .deadline_lower_us(grant.deadline_us, now)
            .map_err(|_| AudioError::Clock)?
            .min(auth.observation_until);
        if now >= until {
            return self.fail(AudioError::Expired);
        }
        let credits = BrowserCreditTracker::new(
            auth.parent,
            grant.channel_binding,
            ChannelRole::AudioDown,
            grant.credit_epoch,
            auth.limits,
        )
        .map_err(|_| AudioError::Binding)?;
        self.credits = Some(credits);
        self.grant = Some(grant);
        self.until = Some(until);
        self.slots = Vec::with_capacity(wire::MAX_PACKETS as usize);
        Ok(())
    }
    pub fn take_attach(
        &mut self,
        auth: &Authority,
        now: u64,
    ) -> Result<Option<Vec<u8>>, AudioError> {
        self.tick(now)?;
        if self.attach_taken || self.grant.is_none() {
            return Ok(None);
        }
        let grant = self.grant.ok_or(AudioError::State)?;
        let mut bytes = [0; wire::GRANT_RECORD_BYTES];
        let n = wire::encode_attachment(
            wire::Attachment::Attach(grant),
            auth.parent,
            &auth.limits,
            &mut bytes,
            ViewerToHost,
            Reliable,
        )
        .map_err(|_| AudioError::Binding)?;
        self.attach_taken = true;
        Ok(Some(bytes[..n].to_vec()))
    }
    #[allow(clippy::too_many_lines)]
    pub fn receive(&mut self, bytes: &[u8], auth: &Authority, now: u64) -> Result<(), AudioError> {
        self.tick(now)?;
        if bytes.len() > wire::MAX_RECORD_BYTES {
            return self.fail(AudioError::Capacity);
        }
        let grant = self.grant.ok_or(AudioError::State)?;
        if grant.parent != auth.parent {
            return self.fail(AudioError::Binding);
        }
        if !self.attached {
            if !self.attach_taken
                || wire::decode_attachment(
                    bytes,
                    auth.parent,
                    grant.channel_binding,
                    &auth.limits,
                    HostToViewer,
                    Reliable,
                )
                .map_err(|_| AudioError::Binding)?
                    != wire::Attachment::Attached(grant)
            {
                return self.fail(AudioError::Binding);
            }
            self.attached = true;
            return Ok(());
        }
        let kind = fr_wire::negotiation::browser::record_kind(
            bytes,
            wire::MAX_RECORD_BYTES,
            grant.channel_binding,
        )
        .map_err(|_| AudioError::Packet)?;
        match kind {
            Kind::AudioConfiguration => {
                if self.configuration.is_some() {
                    return self.fail(AudioError::Configuration);
                }
                let config = wire::decode_configuration(bytes, grant.channel_binding)
                    .map_err(|_| AudioError::Configuration)?;
                self.configuration = Some(config);
            }
            Kind::AudioPacket => {
                if !self.configuration_queued {
                    return self.fail(AudioError::State);
                }
                let config = self.configuration.ok_or(AudioError::State)?;
                let timed = wire::decode_packet(bytes, grant.channel_binding)
                    .map_err(|_| AudioError::Packet)?;
                let packet = timed.packet;
                let frames = config.sample_rate / 1000 * u32::from(config.frame_duration_ms);
                if packet.generation != config.generation
                    || u32::from(packet.duration_samples) != frames
                    || packet.payload.len() > config.max_packet_bytes as usize
                    || self
                        .last_sequence
                        .is_some_and(|last| packet.sequence <= last)
                    || self
                        .sample_end
                        .is_some_and(|end| packet.timestamp_samples < end)
                    || self
                        .captured_floor
                        .is_some_and(|floor| timed.captured_host_us < floor)
                {
                    return self.fail(AudioError::Packet);
                }
                let sample_end = packet
                    .timestamp_samples
                    .checked_add(u64::from(packet.duration_samples))
                    .ok_or(AudioError::Packet)?;
                let until = auth
                    .clock
                    .deadline_lower_us(timed.playout_deadline_us, now)
                    .map_err(|_| AudioError::Clock)?
                    .min(auth.observation_until);
                auth.clock
                    .age_upper_us(timed.captured_host_us, now)
                    .map_err(|_| AudioError::Clock)?;
                if self.slots.len() >= grant.packet_allowance as usize
                    || self
                        .credits
                        .as_ref()
                        .ok_or(AudioError::State)?
                        .outstanding_bytes()
                        > grant.byte_allowance.saturating_sub(wire::PACKET_CHARGE)
                {
                    return self.fail(AudioError::Capacity);
                }
                self.credits
                    .as_mut()
                    .ok_or(AudioError::State)?
                    .record_received(wire::PACKET_CHARGE)
                    .map_err(|_| AudioError::Capacity)?;
                self.last_sequence = Some(packet.sequence);
                self.sample_end = Some(sample_end);
                self.captured_floor = Some(timed.captured_host_us);
                if now >= until {
                    // The receive allocation is borrowed and no native copy
                    // escaped, so this exact expired packet can return credit.
                    self.release_credit()?;
                    return Ok(());
                }
                let callback = self
                    .next_callback
                    .checked_add(1)
                    .filter(|n| *n <= MAX_CALLBACK)
                    .ok_or(AudioError::Capacity)?;
                self.next_callback = callback;
                self.slots.push(Slot {
                    callback,
                    timestamp_samples: packet.timestamp_samples,
                    until,
                    payload: Some(packet.payload.to_vec()),
                    escaped: false,
                });
            }
            Kind::AudioStop => {
                let stop = wire::decode_stop(bytes, grant.channel_binding)
                    .map_err(|_| AudioError::Packet)?;
                if stop.direction != fr_core::audio::AudioDirection::Downlink
                    || self
                        .configuration
                        .is_some_and(|config| stop.generation != config.generation)
                {
                    return self.fail(AudioError::Packet);
                }
                self.stop(AudioError::Stopped);
            }
            _ => return self.fail(AudioError::Packet),
        }
        Ok(())
    }
    pub fn take_configuration(&mut self, now: u64) -> Result<Option<Configuration>, AudioError> {
        self.tick(now)?;
        if self.configuration_taken {
            return Ok(None);
        }
        let Some(config) = self.configuration else {
            return Ok(None);
        };
        self.configuration_taken = true;
        Ok(Some(Configuration {
            generation: config.generation.as_raw().to_string(),
            channels: config.channels as u8,
            sample_rate: config.sample_rate,
            frame_duration_ms: config.frame_duration_ms,
            jitter_target_ms: config.jitter_target_ms,
        }))
    }
    pub fn configured(
        &mut self,
        generation: &str,
        accepted: bool,
        now: u64,
    ) -> Result<(), AudioError> {
        self.tick(now)?;
        let config = self.configuration.ok_or(AudioError::State)?;
        if !self.configuration_taken
            || self.configured
            || generation != config.generation.as_raw().to_string()
        {
            return self.fail(AudioError::Configuration);
        }
        if !accepted {
            return self.fail(AudioError::DecoderUnavailable);
        }
        let mut out = [0; native::AUDIO_CONFIGURED_RECORD_BYTES];
        let n = native::encode_configured(
            &native::AudioConfigured {
                direction: config.direction,
                generation: config.generation,
                accepted: true,
                actual_channels: config.channels,
                actual_sample_rate: config.sample_rate,
                actual_frame_duration_ms: config.frame_duration_ms,
            },
            self.grant.ok_or(AudioError::State)?.channel_binding,
            &mut out,
        )
        .map_err(|_| AudioError::Configuration)?;
        self.pending_configuration = Some(out[..n].to_vec());
        self.configured = true;
        Ok(())
    }
    pub fn take_control(&mut self, now: u64) -> Result<Option<Vec<u8>>, AudioError> {
        self.tick(now)?;
        if self.feedback_taken.is_some() {
            return Err(AudioError::State);
        }
        if let Some(bytes) = self.pending_configuration.take() {
            self.feedback_taken = Some(Feedback::Configuration);
            return Ok(Some(bytes));
        }
        if let Some(bytes) = self.pressure.take() {
            self.feedback_taken = Some(Feedback::Pressure);
            return Ok(Some(bytes.to_vec()));
        }
        Ok(None)
    }
    pub fn control_queued(&mut self, now: u64) -> Result<(), AudioError> {
        self.tick(now)?;
        match self.feedback_taken.take().ok_or(AudioError::State)? {
            Feedback::Configuration => self.configuration_queued = true,
            Feedback::Pressure => {}
        }
        Ok(())
    }
    pub fn take_packet(&mut self, now: u64) -> Result<Option<Packet>, AudioError> {
        self.tick(now)?;
        loop {
            let Some(index) = self.slots.iter().position(|slot| slot.payload.is_some()) else {
                return Ok(None);
            };
            if now >= self.slots[index].until {
                self.slots.remove(index);
                self.release_credit()?;
                continue;
            }
            let config = self.configuration.ok_or(AudioError::State)?;
            let slot = &mut self.slots[index];
            slot.escaped = true;
            return Ok(Some(Packet {
                callback: slot.callback,
                timestamp_us: slot.callback,
                timestamp_samples: slot.timestamp_samples.to_string(),
                generation: config.generation.as_raw().to_string(),
                duration_us: u32::from(config.frame_duration_ms) * 1000,
                channels: config.channels as u8,
                frames: config.sample_rate / 1000 * u32::from(config.frame_duration_ms),
                sample_rate: config.sample_rate,
                payload: slot.payload.take().ok_or(AudioError::State)?,
            }));
        }
    }
    pub fn can_play(
        &mut self,
        callback: u64,
        now: u64,
        horizon: u64,
        observation_until: u64,
    ) -> bool {
        if self.tick(now).is_err()
            || !self.configuration_queued
            || horizon > MAX_PLAYBACK_HORIZON_US
        {
            return false;
        }
        let Some(end) = now.checked_add(horizon) else {
            return false;
        };
        self.slots.iter().any(|slot| {
            slot.callback == callback && slot.escaped && end < slot.until.min(observation_until)
        })
    }
    pub fn released(&mut self, callback: u64) -> Result<(), AudioError> {
        let index = self
            .slots
            .iter()
            .position(|slot| slot.callback == callback && slot.escaped)
            .ok_or(AudioError::Cancelled)?;
        self.slots.remove(index);
        self.release_credit()
    }
    fn release_credit(&mut self) -> Result<(), AudioError> {
        let credits = self.credits.as_mut().ok_or(AudioError::State)?;
        let queued = credits
            .outstanding_frames()
            .checked_sub(1)
            .ok_or(AudioError::State)?;
        let bytes = credits
            .record_freed_and_encode(
                wire::PACKET_CHARGE,
                queued * wire::PACKET_CHARGE,
                u32::try_from(queued).map_err(|_| AudioError::Capacity)?,
            )
            .map_err(|_| AudioError::Capacity)?;
        if !self.stopped {
            self.pressure = Some(bytes);
        }
        Ok(())
    }
    pub fn stop(&mut self, reason: AudioError) {
        if !self.requested {
            return;
        }
        self.failure.get_or_insert(reason);
        self.stopped = true;
        self.pending_configuration = None;
        self.pressure = None;
        self.feedback_taken = None;
        // Only native-escaped resources survive the fence. Dropping local
        // pending bytes is positive disposal; it is not a decoder receipt.
        let mut index = 0;
        while index < self.slots.len() {
            if self.slots[index].escaped {
                index += 1;
            } else {
                self.slots.remove(index);
                let _ = self.release_credit();
            }
        }
    }
    pub fn disposed(&mut self) {
        self.stop(AudioError::Stopped);
        while self.slots.pop().is_some() {
            let _ = self.release_credit();
        }
        self.native_owned = false;
    }
    pub fn fail<T>(&mut self, error: AudioError) -> Result<T, AudioError> {
        self.stop(error);
        Err(error)
    }
}

#[cfg(test)]
mod tests;
