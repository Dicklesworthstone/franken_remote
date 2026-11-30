//! The original observation's confirmed host-clock lifetime. A challenge is a
//! renewal offer, not a renewal receipt: only the next challenge proves that
//! the host consumed the preceding response. Neither receiving media, sending
//! a response nor refreshing clock correlation grants another lifetime.
use super::Error;
use fr_media::freshness::ClockCorrelation;

#[derive(Clone, Copy)]
struct Pending {
    nonce: u128,
    host_until: u64,
    queued: bool,
}

pub(super) struct Observation {
    host_until: u64,
    local_until: Option<u64>,
    pending: Option<Pending>,
    last_now: u64,
}

impl Observation {
    pub(super) fn new(host_until: u64, now: u64) -> Result<Self, Error> {
        if host_until == 0 {
            return Err(Error::InvalidControl);
        }
        Ok(Self {
            host_until,
            local_until: None,
            pending: None,
            last_now: now,
        })
    }

    pub(super) fn check(&mut self, clock: Option<ClockCorrelation>, now: u64) -> Result<(), Error> {
        if now < self.last_now {
            return Err(Error::InvalidClock);
        }
        self.last_now = now;
        // A fresher clock sample cannot resurrect or lengthen an already
        // selected local fence for this same confirmed host deadline.
        if self.local_until.is_some_and(|until| now >= until) {
            return Err(Error::ObservationExpired);
        }
        if let Some(clock) = clock {
            let until = clock
                .deadline_lower_us(self.host_until, now)
                .map_err(|_| Error::InvalidClock)?;
            self.local_until = Some(self.local_until.map_or(until, |old| old.min(until)));
            if now >= until {
                return Err(Error::ObservationExpired);
            }
        } else if self.local_until.is_some() {
            return Err(Error::InvalidClock);
        }
        // Before the first correlation, the adapter's original startup bound
        // remains in force and no decoder may be configured (it needs a view
        // tracker). An unrelated host clock value is never a local deadline.
        Ok(())
    }

    pub(super) fn challenge(
        &mut self,
        nonce: u128,
        host_until: u64,
        clock: Option<ClockCorrelation>,
        now: u64,
    ) -> Result<(), Error> {
        self.check(clock, now)?;
        if nonce == 0 || host_until < self.host_until {
            return Err(Error::InvalidControl);
        }
        if let Some(previous) = self.pending {
            if !previous.queued || previous.nonce == nonce || host_until <= previous.host_until {
                return Err(Error::InvalidControl);
            }
            // The host has one outstanding challenge. It can issue this
            // successor only after consuming our preceding response while
            // observation remained live. Confirm only that preceding offer,
            // never the new one merely because its bytes arrived.
            if previous.host_until > self.host_until {
                self.host_until = previous.host_until;
                self.local_until = None;
            }
            self.check(clock, now)?;
        }
        self.pending = Some(Pending {
            nonce,
            host_until,
            queued: false,
        });
        Ok(())
    }

    pub(super) fn response_queued(
        &mut self,
        nonce: u128,
        clock: Option<ClockCorrelation>,
        now: u64,
    ) -> Result<(), Error> {
        self.check(clock, now)?;
        let pending = self.pending.as_mut().ok_or(Error::InvalidState)?;
        if pending.nonce != nonce || pending.queued {
            return Err(Error::InvalidState);
        }
        pending.queued = true;
        Ok(())
    }
}
