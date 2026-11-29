//! Deterministic raw-capture admission pacing, not a bandwidth estimator.
//!
//! Actual source-work age, transport enqueue pressure and capture credit remain
//! distinct. Unknown/idle samples cannot justify an upward probe. No action here
//! changes codec parameters, discards encoded references or extends a deadline.

use crate::quality::WorkstationProfile;

const PRESSURE_DWELL_US: u64 = 100_000;
/// Motion gives the bitrate controller one bounded opportunity to reduce
/// sender load before reducing cadence. This never delays source/receiver rescue.
const MOTION_SEND_DWELL_US: u64 = 250_000;
const RECEIVER_RESCUE_DWELL_US: u64 = 1_000_000;
const REDUCE_DWELL_US: u64 = 250_000;
const PROBE_DWELL_US: u64 = 2_000_000;
const IDLE_DWELL_US: u64 = 1_000_000;
const MAX_SAMPLE_GAP_US: u64 = 100_000;
pub const SOURCE_EVIDENCE_US: u64 = 250_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidPolicy,
    InvalidObservation,
    ClockRegression,
    Closed,
}
/// Microseconds on ONE host's monotonic clock. The minimum must also satisfy the
/// configured encoder's frame-rate ceiling, checked by the native stream owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub minimum_interval_us: u64,
    pub maximum_interval_us: u64,
}
impl Policy {
    fn validate(self) -> Result<(), Error> {
        if self.minimum_interval_us < 1_000
            || self.minimum_interval_us > self.maximum_interval_us
            || self.maximum_interval_us > 1_000_000
            || (self.maximum_interval_us > 200_000
                && self.minimum_interval_us != self.maximum_interval_us)
        {
            return Err(Error::InvalidPolicy);
        }
        Ok(())
    }
    fn conservative(self) -> u64 {
        (self.minimum_interval_us * 2).min(self.maximum_interval_us)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Unknown,
    Ready,
    Blocked,
}
/// An actual conditional capture's original observation time, NEVER receipt or
/// heartbeat time. `changed=false` means verified unchanged, not missing output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observation {
    pub at_us: u64,
    pub changed: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    pub now_us: u64,
    /// Queued + executing + uncollected source work, not encoder-only latency.
    /// A recently completed operation may be retained for `SOURCE_EVIDENCE_US`.
    pub source_work_us: Option<u64>,
    /// Actual enqueue outcome. Accepted is NOT delivered or measured capacity.
    pub send: Availability,
    /// Credit for another maximal encoded result, including reference retention.
    pub capture_credit: Availability,
    pub observation: Option<Observation>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Active,
    Idle,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Hold,
    SourceWork,
    SendAdmission,
    CaptureCredit,
    ReceiverBacklog,
    DecoderWork,
    HeadroomProbe,
    VerifiedIdle,
    ChangedAfterIdle,
    EvidenceGap,
}
/// Optional remote evidence. Unnegotiated peers retain local-only behavior;
/// negotiated peers without a timely solicited sample cannot justify a probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiverEvidence {
    Unobserved,
    Unknown,
    Measured(fr_wire::receiver_metrics::Load),
}
/// Bounded content-free decision evidence. Elapsed durations expose the dwell
/// evidence; replaying the same ordered samples produces exactly the same reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub sample: Sample,
    pub previous_interval_us: u64,
    pub interval_us: u64,
    pub mode: Mode,
    pub reason: Reason,
    pub pressure_us: [u64; 3],
    pub headroom_us: u64,
    pub receiver: ReceiverEvidence,
    pub receiver_pressure_us: [u64; 2],
}
/// Fixed-size state and bounded adjustment history. Callers may export reports through
/// their own bounded diagnostic sink; this controller never retains media.
#[derive(Debug)]
pub struct Controller {
    policy: Policy,
    profile: WorkstationProfile,
    interval: u64,
    // None is the explicitly enabled adaptive policy. Default native rescue
    // stays dormant at the configured cadence until sustained receiver proof.
    receiver_rescue: Option<bool>,
    last_now: Option<u64>,
    adjusted: Option<u64>,
    busy_since: [Option<u64>; 3],
    receiver_busy_at: [Option<u64>; 2],
    receiver_evidence_us: [u64; 2],
    receiver_previous_busy: [bool; 2],
    headroom_since: Option<u64>,
    headroom_evidence_us: u64,
    headroom_previous_ready: bool,
    source: Option<Observation>,
    unchanged_since: Option<u64>,
    mode: Mode,
    // Losing current source evidence ends the Idle classification, but does
    // not erase why cadence was reduced. Only a fresh change may consume this
    // conservative wake opportunity; missing evidence cannot accelerate work.
    idle_pending_wake: bool,
    closed: bool,
    report: Option<Report>,
    decisions: [Option<Report>; 16],
    decision_next: usize,
}
impl Controller {
    pub fn new(policy: Policy) -> Result<Self, Error> {
        Self::new_with_profile(policy, WorkstationProfile::Auto)
    }
    /// Choose the local workstation preference for this original capture owner.
    /// Motion gives local sender pressure a bounded bitrate-first opportunity;
    /// all profiles retain the same source, capture-credit and receiver limits.
    /// A profile never changes the configured cadence ceiling or source lifetime.
    pub fn new_with_profile(policy: Policy, profile: WorkstationProfile) -> Result<Self, Error> {
        policy.validate()?;
        Ok(Self {
            policy,
            profile,
            interval: policy.conservative(),
            receiver_rescue: None,
            last_now: None,
            adjusted: None,
            busy_since: [None; 3],
            receiver_busy_at: [None; 2],
            receiver_evidence_us: [0; 2],
            receiver_previous_busy: [false; 2],
            headroom_since: None,
            headroom_evidence_us: 0,
            headroom_previous_ready: false,
            source: None,
            unchanged_since: None,
            mode: Mode::Active,
            idle_pending_wake: false,
            closed: false,
            report: None,
            decisions: [None; 16],
            decision_next: 0,
        })
    }
    /// Preserve the configured cadence until one second of measured receiver
    /// pressure accumulates. Unknown intervals contribute no time and retain
    /// only the existing bounded grace; local pressure alone cannot engage it.
    /// Once engaged, bounded reductions and measured probes return to the
    /// baseline before this policy becomes dormant again. Query validity,
    /// source deadlines and recovery budgets are never changed here.
    pub fn for_receiver_overload(policy: Policy) -> Result<Self, Error> {
        let mut controller = Self::new(policy)?;
        controller.interval = policy.minimum_interval_us;
        controller.receiver_rescue = Some(false);
        Ok(controller)
    }
    /// Receiver rescue must not opt its owner into local-pressure bitrate
    /// adaptation. The owner's existing path bitrate controller stays separate.
    pub const fn is_receiver_rescue(&self) -> bool {
        self.receiver_rescue.is_some()
    }
    pub const fn policy(&self) -> Policy {
        self.policy
    }
    pub const fn profile(&self) -> WorkstationProfile {
        self.profile
    }
    pub const fn interval_us(&self) -> u64 {
        self.interval
    }
    pub const fn report(&self) -> Option<Report> {
        self.report
    }
    /// Last sixteen adjustments in chronological order, without heap allocation.
    pub fn decisions(&self) -> impl Iterator<Item = &Report> {
        (0..self.decisions.len()).filter_map(move |i| {
            self.decisions[(self.decision_next + i) % self.decisions.len()].as_ref()
        })
    }
    /// Known receiver counterevidence clears only remote overload dwell. A
    /// shared owner may need this even when no whole viewer can justify a probe.
    /// Local pressure, headroom, cadence and the adjustment cooldown survive.
    pub fn reset_receiver_pressure(&mut self) {
        self.receiver_busy_at = [None; 2];
        self.receiver_evidence_us = [0; 2];
        self.receiver_previous_busy = [false; 2];
    }
    /// A source/view membership or generation boundary invalidates remote dwell
    /// AND probe evidence that included the previous receiver's reports. The
    /// native source/local pressure history, interval and cooldown are retained.
    pub fn reset_receiver_evidence(&mut self) {
        self.reset_receiver_pressure();
        self.reset_headroom();
    }
    /// Clear source, local and receiver measurements at a recovery boundary.
    /// The original cadence, adjustment dwell and conservative idle-wake
    /// opportunity survive. This changes scheduling evidence only, never source
    /// ownership, observation authority or a capture's original deadline.
    pub fn reset_source_evidence(&mut self) {
        self.reset_evidence();
        self.source = None;
        self.mode = Mode::Active;
    }
    pub fn update(&mut self, sample: Sample) -> Result<Report, Error> {
        self.update_with_receiver(sample, ReceiverEvidence::Unobserved)
    }
    pub fn update_with_receiver(
        &mut self,
        sample: Sample,
        receiver: ReceiverEvidence,
    ) -> Result<Report, Error> {
        if self.closed {
            return Err(Error::Closed);
        }
        match self.update_inner(sample, receiver) {
            Ok(report) => {
                self.report = Some(report);
                if report.reason != Reason::Hold {
                    self.decisions[self.decision_next] = Some(report);
                    self.decision_next = (self.decision_next + 1) % self.decisions.len();
                }
                Ok(report)
            }
            Err(error) => {
                self.closed = true;
                Err(error)
            }
        }
    }
    fn update_inner(&mut self, s: Sample, receiver: ReceiverEvidence) -> Result<Report, Error> {
        let previous = self.interval;
        if self.last_now.is_some_and(|t| s.now_us < t) {
            return Err(Error::ClockRegression);
        }
        let gap = self
            .last_now
            .is_some_and(|t| s.now_us - t > MAX_SAMPLE_GAP_US);
        self.last_now = Some(s.now_us);
        let mut reason = Reason::Hold;
        if gap {
            self.reset_evidence();
            self.mode = Mode::Active;
            // A delayed service turn invalidates accumulated measurements; it
            // does not prove persistent overload or a changed network path.
            // Keep the last operating point and its actual adjustment clock.
            // Fresh pressure still has to meet its dwell, and a probe needs
            // entirely new headroom. Cold start and wake from verified idle
            // retain their separate conservative policies below.
            reason = Reason::EvidenceGap;
        }
        if self
            .source
            .is_some_and(|o| s.now_us - o.at_us > SOURCE_EVIDENCE_US)
        {
            self.unchanged_since = None;
            if self.mode == Mode::Idle {
                self.mode = Mode::Active;
                reason = Reason::EvidenceGap;
            }
        }
        let changed = self.observe(s.observation, s.now_us)?;
        let (pressure, pressure_us) = self.track_pressure(s);
        let (remote, receiver_ready, receiver_pressure_us) =
            self.track_receiver(receiver, s.now_us);
        let dormant = self.receiver_rescue == Some(false);
        let fresh = self
            .source
            .is_some_and(|o| s.now_us - o.at_us <= SOURCE_EVIDENCE_US);
        let idle = !dormant
            && fresh
            && self.source.is_some_and(|o| {
                !o.changed
                    && self
                        .unchanged_since
                        .is_some_and(|t| o.at_us - t >= IDLE_DWELL_US)
            });
        if !dormant && changed && fresh && self.idle_pending_wake {
            self.mode = Mode::Active;
            self.idle_pending_wake = false;
            // Wake is conservative, never an optimistic probe through pressure.
            if !pressure.contains(&true) && !remote.contains(&true) {
                self.interval = self.policy.conservative();
            }
            self.adjusted = Some(s.now_us);
            self.reset_headroom();
            reason = Reason::ChangedAfterIdle;
        } else if idle && self.mode != Mode::Idle {
            self.mode = Mode::Idle;
            self.idle_pending_wake = true;
            self.interval = self.policy.maximum_interval_us;
            self.adjusted = Some(s.now_us);
            self.reset_headroom();
            reason = Reason::VerifiedIdle;
        }
        let headroom = receiver_ready
            && (!self.is_receiver_rescue() || matches!(receiver, ReceiverEvidence::Measured(_)))
            && fresh
            && !idle
            && self.mode == Mode::Active
            && s.source_work_us
                .is_some_and(|work| work <= self.interval * 3 / 4)
            && s.send == Availability::Ready
            && s.capture_credit == Availability::Ready;
        // A short outstanding source operation can make credit unknown or let
        // the previous source observation expire. Neither is positive evidence
        // or known pressure. Pause measured headroom under its original 100 ms
        // grace; stale source evidence never contributes time or permits a probe.
        // Resetting at the 250 ms source boundary would strand a 200 ms cadence
        // whenever a new capture is briefly late, even after overload has ended.
        let uncertain = !remote.contains(&true)
            && !idle
            && self.mode == Mode::Active
            && s.source_work_us
                .is_none_or(|work| work <= self.interval * 3 / 4)
            && s.send != Availability::Blocked
            && s.capture_credit != Availability::Blocked;
        let headroom_us = if dormant {
            0
        } else {
            self.track_headroom(s.now_us, headroom, uncertain)
        };
        if !dormant && reason == Reason::Hold && self.mode == Mode::Active {
            reason = self.adjust_for_load(s.now_us, pressure_us, receiver_pressure_us, headroom_us);
        }
        reason = self.adjust_rescue(s.now_us, receiver_pressure_us, reason);
        Ok(Report {
            sample: s,
            previous_interval_us: previous,
            interval_us: self.interval,
            mode: self.mode,
            reason,
            pressure_us,
            headroom_us,
            receiver,
            receiver_pressure_us,
        })
    }
    fn adjust_rescue(&mut self, now: u64, pressure_us: [u64; 2], reason: Reason) -> Reason {
        if self.receiver_rescue == Some(false) {
            if let Some(index) = pressure_us
                .iter()
                .position(|&duration| duration >= RECEIVER_RESCUE_DWELL_US)
                && self.interval < self.policy.maximum_interval_us
            {
                self.receiver_rescue = Some(true);
                self.interval = (self.interval * 2).min(self.policy.maximum_interval_us);
                self.adjusted = Some(now);
                self.reset_headroom();
                return [Reason::ReceiverBacklog, Reason::DecoderWork][index];
            }
        } else if self.receiver_rescue == Some(true)
            && reason == Reason::HeadroomProbe
            && self.interval == self.policy.minimum_interval_us
        {
            self.receiver_rescue = Some(false);
            self.idle_pending_wake = false;
            self.reset_receiver_evidence();
        }
        reason
    }
    fn track_receiver(
        &mut self,
        receiver: ReceiverEvidence,
        now_us: u64,
    ) -> ([bool; 2], bool, [u64; 2]) {
        let (remote, receiver_ready) = match receiver {
            ReceiverEvidence::Unobserved => ([false; 2], true),
            ReceiverEvidence::Unknown => ([false; 2], false),
            ReceiverEvidence::Measured(load) => (
                [
                    load.retained_pictures > 1,
                    load.work_us.is_some_and(|n| n >= self.interval),
                ],
                !load.decoding
                    && load.retained_pictures <= 1
                    && load.work_us.is_some_and(|n| n <= self.interval * 3 / 4),
            ),
        };
        let unknown = matches!(receiver, ReceiverEvidence::Unknown);
        let mut receiver_pressure_us = [0; 2];
        for (i, busy) in remote.into_iter().enumerate() {
            if self.receiver_busy_at[i].is_some_and(|last| now_us - last > MAX_SAMPLE_GAP_US) {
                self.receiver_busy_at[i] = None;
                self.receiver_evidence_us[i] = 0;
                self.receiver_previous_busy[i] = false;
            }
            if busy {
                if self.receiver_previous_busy[i]
                    && let Some(last) = self.receiver_busy_at[i]
                {
                    self.receiver_evidence_us[i] =
                        self.receiver_evidence_us[i].saturating_add(now_us - last);
                }
                self.receiver_busy_at[i] = Some(now_us);
                self.receiver_previous_busy[i] = true;
                receiver_pressure_us[i] = self.receiver_evidence_us[i];
            } else if unknown {
                // A bounded query/reply gap pauses measured pressure; neither
                // edge beside Unknown counts, and Unknown cannot reduce cadence.
                self.receiver_previous_busy[i] = false;
            } else {
                self.receiver_busy_at[i] = None;
                self.receiver_evidence_us[i] = 0;
                self.receiver_previous_busy[i] = false;
            }
        }
        (remote, receiver_ready, receiver_pressure_us)
    }
    fn adjust_for_load(
        &mut self,
        now_us: u64,
        pressure_us: [u64; 3],
        receiver_pressure_us: [u64; 2],
        headroom_us: u64,
    ) -> Reason {
        let since_adjust = self.adjusted.map_or(u64::MAX, |t| now_us - t);
        if let Some(index) = pressure_us
            .iter()
            .chain(receiver_pressure_us.iter())
            .enumerate()
            .find_map(|(index, &duration)| {
                let dwell = if index == 1 && self.profile == WorkstationProfile::Motion {
                    MOTION_SEND_DWELL_US
                } else {
                    PRESSURE_DWELL_US
                };
                (duration >= dwell).then_some(index)
            })
            && since_adjust >= REDUCE_DWELL_US
            && self.interval < self.policy.maximum_interval_us
        {
            self.interval = (self.interval * 2).min(self.policy.maximum_interval_us);
            self.adjusted = Some(now_us);
            self.reset_headroom();
            return [
                Reason::SourceWork,
                Reason::SendAdmission,
                Reason::CaptureCredit,
                Reason::ReceiverBacklog,
                Reason::DecoderWork,
            ][index];
        } else if headroom_us >= PROBE_DWELL_US
            && since_adjust >= PROBE_DWELL_US
            && self.interval > self.policy.minimum_interval_us
        {
            self.interval =
                (self.interval - self.interval.div_ceil(8)).max(self.policy.minimum_interval_us);
            self.adjusted = Some(now_us);
            self.reset_headroom();
            self.headroom_since = Some(now_us);
            self.headroom_previous_ready = true;
            return Reason::HeadroomProbe;
        }
        Reason::Hold
    }
    fn reset_headroom(&mut self) {
        self.headroom_since = None;
        self.headroom_evidence_us = 0;
        self.headroom_previous_ready = false;
    }
    fn track_headroom(&mut self, now: u64, ready: bool, uncertain: bool) -> u64 {
        if self
            .headroom_since
            .is_some_and(|last| now - last > MAX_SAMPLE_GAP_US)
        {
            self.reset_headroom();
        }
        if ready {
            if self.headroom_previous_ready
                && let Some(last) = self.headroom_since
            {
                self.headroom_evidence_us = self.headroom_evidence_us.saturating_add(now - last);
            }
            self.headroom_since = Some(now);
            self.headroom_previous_ready = true;
        } else if uncertain {
            // Neither edge adjacent to an unknown interval is counted.
            self.headroom_previous_ready = false;
        } else {
            self.reset_headroom();
        }
        if ready { self.headroom_evidence_us } else { 0 }
    }
    fn track_pressure(&mut self, s: Sample) -> ([bool; 3], [u64; 3]) {
        let pressure = [
            s.source_work_us.is_some_and(|work| work >= self.interval),
            s.send == Availability::Blocked,
            s.capture_credit == Availability::Blocked,
        ];
        let mut pressure_us = [0; 3];
        for (index, busy) in pressure.into_iter().enumerate() {
            if busy {
                let start = self.busy_since[index].get_or_insert(s.now_us);
                pressure_us[index] = s.now_us - *start;
            } else {
                self.busy_since[index] = None;
            }
        }
        (pressure, pressure_us)
    }
    fn observe(&mut self, incoming: Option<Observation>, now: u64) -> Result<bool, Error> {
        let Some(o) = incoming else { return Ok(false) };
        if o.at_us > now
            || self.source.is_some_and(|old| {
                o.at_us < old.at_us || (o.at_us == old.at_us && o.changed != old.changed)
            })
        {
            return Err(Error::InvalidObservation);
        }
        if self.source == Some(o) {
            return Ok(false);
        }
        self.source = Some(o);
        if o.changed || now - o.at_us > SOURCE_EVIDENCE_US {
            self.unchanged_since = None;
        } else {
            self.unchanged_since.get_or_insert(o.at_us);
        }
        Ok(o.changed)
    }
    fn reset_evidence(&mut self) {
        self.busy_since = [None; 3];
        self.reset_receiver_pressure();
        self.reset_headroom();
        self.unchanged_since = None;
    }
}
