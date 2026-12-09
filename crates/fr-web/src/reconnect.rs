//! One explicit browser viewing intent and its bounded loss episodes. The owner
//! survives original adapter disposal and retains no session, media or authority.
use fr_client::session::ReconnectPolicy;

const BACKOFF: ReconnectPolicy = ReconnectPolicy {
    initial_backoff_us: 250_000,
    max_backoff_us: 2_000_000,
    backoff_factor: 2,
    max_attempts: Some(5),
};
const EPISODE_US: u64 = 60_000_000;
const STABLE_US: u64 = 10_000_000;
// The active page projects the original Rust view state every 100 ms. A gap
// of over one second cannot prove uninterrupted fresh viewing in a throttled tab.
const MAX_SAMPLE_GAP_US: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Loss {
    AbnormalClose,
    HostBusy,
    Terminal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Active,
    Waiting,
    Retry,
    Expired,
    Exhausted,
    InvalidClock,
    Stopped,
}
impl Status {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Waiting => "waiting",
            Self::Retry => "retry",
            Self::Expired => "expired",
            Self::Exhausted => "exhausted",
            Self::InvalidClock => "invalid_clock",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Connecting,
    Viewed,
    Waiting { after: u64 },
    Ended(Status),
}

#[derive(Clone, Copy)]
struct Episode {
    until: u64,
    retries: u32,
}

pub struct Reconnect {
    serial: u32,
    phase: Phase,
    episode: Option<Episode>,
    last_now: Option<u64>,
    fresh_run: Option<(u64, u64)>,
}

impl Default for Reconnect {
    fn default() -> Self {
        Self::new()
    }
}

impl Reconnect {
    pub const fn new() -> Self {
        Self {
            serial: 0,
            phase: Phase::Connecting,
            episode: None,
            last_now: None,
            fresh_run: None,
        }
    }

    pub const fn serial(&self) -> u32 {
        self.serial
    }

    pub fn retries(&self) -> u32 {
        self.episode.map_or(0, |episode| episode.retries)
    }

    #[must_use]
    pub const fn owns(&self, serial: u32) -> bool {
        self.serial == serial && matches!(self.phase, Phase::Connecting | Phase::Viewed)
    }

    pub fn cancel(&mut self) {
        self.end(Status::Stopped);
    }

    pub fn invalid_clock(&mut self) -> Status {
        self.end(Status::InvalidClock)
    }

    fn end(&mut self, reason: Status) -> Status {
        if let Phase::Ended(old) = self.phase {
            return old;
        }
        self.phase = Phase::Ended(reason);
        self.fresh_run = None;
        reason
    }

    fn clock(&mut self, now: u64) -> bool {
        if self.last_now.is_some_and(|last| now < last) {
            self.invalid_clock();
            return false;
        }
        self.last_now = Some(now);
        true
    }

    fn expired(&self, now: u64) -> bool {
        self.episode.is_some_and(|episode| now >= episode.until)
    }

    /// Sample only the current connection adapter's confirmed fresh view.
    /// A timer, successful handshake or native decoder alone supplies no sample.
    pub fn viewing(&mut self, serial: u32, now: u64) -> bool {
        if !self.owns(serial) || !self.clock(now) {
            return false;
        }
        if matches!(self.phase, Phase::Connecting) && self.expired(now) {
            self.end(Status::Expired);
            return false;
        }
        self.phase = Phase::Viewed;
        if self.episode.is_some() {
            let start = self
                .fresh_run
                .filter(|(_, last)| now - last <= MAX_SAMPLE_GAP_US)
                .map_or(now, |(start, _)| start);
            if now - start >= STABLE_US {
                self.episode = None;
                self.fresh_run = None;
            } else {
                self.fresh_run = Some((start, now));
            }
        }
        true
    }

    /// An active decoder can temporarily lose current-view evidence. Keep its
    /// original attempt, but discard any partial run toward a fresh episode.
    pub fn unverified(&mut self, serial: u32, now: u64) -> bool {
        if !self.owns(serial) || !self.clock(now) {
            return false;
        }
        self.fresh_run = None;
        if matches!(self.phase, Phase::Connecting) && self.expired(now) {
            self.end(Status::Expired);
            return false;
        }
        true
    }

    /// A busy bootstrap may retry only inside an already-open loss episode.
    /// Only actual abnormal transport loss after real viewing opens an episode.
    pub fn loss(&mut self, serial: u32, reason: Loss, now: u64) -> bool {
        if !self.owns(serial) || !self.clock(now) {
            return false;
        }
        let eligible = match reason {
            Loss::AbnormalClose => matches!(self.phase, Phase::Viewed) || self.episode.is_some(),
            Loss::HostBusy => matches!(self.phase, Phase::Connecting) && self.episode.is_some(),
            Loss::Terminal => false,
        };
        if !eligible {
            self.end(Status::Stopped);
            return false;
        }
        if self.expired(now) {
            self.end(Status::Expired);
            return false;
        }
        if self.episode.is_none() {
            let Some(until) = now.checked_add(EPISODE_US) else {
                self.invalid_clock();
                return false;
            };
            self.episode = Some(Episode { until, retries: 0 });
        }
        let next = self.retries() + 1;
        if !BACKOFF.can_retry(next) {
            self.end(Status::Exhausted);
            return false;
        }
        let Some(after) = now.checked_add(BACKOFF.compute_backoff(next)) else {
            self.invalid_clock();
            return false;
        };
        self.phase = Phase::Waiting { after };
        self.fresh_run = None;
        true
    }

    /// The boundary reports readiness only after original-resource disposal and
    /// while the browser has no known offline state. Neither wait spends a
    /// retry or moves the original deadline. Backoff must also have elapsed.
    pub fn poll(&mut self, ready_for_attempt: bool, now: u64) -> Status {
        if let Phase::Ended(reason) = self.phase {
            return reason;
        }
        if !self.clock(now) {
            return Status::InvalidClock;
        }
        if !matches!(self.phase, Phase::Viewed) && self.expired(now) {
            return self.end(Status::Expired);
        }
        let Phase::Waiting { after } = self.phase else {
            return Status::Active;
        };
        if !ready_for_attempt || now < after {
            return Status::Waiting;
        }
        let Some(serial) = self.serial.checked_add(1) else {
            return self.end(Status::Exhausted);
        };
        let Some(episode) = self.episode.as_mut() else {
            return self.end(Status::Stopped);
        };
        episode.retries += 1;
        self.serial = serial;
        self.phase = Phase::Connecting;
        Status::Retry
    }
}

#[cfg(test)]
mod tests;
