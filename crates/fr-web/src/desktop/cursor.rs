//! Confirmed cursor observations for the original approved full display.
//! Receipt, drawing and acknowledgment cannot advance video freshness or input
//! authority. An expired/hidden observation is discarded, never revived by a
//! later clock correlation or a canvas resize.
use super::DesktopSession;
use crate::{BrowserSessionCore, adapter::BrowserAdapterError as Error};
use fr_media::{
    freshness::ClockCorrelation,
    pipeline::{CursorPipelineTracker, CursorRenderingOwner},
};
use fr_wire::{Kind, display::Display, negotiation::browser::cursor as wire};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorSnapshot {
    pub revision: u32,
    pub shape_id: u32,
    pub width: u16,
    pub height: u16,
    pub hotspot_x: u16,
    pub hotspot_y: u16,
    pub scale_1000: u16,
    pub x: u32,
    pub y: u32,
    pub display_width: u32,
    pub display_height: u32,
    pub fallback: bool,
}

struct Observation {
    host_us: u64,
    /// May shorten on a new correlation; never extends after receipt.
    until_us: u64,
}
pub(super) struct Cursor {
    tracker: CursorPipelineTracker,
    display: Display,
    revision: u32,
    last_host_us: u64,
    observation: Option<Observation>,
}
impl Cursor {
    fn new(display: Display) -> Self {
        Self {
            tracker: CursorPipelineTracker::new(
                CursorRenderingOwner::ClientRendered,
                display.geometry,
            ),
            display,
            revision: 1,
            last_host_us: 0,
            observation: None,
        }
    }
    pub(super) fn hide(&mut self) {
        // Keep the tracker sequence floor and cache. A hidden sample cannot be
        // reintroduced by replaying it after focus returns.
        self.observation = None;
    }
    fn deadline(clock: Option<ClockCorrelation>, host_us: u64, now: u64) -> Option<u64> {
        let clock = clock?;
        if clock.age_upper_us(host_us, now).ok()? >= wire::MAX_AGE_US {
            return None;
        }
        let until = clock
            .deadline_lower_us(host_us.checked_add(wire::MAX_AGE_US)?, now)
            .ok()?;
        (until > now).then_some(until)
    }
    fn observe(
        &mut self,
        value: wire::TimedPosition,
        clock: Option<ClockCorrelation>,
        eligible: bool,
        now: u64,
    ) -> Result<(), Error> {
        if value.sampled_host_us < self.last_host_us {
            return Err(Error::InvalidMedia);
        }
        self.tracker
            .process_position(&value.position)
            .map_err(|_| Error::InvalidMedia)?;
        if value.sampled_host_us == self.last_host_us {
            // A newer sequence may consume the same original observation, but
            // cannot revive it after hide/expiry or extend its initial bound.
            self.tick(clock, eligible, now);
            return Ok(());
        }
        self.last_host_us = value.sampled_host_us;
        self.observation = if eligible {
            Self::deadline(clock, value.sampled_host_us, now).map(|until_us| Observation {
                host_us: value.sampled_host_us,
                until_us,
            })
        } else {
            None
        };
        Ok(())
    }
    fn tick(&mut self, clock: Option<ClockCorrelation>, eligible: bool, now: u64) {
        let Some(observation) = self.observation.as_mut() else {
            return;
        };
        if !eligible || now >= observation.until_us {
            self.hide();
            return;
        }
        if let Some(until) = Self::deadline(clock, observation.host_us, now) {
            observation.until_us = observation.until_us.min(until);
        } else {
            self.hide();
        }
    }
    fn snapshot(&self) -> Option<CursorSnapshot> {
        self.observation.as_ref()?;
        let cursor = self.tracker.current().filter(|cursor| cursor.visible)?;
        // The native worker already reports capture-relative pixels. A second
        // desktop-origin subtraction would break secondary/negative displays.
        let x = u32::try_from(cursor.x).ok()?;
        let y = u32::try_from(cursor.y).ok()?;
        if x >= self.display.pixel_width || y >= self.display.pixel_height {
            return None;
        }
        let shape = self.tracker.shape(cursor.shape_id)?;
        Some(CursorSnapshot {
            revision: self.revision,
            shape_id: shape.shape_id,
            width: shape.width,
            height: shape.height,
            hotspot_x: shape.hotspot_x,
            hotspot_y: shape.hotspot_y,
            scale_1000: shape.scale_1000,
            x,
            y,
            display_width: self.display.pixel_width,
            display_height: self.display.pixel_height,
            fallback: cursor.is_fallback_shape,
        })
    }
}

impl DesktopSession {
    fn cursor_eligible(&self, core: &BrowserSessionCore) -> bool {
        let state = core.snapshot();
        !self.closed
            && self.recovery.is_none()
            && self.first_decoded
            && state.visible
            && state.focused
            && state.view_fresh
    }
    pub(super) fn tick_cursor(&mut self, core: &mut BrowserSessionCore, now: u64) {
        let eligible = self.cursor_eligible(core);
        let clock = core.correlation(now);
        if let Some(cursor) = self.cursor.as_mut() {
            cursor.tick(clock, eligible, now);
        }
    }
    pub(super) fn receive_cursor(
        &mut self,
        core: &mut BrowserSessionCore,
        kind: Kind,
        bytes: &[u8],
        now: u64,
    ) -> Result<(), Error> {
        if !self.selected.as_ref().is_some_and(wire::selected)
            || (!self.first_decoded && self.recovery.is_none())
        {
            return Err(Error::UnsupportedControl);
        }
        let parent = self.parent()?;
        let view = self.media_binding()?;
        let limits = self.limits();
        let display = self
            .display_choice
            .selected()
            .ok_or(Error::InvalidDisplay)?;
        if !self.display_choice.accepts(view) {
            return Err(Error::InvalidDisplay);
        }
        let eligible = self.cursor_eligible(core);
        let clock = core.correlation(now);
        let cursor = self.cursor.get_or_insert_with(|| Cursor::new(display));
        match kind {
            Kind::CursorShape => {
                let shape = fr_wire::cursor::decode_shape_record(
                    bytes,
                    parent.id,
                    wire::MAX_RECORD_BYTES,
                    &limits,
                )?;
                cursor
                    .tracker
                    .store_shape(&shape)
                    .map_err(|_| Error::InvalidMedia)?;
                cursor.revision = cursor.revision.checked_add(1).ok_or(Error::InvalidMedia)?;
            }
            Kind::CursorPosition => {
                // Control and video are separate ordered sockets. An authentic
                // old cursor flight may arrive after the video recovery barrier.
                // Consume its original ACK without drawing or renewing its age.
                let (value, acknowledged_view, eligible) =
                    match wire::decode_position(bytes, parent, view, &limits) {
                        Ok(value) => (value, view, eligible),
                        Err(error) => {
                            let (value, old) = self
                                .retired_cursor_views
                                .iter()
                                .rev()
                                .find_map(|old| {
                                    wire::decode_position(bytes, parent, *old, &limits)
                                        .ok()
                                        .map(|value| (value, *old))
                                })
                                .ok_or(error)?;
                            (value, old, false)
                        }
                    };
                cursor.observe(value, clock, eligible, now)?;
                if self.cursor_ack.is_some() {
                    return Err(Error::QueueFull);
                }
                let mut ack = [0; wire::ACK_BYTES];
                let length = wire::encode_ack(
                    value.position.sequence,
                    parent,
                    acknowledged_view,
                    &limits,
                    &mut ack,
                )?;
                // A separate one-record slot leaves the authority FIFO intact.
                // Even a stale, structurally valid sample is consumed and ACKed.
                self.cursor_ack = Some(ack[..length].to_vec());
            }
            _ => return Err(Error::UnsupportedControl),
        }
        Ok(())
    }
    pub fn cursor_snapshot(&self) -> Option<CursorSnapshot> {
        if self.closed {
            None
        } else {
            self.cursor.as_ref()?.snapshot()
        }
    }
    pub fn cursor_pixels(&self, revision: u32) -> Vec<u8> {
        let Some(snapshot) = self.cursor_snapshot().filter(|s| s.revision == revision) else {
            return Vec::new();
        };
        self.cursor
            .as_ref()
            .and_then(|cursor| cursor.tracker.shape(snapshot.shape_id))
            .map_or_else(Vec::new, |shape| shape.rgba().to_vec())
    }
}
