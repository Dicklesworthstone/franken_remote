//! One bounded decoder-recovery exchange on an already attached video socket.
//! The original source and sender remain elsewhere; this owner only retains
//! their exact request, immutable deadline and ordered startup acknowledgments.
use super::{decoder, expired, failed};
use fr_wire::{
    input::{InputDelivery as Delivery, InputDirection as Direction},
    negotiation::browser,
    recovery_request,
};
use std::io;

pub(super) struct Request {
    pub(super) bytes: [u8; recovery_request::REQUEST_BYTES],
    pub(super) binding: decoder::Binding,
    pub(super) until_us: u64,
}

struct Attempt {
    original: decoder::Binding,
    successor: decoder::Binding,
    until_us: u64,
    configuration_sent: bool,
    configured: bool,
    frame: Option<u64>,
    decoded: bool,
}

#[derive(Default)]
pub(super) struct Lane {
    pending: Option<Request>,
    active: Option<Attempt>,
}
impl Lane {
    pub(super) fn deadline(&self) -> Option<u64> {
        self.pending
            .as_ref()
            .map(|request| request.until_us)
            .or_else(|| self.active.as_ref().map(|attempt| attempt.until_us))
    }

    pub(super) fn is_recovering(&self) -> bool {
        self.pending.is_some() || self.active.is_some()
    }

    pub(super) fn check(&self, now: u64) -> io::Result<()> {
        if self.deadline().is_some_and(|until| now >= until) {
            return Err(expired());
        }
        Ok(())
    }

    pub(super) fn request(
        &mut self,
        bytes: &[u8],
        current: decoder::Binding,
        limits: &fr_core::limits::ProtocolLimits,
        now: u64,
    ) -> io::Result<()> {
        self.check(now)?;
        // A duplicate may name only the original failed chain. A later
        // generation cannot start another exchange while this one is pending.
        let original = self
            .pending
            .as_ref()
            .map(|request| request.binding)
            .or_else(|| self.active.as_ref().map(|attempt| attempt.original))
            .unwrap_or(current);
        recovery_request::decode(
            bytes,
            original,
            limits,
            Direction::ViewerToHost,
            Delivery::Reliable,
        )
        .map_err(|_| failed())?;
        if self.is_recovering() {
            return Ok(());
        }
        self.pending = Some(Request {
            bytes: bytes.try_into().map_err(|_| failed())?,
            binding: current,
            until_us: now
                .checked_add(browser::recovery::MAX_RECOVERY_US)
                .ok_or_else(expired)?,
        });
        Ok(())
    }

    pub(super) fn take(&mut self, now: u64) -> io::Result<Option<Request>> {
        self.check(now)?;
        let Some(request) = self.pending.take() else {
            return Ok(None);
        };
        if self.active.is_some() {
            return Err(failed());
        }
        let successor = browser::recovery::next_binding(request.binding).map_err(|_| failed())?;
        self.active = Some(Attempt {
            original: request.binding,
            successor,
            until_us: request.until_us,
            configuration_sent: false,
            configured: false,
            frame: None,
            decoded: false,
        });
        Ok(Some(request))
    }

    pub(super) fn announce(&mut self, until_us: u64, now: u64) -> io::Result<decoder::Binding> {
        self.check(now)?;
        let attempt = self.active.as_mut().ok_or_else(failed)?;
        if attempt.configuration_sent || until_us <= now || until_us > attempt.until_us {
            return Err(failed());
        }
        attempt.until_us = until_us;
        attempt.configuration_sent = true;
        Ok(attempt.successor)
    }

    pub(super) fn acknowledge(
        &mut self,
        bytes: &[u8],
        limits: &fr_core::limits::ProtocolLimits,
        now: u64,
    ) -> io::Result<()> {
        self.check(now)?;
        let attempt = self.active.as_mut().ok_or_else(failed)?;
        if !attempt.configuration_sent {
            return Err(failed());
        }
        match decoder::decode(
            bytes,
            attempt.successor,
            limits,
            Direction::ViewerToHost,
            Delivery::Reliable,
        )
        .map_err(|_| failed())?
        {
            decoder::Message::Configured if !attempt.configured => attempt.configured = true,
            decoder::Message::FirstDecoded { frame, .. }
                if attempt.configured && attempt.frame == Some(frame) && !attempt.decoded =>
            {
                attempt.decoded = true;
            }
            _ => return Err(failed()),
        }
        Ok(())
    }

    pub(super) fn configured(&self, now: u64) -> io::Result<bool> {
        self.check(now)?;
        Ok(self.active.as_ref().ok_or_else(failed)?.configured)
    }

    pub(super) fn ready_for_frame(
        &self,
        credit: &fr_transport::wss::ReceiverCreditWindow,
        now: u64,
    ) -> io::Result<bool> {
        Ok(self.configured(now)?
            && credit.outstanding_bytes() == 0
            && credit.outstanding_frames() == 0)
    }

    pub(super) fn expect_frame(&mut self, frame: u64, now: u64) -> io::Result<()> {
        self.check(now)?;
        let attempt = self.active.as_mut().ok_or_else(failed)?;
        if !attempt.configured || attempt.frame.replace(frame).is_some() {
            return Err(failed());
        }
        Ok(())
    }

    pub(super) fn finish(&mut self, now: u64) -> io::Result<bool> {
        self.check(now)?;
        if !self.active.as_ref().ok_or_else(failed)?.decoded {
            return Ok(false);
        }
        self.active = None;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
