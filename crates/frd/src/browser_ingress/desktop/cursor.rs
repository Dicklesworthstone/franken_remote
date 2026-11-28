//! Confirmed cursor observations on the same admitted capture source. One
//! original update can await browser consumption; newer motion replaces only
//! unsent state. Authority/clock records always precede this optional lane.
use super::{CaptureSource, Session, failed};
use fr_media::{
    cursor::{HostCursor, Next, SourceState, ViewerLane},
    worker::cursor::Observation,
};
use fr_wire::{
    cursor as shape_wire, decoder,
    negotiation::{ControlBinding, browser::cursor as wire},
};
use std::io;

const SAMPLE_US: u64 = 50_000;
const ACK_WAIT_US: u64 = 2_000_000;

struct Flight {
    view: decoder::Binding,
    sequence: u64,
    until_us: u64,
    written: bool,
    acknowledged: bool,
}

pub(super) struct Lane {
    enabled: bool,
    host: HostCursor,
    viewer: ViewerLane,
    sampled_us: Option<u64>,
    next_sample_us: u64,
    flight: Option<Flight>,
}
impl Lane {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            host: HostCursor::new(),
            viewer: ViewerLane::default(),
            sampled_us: None,
            next_sample_us: 0,
            flight: None,
        }
    }

    fn tick(&mut self, now: u64) {
        if self
            .flight
            .as_ref()
            .is_some_and(|flight| now >= flight.until_us)
        {
            // Never refill an unanswered browser socket. This optional lane
            // stops for the original view; the peer independently ages/hides
            // its last observation. An in-flight WSS write still owns cleanup.
            self.enabled = false;
        }
    }

    fn begin_sample(&mut self, now: u64) -> bool {
        self.tick(now);
        if !self.enabled
            || now < self.next_sample_us
            || self.host.state() != SourceState::Forwarding
        {
            return false;
        }
        let Some(next) = now.checked_add(SAMPLE_US) else {
            self.enabled = false;
            return false;
        };
        self.next_sample_us = next;
        true
    }

    fn observe(&mut self, observation: &Observation<'_>, sampled_us: u64, now: u64) {
        self.tick(now);
        if !self.enabled || sampled_us == 0 || now < sampled_us {
            return;
        }
        let moving = matches!(observation, Observation::Moving);
        let _ = self.host.observe(observation);
        self.viewer.observe(self.host.target());
        if !moving {
            // A moving query preserves the last confirmed target AND its
            // original age. No source reply is video freshness evidence.
            self.sampled_us = Some(sampled_us);
        }
    }

    pub(super) fn take(
        &mut self,
        now: u64,
        parent: ControlBinding,
        view: decoder::Binding,
        limits: &fr_core::limits::ProtocolLimits,
    ) -> io::Result<Option<Update>> {
        self.tick(now);
        if !self.enabled || self.flight.is_some() {
            return Ok(None);
        }
        let Some(sampled_us) = self.sampled_us else {
            return Ok(None);
        };
        let Some(until_us) = sampled_us.checked_add(wire::WRITE_AGE_US) else {
            self.enabled = false;
            return Ok(None);
        };
        if now < sampled_us || now >= until_us || self.viewer.next(now) == Next::Idle {
            return Ok(None);
        }
        let mut shape = None;
        let mut shape_receipt = None;
        if let Next::Shape(id) = self.viewer.next(now) {
            let Some(image) = self.host.shape(id) else {
                return Ok(None);
            };
            let length = shape_wire::shape_record_bytes(image.width, image.height);
            if let Some(length) = length.filter(|length| {
                *length <= wire::MAX_RECORD_BYTES
                    && *length <= limits.max_control_message_bytes() as usize
            }) {
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(length).map_err(|_| failed())?;
                bytes.resize(length, 0);
                let used =
                    shape_wire::encode_cursor_shape(&image.wire(), parent.id, limits, &mut bytes)
                        .map_err(|_| failed())?;
                bytes.truncate(used);
                shape_receipt = Some((id, image.rgba().len()));
                shape = Some(bytes);
            } else {
                self.viewer.shape_undeliverable(id);
            }
        }
        let position = match self.viewer.position(view.geometry.as_raw()) {
            Ok(Some(position)) => position,
            Ok(None) => return Ok(None),
            Err(_) => {
                self.enabled = false;
                return Ok(None);
            }
        };
        let mut bytes = [0; wire::POSITION_BYTES];
        wire::encode_position(
            wire::TimedPosition {
                sampled_host_us: sampled_us,
                position,
            },
            parent,
            view,
            limits,
            &mut bytes,
        )
        .map_err(|_| failed())?;
        self.flight = Some(Flight {
            view,
            sequence: position.sequence,
            until_us: sampled_us.checked_add(ACK_WAIT_US).ok_or_else(failed)?,
            written: false,
            acknowledged: false,
        });
        Ok(Some(Update {
            shape,
            shape_receipt,
            position,
            bytes,
            sampled_us,
            until_us,
        }))
    }

    pub(super) fn written(&mut self, update: &Update) -> io::Result<()> {
        let flight = self.flight.as_mut().ok_or_else(failed)?;
        if flight.sequence != update.position.sequence || flight.written {
            return Err(failed());
        }
        if let Some((id, bytes)) = update.shape_receipt {
            self.viewer
                .shape_delivered(id, bytes)
                .map_err(|_| failed())?;
        }
        self.viewer
            .position_sent(&update.position, update.sampled_us);
        flight.written = true;
        if flight.acknowledged {
            self.flight = None;
        }
        Ok(())
    }

    pub(super) fn acknowledge(&mut self, sequence: u64, now: u64) -> io::Result<()> {
        self.tick(now);
        let flight = self.flight.as_mut().ok_or_else(failed)?;
        if sequence != flight.sequence || flight.acknowledged {
            return Err(failed());
        }
        flight.acknowledged = true;
        if flight.written {
            self.flight = None;
        }
        Ok(())
    }

    /// A recovery barrier cannot relabel a cursor already admitted to control
    /// TLS. Its one delayed acknowledgment keeps the exact original view tuple.
    pub(super) fn acknowledgment_view(&self) -> Option<decoder::Binding> {
        self.flight.as_ref().map(|flight| flight.view)
    }

    /// Called only BEFORE beginning either WSS record. The consumed sequence
    /// remains consumed, but neither a cache receipt nor socket backlog exists.
    pub(super) fn discard_unwritten(&mut self, update: &Update) -> io::Result<()> {
        if !self.flight.as_ref().is_some_and(|flight| {
            flight.sequence == update.position.sequence && !flight.written && !flight.acknowledged
        }) {
            return Err(failed());
        }
        self.flight = None;
        Ok(())
    }
}

pub(super) struct Update {
    pub(super) shape: Option<Vec<u8>>,
    shape_receipt: Option<(u32, usize)>,
    position: shape_wire::CursorPosition,
    pub(super) bytes: [u8; wire::POSITION_BYTES],
    sampled_us: u64,
    pub(super) until_us: u64,
}

pub(super) async fn sample(session: &Session, source: &mut CaptureSource) -> io::Result<()> {
    let sampled_us = session.check()?;
    {
        let mut state = session.state.lock().map_err(|_| failed())?;
        if !state.running
            || state.recovery.is_recovering()
            || !state.cursor.begin_sample(sampled_us)
        {
            return Ok(());
        }
    }
    let reply = source
        .read_cursor(&session.control)
        .await
        .map_err(|_| failed())?;
    let observation = reply.observation(source).map_err(|_| failed())?;
    let now = session.check()?;
    session
        .state
        .lock()
        .map_err(|_| failed())?
        .cursor
        .observe(&observation, sampled_us, now);
    Ok(())
}

#[cfg(test)]
mod tests;
