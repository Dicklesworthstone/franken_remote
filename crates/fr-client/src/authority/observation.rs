//! The confirmed lifetime of one original observation grant. A challenge is
//! an offer, not a renewal receipt. Only its valid successor proves that the
//! host consumed the preceding response while that observation remained live.
//! Receiving media, enqueueing a response, or improving clock correlation does
//! not extend the confirmed grant. This policy never grants input authority.
use fr_media::freshness::ClockCorrelation;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidGrant,
    InvalidChallenge,
    InvalidState,
    Clock,
    Expired,
}

#[derive(Clone, Copy)]
struct Pending {
    nonce: u128,
    host_until: u64,
    queued: bool,
}

/// Bind this non-cloneable owner to the original authenticated session. Before
/// the first measured correlation, the containing adapter MUST retain its
/// original startup deadline and withhold media/presentation authority. Raw
/// host timestamps are never compared with the client's unrelated clock.
pub struct ConfirmedObservation {
    host_until: u64,
    local_until: Option<u64>,
    pending: Option<Pending>,
    last_now: u64,
    failure: Option<Error>,
}

impl ConfirmedObservation {
    pub fn new(host_until_us: u64, now_us: u64) -> Result<Self, Error> {
        if host_until_us == 0 {
            return Err(Error::InvalidGrant);
        }
        Ok(Self {
            host_until: host_until_us,
            local_until: None,
            pending: None,
            last_now: now_us,
            failure: None,
        })
    }

    /// The first terminal error. Later clock samples or challenges cannot
    /// revive this owner or replace the reason it stopped.
    pub const fn failure(&self) -> Option<Error> {
        self.failure
    }

    /// The already selected conservative local fence, when correlated. This
    /// historical bound does not by itself prove that the owner is still live.
    pub const fn local_deadline_us(&self) -> Option<u64> {
        self.local_until
    }

    fn fail<T>(&mut self, error: Error) -> Result<T, Error> {
        Err(*self.failure.get_or_insert(error))
    }

    pub fn check(&mut self, clock: Option<ClockCorrelation>, now_us: u64) -> Result<(), Error> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        if now_us < self.last_now {
            return self.fail(Error::Clock);
        }
        self.last_now = now_us;
        // A fresher sample cannot resurrect or lengthen the previously chosen
        // local fence for this same confirmed host deadline.
        if self.local_until.is_some_and(|until| now_us >= until) {
            return self.fail(Error::Expired);
        }
        if let Some(clock) = clock {
            let Ok(until) = clock.deadline_lower_us(self.host_until, now_us) else {
                return self.fail(Error::Clock);
            };
            self.local_until = Some(self.local_until.map_or(until, |old| old.min(until)));
            if now_us >= until {
                return self.fail(Error::Expired);
            }
        } else if self.local_until.is_some() {
            return self.fail(Error::Clock);
        }
        Ok(())
    }

    /// Accept only a decoded observation challenge from the original bound
    /// reliable host control stream, after checking that response storage is
    /// available. A valid successor confirms its preceding offer, never itself.
    pub fn challenge(
        &mut self,
        nonce: u128,
        offered_host_until_us: u64,
        clock: Option<ClockCorrelation>,
        now_us: u64,
    ) -> Result<(), Error> {
        self.check(clock, now_us)?;
        if nonce == 0 || offered_host_until_us < self.host_until {
            return self.fail(Error::InvalidChallenge);
        }
        if let Some(previous) = self.pending {
            if !previous.queued
                || previous.nonce == nonce
                || offered_host_until_us <= previous.host_until
            {
                return self.fail(Error::InvalidChallenge);
            }
            // The host permits only one outstanding challenge. It can issue
            // this successor only after consuming the preceding response.
            // Equal confirmation keeps the original minimum local fence even
            // if correlation has improved in the meantime.
            if previous.host_until > self.host_until {
                self.host_until = previous.host_until;
                self.local_until = None;
            }
            self.check(clock, now_us)?;
        }
        self.pending = Some(Pending {
            nonce,
            host_until: offered_host_until_us,
            queued: false,
        });
        Ok(())
    }

    /// Record transport acceptance of the exact original response. This is
    /// evidence of local custody only; it does not confirm host renewal.
    pub fn response_queued(
        &mut self,
        nonce: u128,
        clock: Option<ClockCorrelation>,
        now_us: u64,
    ) -> Result<(), Error> {
        self.check(clock, now_us)?;
        match self.pending.as_mut() {
            Some(pending) if pending.nonce == nonce && !pending.queued => {
                pending.queued = true;
                Ok(())
            }
            _ => self.fail(Error::InvalidState),
        }
    }
}
