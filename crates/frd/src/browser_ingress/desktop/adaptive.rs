//! Raw capture admission for one original browser source. Resource disposal,
//! socket writes and actual source observations remain different evidence.
//! The common deterministic controllers own cadence and optional bitrate;
//! this adapter records the bounded lifetime of production measurements.
use crate::media::CaptureUpdate;
use fr_media::{
    bitrate,
    pacing::{self, Availability, Controller, Observation, Sample},
    quality::WorkstationProfile,
    worker::Configuration,
};
use std::io;

const SEND_EVIDENCE_US: u64 = 100_000;

#[derive(Debug)]
pub(super) struct CapturePacing {
    controller: Controller,
    bitrate: Option<bitrate::Controller>,
    bitrate_capture: Option<bitrate::Capture>,
    in_flight: Option<u64>,
    last_work: Option<(u64, u64)>,
    observation: Option<Observation>,
    send: Option<(u64, Availability)>,
    last_now: Option<u64>,
    failed: bool,
}

impl CapturePacing {
    pub(super) fn new(
        configuration: Configuration,
        profile: WorkstationProfile,
    ) -> io::Result<Self> {
        if configuration.fps == 0 {
            return Err(failed());
        }
        let minimum_interval_us = 1_000_000_u64.div_ceil(u64::from(configuration.fps));
        let controller = Controller::new_with_profile(
            pacing::Policy {
                minimum_interval_us,
                maximum_interval_us: minimum_interval_us.max(200_000),
            },
            profile,
        )
        .map_err(|_| failed())?;
        let bitrate = configuration
            .backend
            .accepts_rate_capture()
            .then(|| bitrate::Controller::new_with_profile(configuration.bitrate, profile))
            .transpose()
            .map_err(|_| failed())?;
        Ok(Self {
            controller,
            bitrate,
            bitrate_capture: None,
            in_flight: None,
            last_work: None,
            observation: None,
            send: None,
            last_now: None,
            failed: false,
        })
    }

    pub(super) const fn interval_us(&self) -> u64 {
        self.controller.interval_us()
    }

    #[cfg(test)]
    pub(super) fn test_report(&self) -> pacing::Report {
        self.controller.report().expect("sampled capture policy")
    }

    /// Begin one original native operation, before polling its capture future.
    /// A capable backend receives this explicit rate even when it is unchanged:
    /// the command can withdraw a target previously deferred by the same worker.
    /// Neither a parked send nor returning browser credit can restart its age.
    pub(super) fn start_capture(&mut self, now_us: u64) -> io::Result<Option<u32>> {
        self.clock(now_us)?;
        if self.in_flight.is_some() || self.bitrate_capture.is_some() {
            return Err(failed());
        }
        self.bitrate_capture = self
            .bitrate
            .as_mut()
            .map(bitrate::Controller::begin_capture)
            .transpose()
            .map_err(|_| {
                self.failed = true;
                failed()
            })?;
        self.in_flight = Some(now_us);
        Ok(self.bitrate_capture.map(bitrate::Capture::bitrate))
    }

    /// Record native completion before waiting on network/resource admission.
    /// Requested rates become applied only through the original worker's
    /// readback and a real IDR when the rate changed. A skipped result retires
    /// native work without claiming output, source freshness or applied quality.
    pub(super) fn complete_capture(
        &mut self,
        completed_us: u64,
        update: &CaptureUpdate,
    ) -> io::Result<()> {
        self.finish(
            completed_us,
            update.observed_micros().map(|at_us| Observation {
                at_us,
                changed: !update.is_unchanged(),
            }),
            update.applied_bitrate(),
            update.skipped_bitrate(),
            update
                .encoded()
                .is_some_and(fr_media::access_unit::EncodedAccessUnit::is_idr),
        )
    }

    fn finish(
        &mut self,
        completed_us: u64,
        observation: Option<Observation>,
        applied_bitrate: Option<u32>,
        skipped_bitrate: Option<u32>,
        is_idr: bool,
    ) -> io::Result<()> {
        self.clock(completed_us)?;
        let started = self.in_flight.ok_or_else(failed)?;
        if observation.is_some_and(|sample| sample.at_us < started || sample.at_us > completed_us)
            || (skipped_bitrate.is_some()
                && (observation.is_some() || applied_bitrate.is_some() || is_idr))
            || (observation.is_none() && skipped_bitrate.is_none())
            || (is_idr && observation.is_none_or(|sample| !sample.changed))
        {
            self.failed = true;
            return Err(failed());
        }
        let result = match (&mut self.bitrate, self.bitrate_capture) {
            (Some(policy), Some(capture)) => match (applied_bitrate, skipped_bitrate) {
                (Some(actual), None) => {
                    policy.complete_capture(capture, actual, is_idr, completed_us)
                }
                (None, Some(installed)) => policy.skip_capture(capture, installed, completed_us),
                _ => Err(bitrate::Error::UnexpectedBitrate),
            },
            (None, None) if applied_bitrate.is_none() && skipped_bitrate.is_none() => Ok(()),
            _ => Err(bitrate::Error::UnexpectedCapture),
        };
        if result.is_err() {
            // This consumed native exchange cannot be replaced with another
            // readback. Preserve its token and fail the owner permanently.
            self.failed = true;
            return Err(failed());
        }
        self.bitrate_capture = None;
        self.last_work = Some((completed_us, completed_us - started));
        self.observation = observation;
        self.in_flight = None;
        Ok(())
    }

    /// Record an actual original writer result. A successful API write is local
    /// admission only, not delivered bytes, spare bandwidth or source freshness.
    pub(super) fn note_send(&mut self, now_us: u64, availability: Availability) -> io::Result<()> {
        self.clock(now_us)?;
        self.send = Some((now_us, availability));
        Ok(())
    }

    /// Sample from the live service turn, including while the same native
    /// capture is pending. That capture's own reservation is not backpressure.
    pub(super) fn sample(&mut self, now_us: u64, capture_credit: Availability) -> io::Result<u64> {
        self.clock(now_us)?;
        let running = self.in_flight.map(|started| now_us - started);
        let completed = self.last_work.and_then(|(at, duration)| {
            (now_us - at <= pacing::SOURCE_EVIDENCE_US).then_some(duration)
        });
        let send = self
            .send
            .filter(|(at, _)| now_us - at <= SEND_EVIDENCE_US)
            .map_or(Availability::Unknown, |(_, availability)| availability);
        let observation = self
            .observation
            .filter(|sample| now_us - sample.at_us <= pacing::SOURCE_EVIDENCE_US);
        let report = self
            .controller
            .update(Sample {
                now_us,
                source_work_us: running.into_iter().chain(completed).max(),
                send,
                capture_credit: if self.in_flight.is_some() {
                    Availability::Unknown
                } else {
                    capture_credit
                },
                observation,
            })
            .map_err(|_| {
                self.failed = true;
                failed()
            })?;
        if let Some(bitrate) = &mut self.bitrate {
            // WSS supplies local send pressure but no qualified delivery-rate
            // or acknowledged busy-path headroom. Explicit Unknown prevents
            // successful writes, free credit and idle from raising bitrate.
            // It does not suppress a conservative local SendPressure cut.
            bitrate
                .observe_path_evidence(now_us, bitrate::PathEvidence::Unknown)
                .and_then(|()| bitrate.observe(&report))
                .map_err(|_| {
                    self.failed = true;
                    failed()
                })?;
        }
        Ok(report.interval_us)
    }

    /// A recovery keeps the original source, TCP writer and operating point.
    /// Clear stale measurements while retaining a conservative cut justified
    /// by this same writer. Native-deferred/installed effects still require
    /// their original readback and IDR; no replacement policy is constructed.
    /// A pending capture must complete under its original owner first.
    pub(super) fn reset_recovery(&mut self) -> io::Result<()> {
        if self.failed || self.in_flight.is_some() || self.bitrate_capture.is_some() {
            return Err(failed());
        }
        if let Some(bitrate) = &mut self.bitrate {
            bitrate.reset_source_evidence().map_err(|_| {
                self.failed = true;
                failed()
            })?;
        }
        self.last_work = None;
        self.observation = None;
        self.send = None;
        self.controller.reset_source_evidence();
        Ok(())
    }

    fn clock(&mut self, now: u64) -> io::Result<()> {
        if self.failed || self.last_now.is_some_and(|last| now < last) {
            self.failed = true;
            return Err(failed());
        }
        self.last_now = Some(now);
        Ok(())
    }
}

fn failed() -> io::Error {
    io::Error::other("browser capture pacing failed")
}

#[cfg(test)]
mod bitrate_tests;
#[cfg(test)]
mod tests;
