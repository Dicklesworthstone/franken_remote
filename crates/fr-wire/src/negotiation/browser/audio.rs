//! Explicit Opus playback over one independently bounded browser WSS lane.
//! The capability and attachment grant never enable host capture or grant
//! observation. The original approved host selects audio locally; the viewer
//! requests it before its original hello and opens the exact one-use ticket.
use super::attachment::Ticket;
use crate::{
    HEADER_BYTES, Kind, Record, WireError, audio as native,
    input::{InputDelivery, InputDirection},
    negotiation::{Capability, ControlBinding, Error, Offer, Role, Selection},
    record::{Reader, Writer},
};
use core::fmt;
use fr_core::{
    audio::{AudioDirection, OPUS_SAMPLE_RATE},
    ids::{HostBootId, OsSessionId, RemoteSessionId},
    limits::ProtocolLimits,
};

pub const CAPABILITY: &str = "browser-audio-wss";
pub const VERSION: u16 = 1;
pub const MAX_RECORD_BYTES: usize = 2048;
pub const MAX_PACKET_BYTES: usize = 1275;
pub const MAX_PACKETS: u32 = 4;
pub const MAX_FRAMES: u32 = 960;
/// Four bounded decoded float-PCM copies, bounded JSON/native handoffs and metadata.
/// Remains charged until the exact decoder/output/source has been disposed.
pub const PACKET_CHARGE: u64 = 4 * 960 * 2 * 4 + 32 * 1275 + 1024;
pub const MAX_CREDIT_BYTES: u64 = PACKET_CHARGE * 4;
/// Absolute age at the END of local output, measured from the host capture
/// anchor. Receipt, decode, credit and later clock refinement never renew it.
pub const MAX_PLAYOUT_AGE_US: u64 = 140_000;
pub const GRANT_RECORD_BYTES: usize = HEADER_BYTES + 118;
const AUDIO_DOWN_ROLE: u8 = 7;

pub fn selected(selection: &Selection) -> bool {
    selection.role == Role::Observe
        && selection.validate_for(super::WSS_PROFILE).is_ok()
        && selection
            .capabilities
            .iter()
            .any(|cap| cap.name == CAPABILITY && cap.version == VERSION)
}

/// Explicit local opt-in. The ordinary browser offer remains video-only.
pub fn with_playback(mut offer: Offer) -> Result<Offer, Error> {
    offer.validate_for(super::WSS_PROFILE)?;
    if offer.role != Role::Observe || offer.capabilities.iter().any(|cap| cap.name == CAPABILITY) {
        return Err(Error::Invalid);
    }
    offer.capabilities.push(Capability {
        name: CAPABILITY.to_owned(),
        version: VERSION,
        required: false,
    });
    offer.capabilities.sort_by(|a, b| a.name.cmp(&b.name));
    offer.validate_for(super::WSS_PROFILE)?;
    Ok(offer)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Grant {
    pub parent: ControlBinding,
    pub channel_binding: u32,
    pub ticket: Ticket,
    pub deadline_us: u64,
    pub byte_allowance: u64,
    pub packet_allowance: u32,
    pub credit_epoch: u64,
}
impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BrowserAudioGrant([redacted])")
    }
}
impl Grant {
    pub fn validate(
        self,
        parent: ControlBinding,
        limits: &ProtocolLimits,
    ) -> Result<(), WireError> {
        if self.parent != parent
            || parent.id == 0
            || parent.host_boot.as_raw() == 0
            || parent.os_session.as_raw() == 0
            || parent.remote_session.as_raw() == 0
            || self.channel_binding == 0
            || self.channel_binding == parent.id
        {
            return Err(WireError::InvalidBinding);
        }
        if self.ticket.0 == [0; 32]
            || self.deadline_us == 0
            || self.credit_epoch == 0
            || !(1..=MAX_PACKETS).contains(&self.packet_allowance)
            || self.byte_allowance < PACKET_CHARGE
            || self.byte_allowance > MAX_CREDIT_BYTES.min(limits.per_viewer_compressed_bytes())
            || GRANT_RECORD_BYTES > limits.max_control_message_bytes() as usize
        {
            return Err(WireError::ResourceLimit);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attachment {
    Ticket(Grant),
    Attach(Grant),
    Attached(Grant),
}
impl Attachment {
    pub const fn grant(self) -> Grant {
        match self {
            Self::Ticket(g) | Self::Attach(g) | Self::Attached(g) => g,
        }
    }
    const fn kind(self) -> Kind {
        match self {
            Self::Ticket(_) => Kind::ChannelTicket,
            Self::Attach(_) => Kind::ChannelAttach,
            Self::Attached(_) => Kind::ChannelAttached,
        }
    }
}
fn check_direction(
    kind: Kind,
    sender: InputDirection,
    delivery: InputDelivery,
) -> Result<(), WireError> {
    if delivery != InputDelivery::Reliable {
        return Err(WireError::WrongChannel);
    }
    let expected = if kind == Kind::ChannelAttach {
        InputDirection::ViewerToHost
    } else {
        InputDirection::HostToViewer
    };
    if sender != expected {
        return Err(WireError::WrongRole);
    }
    Ok(())
}
pub fn encode_attachment(
    message: Attachment,
    parent: ControlBinding,
    limits: &ProtocolLimits,
    out: &mut [u8],
    sender: InputDirection,
    delivery: InputDelivery,
) -> Result<usize, WireError> {
    let kind = message.kind();
    check_direction(kind, sender, delivery)?;
    let g = message.grant();
    g.validate(parent, limits)?;
    let binding = if kind == Kind::ChannelTicket {
        parent.id
    } else {
        g.channel_binding
    };
    let mut w = Writer::record_bounded(
        out,
        GRANT_RECORD_BYTES,
        binding,
        kind,
        GRANT_RECORD_BYTES - HEADER_BYTES,
    )?;
    w.u32(parent.id)?;
    for id in [
        parent.host_boot.as_raw(),
        parent.os_session.as_raw(),
        parent.remote_session.as_raw(),
    ] {
        w.put(&id.to_be_bytes())?;
    }
    w.u32(g.channel_binding)?;
    w.u8(AUDIO_DOWN_ROLE)?;
    w.u8(1)?;
    w.put(&g.ticket.0)?;
    w.u64(g.deadline_us)?;
    w.u64(g.byte_allowance)?;
    w.u32(g.packet_allowance)?;
    w.u64(g.credit_epoch)?;
    w.finish()
}
fn id(r: &mut Reader<'_>) -> Result<u128, WireError> {
    Ok(u128::from_be_bytes(
        r.take(16)?.try_into().map_err(|_| WireError::Truncated)?,
    ))
}
pub fn decode_attachment(
    bytes: &[u8],
    parent: ControlBinding,
    channel_binding: u32,
    limits: &ProtocolLimits,
    sender: InputDirection,
    delivery: InputDelivery,
) -> Result<Attachment, WireError> {
    let record = Record::decode_bounded(bytes, GRANT_RECORD_BYTES, channel_binding, None)?;
    let kind = record.kind();
    if !matches!(
        kind,
        Kind::ChannelTicket | Kind::ChannelAttach | Kind::ChannelAttached
    ) {
        return Err(WireError::UnsupportedKind);
    }
    check_direction(kind, sender, delivery)?;
    let mut r = record.reader(kind)?;
    let original = ControlBinding {
        id: r.u32()?,
        host_boot: HostBootId::from_raw(id(&mut r)?),
        os_session: OsSessionId::from_raw(id(&mut r)?),
        remote_session: RemoteSessionId::from_raw(id(&mut r)?),
    };
    let audio_channel = r.u32()?;
    if r.u8()? != AUDIO_DOWN_ROLE || r.u8()? != 1 {
        return Err(WireError::WrongRole);
    }
    let g = Grant {
        parent: original,
        channel_binding: audio_channel,
        ticket: Ticket(r.take(32)?.try_into().map_err(|_| WireError::Truncated)?),
        deadline_us: r.u64()?,
        byte_allowance: r.u64()?,
        packet_allowance: r.u32()?,
        credit_epoch: r.u64()?,
    };
    r.finish()?;
    g.validate(parent, limits)?;
    if channel_binding
        != if kind == Kind::ChannelTicket {
            parent.id
        } else {
            g.channel_binding
        }
    {
        return Err(WireError::InvalidBinding);
    }
    Ok(match kind {
        Kind::ChannelTicket => Attachment::Ticket(g),
        Kind::ChannelAttach => Attachment::Attach(g),
        _ => Attachment::Attached(g),
    })
}

/// Validate before allocating a native decoder. The initial browser lane
/// supports mono/stereo 10ms or 20ms Opus at its actual 48kHz sample rate.
pub fn validate_configuration(config: &native::AudioConfiguration) -> Result<(), WireError> {
    config.validate()?;
    let frames = config.sample_rate / 1000 * u32::from(config.frame_duration_ms);
    if config.direction != AudioDirection::Downlink
        || config.generation.as_raw() == 0
        || config.sample_rate != OPUS_SAMPLE_RATE
        || !matches!(config.frame_duration_ms, 10 | 20)
        || config.max_packet_bytes as usize > MAX_PACKET_BYTES
        || config.max_decoded_samples < frames
        || config.max_decoded_samples > MAX_FRAMES
    {
        return Err(WireError::InvalidValue);
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TimedPacket<'a> {
    pub packet: native::AudioPacket<'a>,
    pub captured_host_us: u64,
    pub playout_deadline_us: u64,
}
impl fmt::Debug for TimedPacket<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BrowserTimedOpus([redacted])")
    }
}
impl TimedPacket<'_> {
    fn validate(self) -> Result<(), WireError> {
        self.packet.validate()?;
        if self.packet.direction != AudioDirection::Downlink
            || self.packet.generation.as_raw() == 0
            || self.packet.payload.len() > MAX_PACKET_BYTES
            || !matches!(self.packet.duration_samples, 480 | 960)
            || opus_duration_samples(self.packet.payload)? != self.packet.duration_samples
            || self.playout_deadline_us <= self.captured_host_us
            || self.playout_deadline_us - self.captured_host_us > MAX_PLAYOUT_AGE_US
        {
            return Err(WireError::InvalidValue);
        }
        Ok(())
    }
}

/// RFC 6716 sections 3.1 and 3.2.5 define duration from the TOC and
/// frame-count byte, independently of the untrusted transport declaration.
/// This preflight bounds native PCM allocation; the native Opus decoder still
/// validates the compressed frame contents and complete packing grammar.
fn opus_duration_samples(payload: &[u8]) -> Result<u16, WireError> {
    let toc = *payload.first().ok_or(WireError::InvalidValue)?;
    let config = toc >> 3;
    let per_frame: u16 = match config {
        0..=11 => [480, 960, 1920, 2880][usize::from(config & 3)],
        12..=15 => [480, 960][usize::from(config & 1)],
        _ => [120, 240, 480, 960][usize::from(config & 3)],
    };
    let count: u16 = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u16::from(*payload.get(1).ok_or(WireError::InvalidValue)? & 0x3f),
    };
    if count == 0 || count > 48 {
        return Err(WireError::InvalidValue);
    }
    let total = per_frame
        .checked_mul(count)
        .ok_or(WireError::InvalidValue)?;
    if !matches!(total, 480 | 960) {
        return Err(WireError::InvalidValue);
    }
    Ok(total)
}

/// Strict profile-local decode: legacy native codecs intentionally ignore their
/// reserved fields, but this positively selected browser shape is canonical.
pub fn decode_configuration(
    bytes: &[u8],
    binding: u32,
) -> Result<native::AudioConfiguration, WireError> {
    let config = native::decode_configuration(bytes, binding)?;
    validate_configuration(&config)?;
    let mut canonical = [0; native::AUDIO_CONFIGURATION_RECORD_BYTES];
    let n = native::encode_configuration(&config, binding, &mut canonical)?;
    if bytes != &canonical[..n] {
        return Err(WireError::InvalidValue);
    }
    Ok(config)
}
pub fn decode_configured(bytes: &[u8], binding: u32) -> Result<native::AudioConfigured, WireError> {
    let ack = native::decode_configured(bytes, binding)?;
    if ack.direction != AudioDirection::Downlink || ack.generation.as_raw() == 0 {
        return Err(WireError::InvalidValue);
    }
    let mut canonical = [0; native::AUDIO_CONFIGURED_RECORD_BYTES];
    let n = native::encode_configured(&ack, binding, &mut canonical)?;
    if bytes != &canonical[..n] {
        return Err(WireError::InvalidValue);
    }
    Ok(ack)
}
pub fn decode_stop(bytes: &[u8], binding: u32) -> Result<native::AudioStop, WireError> {
    let stop = native::decode_stop(bytes, binding)?;
    if stop.direction != AudioDirection::Downlink || stop.generation.as_raw() == 0 {
        return Err(WireError::InvalidValue);
    }
    let mut canonical = [0; native::AUDIO_STOP_RECORD_BYTES];
    let n = native::encode_stop(&stop, binding, &mut canonical)?;
    if bytes != &canonical[..n] {
        return Err(WireError::InvalidValue);
    }
    Ok(stop)
}

/// Canonical `AudioPacket` inside the positively selected browser age envelope.
/// The sample timestamp remains a sample timeline; host clock is separate.
pub fn encode_packet(
    packet: &native::AudioPacket<'_>,
    binding: u32,
    captured_host_us: u64,
    playout_deadline_us: u64,
    out: &mut [u8],
) -> Result<usize, WireError> {
    TimedPacket {
        packet: *packet,
        captured_host_us,
        playout_deadline_us,
    }
    .validate()?;
    let mut canonical = [0; native::AUDIO_PACKET_OVERHEAD + MAX_PACKET_BYTES];
    let length = native::encode_packet(packet, binding, &mut canonical)?;
    let mut w = Writer::record_bounded(
        out,
        MAX_RECORD_BYTES,
        binding,
        Kind::AudioPacket,
        16 + length,
    )?;
    w.u64(captured_host_us)?;
    w.u64(playout_deadline_us)?;
    w.put(&canonical[..length])?;
    w.finish()
}
pub fn decode_packet(bytes: &[u8], binding: u32) -> Result<TimedPacket<'_>, WireError> {
    let record = Record::decode_bounded(bytes, MAX_RECORD_BYTES, binding, None)?;
    let mut r = record.reader(Kind::AudioPacket)?;
    let captured_host_us = r.u64()?;
    let playout_deadline_us = r.u64()?;
    let remaining = bytes
        .len()
        .checked_sub(HEADER_BYTES + 16)
        .ok_or(WireError::Truncated)?;
    let raw = r.take(remaining)?;
    let packet = native::decode_packet(raw, binding)?;
    r.finish()?;
    let mut canonical = [0; native::AUDIO_PACKET_OVERHEAD + MAX_PACKET_BYTES];
    let n = native::encode_packet(&packet, binding, &mut canonical)?;
    if raw != &canonical[..n] {
        return Err(WireError::InvalidValue);
    }
    let timed = TimedPacket {
        packet,
        captured_host_us,
        playout_deadline_us,
    };
    timed.validate()?;
    Ok(timed)
}

#[cfg(test)]
mod tests;
