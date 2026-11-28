//! Optional confirmed remote cursor on the original browser control socket.
//! Native remote-cursor v1 remains unchanged. Browser positions and consumption
//! acknowledgments additionally bind the complete immutable media view and
//! preserve the original host observation time; none is a freshness witness.
use super::{Selection, attachment::Descriptor};
use crate::{
    Channel, HEADER_BYTES, Kind, Record, WireError,
    cursor::CursorPosition,
    decoder,
    negotiation::ControlBinding,
    record::{Reader, Writer},
};
use fr_core::limits::ProtocolLimits;

pub const CAPABILITY: &str = "browser-cursor-wss";
pub const VERSION: u16 = 1;
/// Complete records are also capped by the negotiated control-message limit.
pub const MAX_RECORD_BYTES: usize = super::MAX_VIDEO_RECORD_BYTES;
/// Conservative maximum age of the original host observation at the viewer.
pub const MAX_AGE_US: u64 = 1_500_000;
/// A write keeps the observation's original absolute handoff bound.
pub const WRITE_AGE_US: u64 = 250_000;
const VIEW_BYTES: usize = 4 + decoder::BINDING_BYTES;
pub const POSITION_BYTES: usize =
    HEADER_BYTES + VIEW_BYTES + 8 + crate::cursor::CURSOR_POSITION_PAYLOAD_BYTES;
pub const ACK_BYTES: usize = HEADER_BYTES + VIEW_BYTES + 8;

/// Cursor positions use capture-relative pixels, so the selected full display
/// catalog is required. An optional capability never implies input control.
pub fn selected(selection: &Selection) -> bool {
    super::display_selection_selected(selection)
        && selection.capabilities.iter().any(|capability| {
            capability.name == CAPABILITY && capability.version == VERSION
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimedPosition {
    pub sampled_host_us: u64,
    pub position: CursorPosition,
}

fn maximum(limits: &ProtocolLimits) -> usize {
    MAX_RECORD_BYTES.min(limits.max_control_message_bytes() as usize)
}

fn write_view(w: &mut Writer<'_>, view: decoder::Binding) -> Result<(), WireError> {
    w.u32(view.parent.id)?;
    decoder::write_binding(w, view)
}

fn check_view(r: &mut Reader<'_>, view: decoder::Binding) -> Result<(), WireError> {
    if r.u32()? != view.parent.id {
        return Err(WireError::InvalidBinding);
    }
    decoder::check_binding(r, view)
}

fn check_position(value: TimedPosition, view: decoder::Binding) -> Result<(), WireError> {
    value.position.validate()?;
    if value.sampled_host_us == 0 {
        return Err(WireError::InvalidValue);
    }
    if value.position.geometry_generation != view.geometry.as_raw() {
        return Err(WireError::InvalidBinding);
    }
    Ok(())
}

/// Host-to-viewer position on physical control WSS, with logical Video kind.
/// The envelope keeps the control parent for ordinary control dispatch.
pub fn encode_position(
    value: TimedPosition,
    parent: ControlBinding,
    view: decoder::Binding,
    limits: &ProtocolLimits,
    out: &mut [u8],
) -> Result<usize, WireError> {
    Descriptor { binding: view }.validate(parent)?;
    check_position(value, view)?;
    let mut w = Writer::record_bounded(
        out,
        maximum(limits),
        parent.id,
        Kind::CursorPosition,
        POSITION_BYTES - HEADER_BYTES,
    )?;
    write_view(&mut w, view)?;
    w.u64(value.sampled_host_us)?;
    let position = value.position;
    w.u32(position.shape_id)?;
    w.u32(position.x.cast_unsigned())?;
    w.u32(position.y.cast_unsigned())?;
    w.u64(position.geometry_generation)?;
    w.u64(position.sequence)?;
    w.u8(position.flags)?;
    w.finish()
}

/// Parse one complete, exact-view position before admitting any cursor state.
pub fn decode_position(
    bytes: &[u8],
    parent: ControlBinding,
    view: decoder::Binding,
    limits: &ProtocolLimits,
) -> Result<TimedPosition, WireError> {
    Descriptor { binding: view }.validate(parent)?;
    let record = Record::decode_bounded(
        bytes,
        maximum(limits),
        parent.id,
        Some(Channel::Video),
    )?;
    let mut r = record.reader(Kind::CursorPosition)?;
    check_view(&mut r, view)?;
    let value = TimedPosition {
        sampled_host_us: r.u64()?,
        position: CursorPosition {
            shape_id: r.u32()?,
            x: r.u32()?.cast_signed(),
            y: r.u32()?.cast_signed(),
            geometry_generation: r.u64()?,
            sequence: r.u64()?,
            flags: r.u8()?,
        },
    };
    r.finish()?;
    check_position(value, view)?;
    Ok(value)
}

/// Viewer-to-host consumption only. The sequence identifies the single
/// original outstanding position, not presentation, credit or source progress.
pub fn encode_ack(
    sequence: u64,
    parent: ControlBinding,
    view: decoder::Binding,
    limits: &ProtocolLimits,
    out: &mut [u8],
) -> Result<usize, WireError> {
    Descriptor { binding: view }.validate(parent)?;
    if sequence == 0 {
        return Err(WireError::InvalidValue);
    }
    let mut w = Writer::record_bounded(
        out,
        maximum(limits),
        parent.id,
        Kind::CursorAcknowledged,
        ACK_BYTES - HEADER_BYTES,
    )?;
    write_view(&mut w, view)?;
    w.u64(sequence)?;
    w.finish()
}

pub fn decode_ack(
    bytes: &[u8],
    parent: ControlBinding,
    view: decoder::Binding,
    limits: &ProtocolLimits,
) -> Result<u64, WireError> {
    Descriptor { binding: view }.validate(parent)?;
    let record = Record::decode_bounded(
        bytes,
        maximum(limits),
        parent.id,
        Some(Channel::Control),
    )?;
    let mut r = record.reader(Kind::CursorAcknowledged)?;
    check_view(&mut r, view)?;
    let sequence = r.u64()?;
    r.finish()?;
    if sequence == 0 {
        return Err(WireError::InvalidValue);
    }
    Ok(sequence)
}

#[cfg(test)]
mod tests;
