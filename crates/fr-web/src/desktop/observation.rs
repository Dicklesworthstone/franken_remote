//! Browser error projection for the shared confirmed-observation owner. Native
//! and browser sessions use the same original host deadline and renewal rules.
use super::Error;
use fr_client::authority::observation::{ConfirmedObservation, Error as ObservationError};
use fr_media::freshness::ClockCorrelation;

pub(super) struct Observation(ConfirmedObservation);

impl Observation {
    pub(super) fn new(host_until: u64, now: u64) -> Result<Self, Error> {
        ConfirmedObservation::new(host_until, now)
            .map(Self)
            .map_err(browser_error)
    }

    pub(super) const fn local_deadline_us(&self) -> Option<u64> {
        self.0.local_deadline_us()
    }

    pub(super) fn check(&mut self, clock: Option<ClockCorrelation>, now: u64) -> Result<(), Error> {
        self.0.check(clock, now).map_err(browser_error)
    }

    pub(super) fn challenge(
        &mut self,
        nonce: u128,
        host_until: u64,
        clock: Option<ClockCorrelation>,
        now: u64,
    ) -> Result<(), Error> {
        self.0
            .challenge(nonce, host_until, clock, now)
            .map_err(browser_error)
    }

    pub(super) fn response_queued(
        &mut self,
        nonce: u128,
        clock: Option<ClockCorrelation>,
        now: u64,
    ) -> Result<(), Error> {
        self.0
            .response_queued(nonce, clock, now)
            .map_err(browser_error)
    }
}

fn browser_error(error: ObservationError) -> Error {
    match error {
        ObservationError::InvalidGrant | ObservationError::InvalidChallenge => {
            Error::InvalidControl
        }
        ObservationError::InvalidState => Error::InvalidState,
        ObservationError::Clock => Error::InvalidClock,
        ObservationError::Expired => Error::ObservationExpired,
    }
}
