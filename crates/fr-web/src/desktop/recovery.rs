//! Recovery stays inside the original observed session and ordered video socket.
//! Old native resources keep their original charges until positive disposal.
//! The successor configuration is a stream-order barrier, never a new grant.
use super::{BrowserSessionCore, DecoderInstance, DesktopSession, Error, MAX_VIDEO_FEEDBACK};
use fr_media::delivery::{
    DeliveryError, MediaBindings, MediaBudget, MediaEpoch, ReceiveConfig, ReceivePipeline,
    ReceivePolicy,
};
use fr_wire::{
    Channel, Kind, Record, decoder,
    input::{InputDelivery::Reliable, InputDirection::HostToViewer, InputDirection::ViewerToHost},
    negotiation::browser,
    recovery_request::{self, Reason},
};

/// A chronic decoder failure is terminal instead of an unbounded restart loop.
pub(super) const MAX_ATTEMPTS: u8 = 3;

pub(super) struct Recovery {
    pub decoder: DecoderInstance,
    pub previous: decoder::Binding,
    pub until_us: u64,
    pub barrier: bool,
    discarded_bytes: u64,
    discarded_records: u32,
}

impl DesktopSession {
    pub(super) fn check_recovery_deadline(
        &mut self,
        core: &mut BrowserSessionCore,
        now: u64,
    ) -> Result<(), Error> {
        if self.recovery.as_ref().is_some_and(|r| now >= r.until_us) {
            self.terminal_error = Some(Error::RecoveryExpired);
            self.close(core);
            return Err(Error::RecoveryExpired);
        }
        Ok(())
    }

    pub(super) fn begin_recovery(
        &mut self,
        core: &mut BrowserSessionCore,
        reason: Reason,
        now: u64,
    ) -> Result<(), Error> {
        self.live()?;
        self.check_recovery_deadline(core, now)?;
        if self.recovery.is_some()
            || !self.first_decoded
            || !self
                .selected
                .as_ref()
                .is_some_and(browser::recovery::selected)
        {
            return Err(Error::InvalidMedia);
        }
        if self.recovery_attempts >= MAX_ATTEMPTS {
            return Err(Error::RecoveryLimit);
        }
        if self.video_feedback.len() >= MAX_VIDEO_FEEDBACK {
            return Err(Error::QueueFull);
        }
        let previous = self.media_binding()?;
        // Check generation exhaustion before spending native work or emitting a request.
        browser::recovery::next_binding(previous)?;
        let decoder = self.decoder.ok_or(Error::InvalidState)?;
        let until_us = now
            .checked_add(browser::recovery::MAX_RECOVERY_US)
            .ok_or(Error::InvalidClock)?;
        let mut request = vec![0; recovery_request::REQUEST_BYTES];
        let length = recovery_request::encode(
            recovery_request::Request {
                reason,
                last_useful_frame: self.last_decoded_frame,
            },
            previous,
            &self.limits(),
            &mut request,
            ViewerToHost,
            Reliable,
        )?;
        request.truncate(length);
        core.on_decoder_reclaimed(decoder, now)?;
        self.recovery_attempts += 1;
        self.recovery = Some(Recovery {
            decoder,
            previous,
            until_us,
            barrier: false,
            discarded_bytes: 0,
            discarded_records: 0,
        });
        self.first_decoded = false;
        self.hide();
        if let Some(binding) = self.receiver_decoder.as_mut() {
            binding.revoke();
        }
        if let Some(receiver) = self.receiver.as_mut() {
            receiver.close();
        }
        if let Some(view) = self.view.as_mut() {
            view.close();
        }
        self.receiver = None;
        self.view = None;
        // This drops only Rust-owned queued allocations. Submitted compressed
        // input and escaped VideoFrames remain charged to their exact decoder.
        self.discard_queued(core)?;
        self.video_feedback.push_back(request);
        Ok(())
    }

    pub(super) fn delivery_failed(
        &mut self,
        core: &mut BrowserSessionCore,
        error: DeliveryError,
        now: u64,
    ) -> Result<(), Error> {
        let reason = match error {
            DeliveryError::ReferenceExpired | DeliveryError::ReferenceCapacityExceeded => {
                Reason::ReferenceExpired
            }
            DeliveryError::DecodeFailed => Reason::DecodeFailed,
            // Failed startup/recovery, malformed media, clock errors and unknown
            // generations do not get another attempt or a new timeout.
            _ => return Err(Error::InvalidMedia),
        };
        self.begin_recovery(core, reason, now)
    }

    pub(super) fn finish_recovery_disposal(&mut self, core: &BrowserSessionCore) {
        if self
            .recovery
            .as_ref()
            .is_some_and(|r| self.decoder == Some(r.decoder))
            && self.frames.is_empty()
            && core.media_owner_counts() == (0, 0, 0)
        {
            self.decoder = None;
            self.receiver_decoder = None;
        }
    }

    /// Drop bounded old records while retaining the original stream order. A
    /// newly announced picture is charged and immediately released exactly once;
    /// no bytes enter the fenced receiver, HEVC decoder or freshness tracker.
    pub(super) fn discard_old_media(
        &mut self,
        core: &mut BrowserSessionCore,
        kind: Kind,
        bytes: &[u8],
    ) -> Result<&'static str, Error> {
        let grant = self.grant.ok_or(Error::InvalidState)?;
        let recovery = self.recovery.as_mut().ok_or(Error::InvalidState)?;
        recovery.discarded_bytes = recovery
            .discarded_bytes
            .checked_add(bytes.len() as u64)
            .ok_or(Error::QueueFull)?;
        recovery.discarded_records = recovery
            .discarded_records
            .checked_add(1)
            .ok_or(Error::QueueFull)?;
        if recovery.discarded_bytes > grant.byte_allowance.saturating_mul(2)
            || u64::from(recovery.discarded_records)
                > u64::from(grant.picture_allowance)
                    .saturating_mul(u64::from(fr_wire::MAX_FRAGMENTS))
                    .saturating_mul(2)
        {
            return Err(Error::QueueFull);
        }
        let binding = recovery.previous.parent.id;
        let limits = self.media_limits()?;
        match kind {
            Kind::Progress => {
                let record = Record::decode(bytes, &limits, binding, Channel::MediaConfig)?;
                let progress = fr_wire::decode_progress(record, &limits)?;
                match self.last_announced {
                    Some(last) if progress.descriptor == last => {}
                    Some(last) if progress.descriptor.frame <= last.frame => {
                        return Err(Error::InvalidMedia);
                    }
                    _ => {
                        self.reserve(core, progress.descriptor)?;
                        self.last_announced = Some(progress.descriptor);
                        self.discard_queued(core)?;
                    }
                }
            }
            Kind::Fragment => {
                let record = Record::decode(bytes, &limits, binding, Channel::Video)?;
                let fragment = fr_wire::decode_fragment(record, &limits)?;
                if self.last_announced != Some(fragment.descriptor) {
                    return Err(Error::InvalidMedia);
                }
            }
            Kind::Recovery => {
                let record = Record::decode(bytes, &limits, binding, Channel::Recovery)?;
                let chunk = fr_wire::decode_recovery(record, &limits)?;
                if !self.last_announced.is_some_and(|last| {
                    last.frame == chunk.frame
                        && last.total_bytes == chunk.total_bytes
                        && last.capture_micros == chunk.capture_micros
                        && last.reference.is_none()
                }) {
                    return Err(Error::InvalidMedia);
                }
            }
            _ => return Err(Error::InvalidMedia),
        }
        Ok("recovering")
    }

    pub(super) fn recovery_configuration(
        &mut self,
        core: &mut BrowserSessionCore,
        bytes: &[u8],
        now: u64,
    ) -> Result<&'static str, Error> {
        let recovery = self
            .recovery
            .as_ref()
            .filter(|r| !r.barrier)
            .ok_or(Error::InvalidMedia)?;
        let previous = recovery.previous;
        let next = browser::recovery::next_binding(previous)?;
        let old_bytes = self.configuration.as_ref().ok_or(Error::InvalidState)?;
        let old = decoder::decode(old_bytes, previous, &self.limits(), HostToViewer, Reliable)?;
        let new = decoder::decode(bytes, next, &self.limits(), HostToViewer, Reliable)?;
        // A recovery may not silently reconfigure color, geometry, hvcC, rate,
        // decoder capacity or codec while retaining the codec generation.
        if old != new {
            return Err(Error::InvalidMedia);
        }
        let decoder::Message::Configuration(config) = new else {
            return Err(Error::InvalidMedia);
        };
        let mut receiver = ReceivePipeline::new(
            ReceiveConfig {
                limits: self.media_limits()?,
                bindings: MediaBindings::browser_wss(next.parent.id)?,
                epoch: MediaEpoch {
                    configuration: next.configuration,
                    recovery: next.recovery,
                },
                policy: ReceivePolicy::default(),
            },
            MediaBudget::new(&self.limits())?,
        )?;
        receiver.configure_frame_rate(config.fps)?;
        self.recovery.as_mut().ok_or(Error::InvalidState)?.barrier = true;
        self.retired_cursor_views.push(previous);
        self.descriptor.as_mut().ok_or(Error::InvalidState)?.binding = next;
        self.configuration = Some(bytes.to_vec());
        self.receiver = Some(receiver);
        self.view = None;
        // Frame numbers belong to the original source, not the decoder restart.
        // Keep last_announced so an old source frame cannot be submitted again.
        self.sync_view(core, now)?;
        self.finish_recovery_disposal(core);
        Ok(if self.configuration_ready() {
            "configuration"
        } else {
            "recovering"
        })
    }
}
