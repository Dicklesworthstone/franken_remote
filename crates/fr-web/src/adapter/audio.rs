//! Optional audio operations retain their original attempt after closure only
//! for positive native disposal. They never manufacture desktop authority.
use super::{BrowserAdapterError, BrowserAttempt, BrowserConnectionAdapter, Phase};
use crate::audio::{AudioError, AudioSnapshot, Authority, Configuration, Packet};

impl BrowserConnectionAdapter {
    fn audio_owner(&self, attempt: BrowserAttempt) -> Result<(), AudioError> {
        if self.audio_attempt == Some(attempt) {
            Ok(())
        } else {
            Err(AudioError::Cancelled)
        }
    }
    pub(super) fn audio_authority(
        &mut self,
        attempt: BrowserAttempt,
        now: u64,
    ) -> Result<Authority, AudioError> {
        self.audio_owner(attempt)?;
        self.check_current(attempt, now)
            .map_err(|error| match error {
                BrowserAdapterError::Cancelled => AudioError::Cancelled,
                BrowserAdapterError::InvalidClock => AudioError::Clock,
                _ => AudioError::Session,
            })?;
        let result = self
            .desktop
            .as_mut()
            .ok_or(AudioError::Session)?
            .audio_authority(&mut self.core, now)
            .map_err(|_| AudioError::Session);
        if let Err(error) = result {
            self.audio.stop(error);
        }
        result
    }
    fn audio_result<T>(&mut self, result: Result<T, AudioError>) -> Result<T, AudioError> {
        if let Err(error) = result
            && error != AudioError::Cancelled
        {
            self.audio.stop(error);
        }
        result
    }
    pub fn request_audio(
        &mut self,
        attempt: BrowserAttempt,
        enabled: bool,
        now: u64,
    ) -> Result<(), AudioError> {
        self.audio_owner(attempt)?;
        self.check_current(attempt, now)
            .map_err(|_| AudioError::Session)?;
        if !matches!(self.phase, Phase::Bootstrapping | Phase::AwaitingTransport) {
            return Err(AudioError::State);
        }
        self.audio.request(enabled, self.started_us)
    }
    pub fn audio_snapshot(
        &mut self,
        attempt: BrowserAttempt,
        now: u64,
    ) -> Result<AudioSnapshot, AudioError> {
        self.audio_owner(attempt)?;
        if self.attempt == Some(attempt) {
            // The main owner publishes its own terminal expiry; this projection
            // remains readable to drive disposal of the original audio graph.
            let _ = self.check_current(attempt, now);
            if self.audio.selected() {
                let _ = self.audio.tick(now);
            }
        }
        Ok(self.audio.snapshot())
    }
    pub fn take_audio_attach(
        &mut self,
        attempt: BrowserAttempt,
        now: u64,
    ) -> Result<Option<Vec<u8>>, AudioError> {
        self.audio_owner(attempt)?;
        if !self.audio.needs_attach() {
            return Ok(None);
        }
        let auth = self.audio_authority(attempt, now)?;
        let result = self.audio.take_attach(&auth, now);
        self.audio_result(result)
    }
    pub fn receive_audio(
        &mut self,
        attempt: BrowserAttempt,
        bytes: &[u8],
        now: u64,
    ) -> Result<(), AudioError> {
        let auth = self.audio_authority(attempt, now)?;
        let result = self.audio.receive(bytes, &auth, now);
        self.audio_result(result)
    }
    pub fn take_audio_configuration(
        &mut self,
        attempt: BrowserAttempt,
        now: u64,
    ) -> Result<Option<Configuration>, AudioError> {
        self.audio_owner(attempt)?;
        if !self.audio.configuration_pending() {
            return Ok(None);
        }
        let _ = self.audio_authority(attempt, now)?;
        let result = self.audio.take_configuration(now);
        self.audio_result(result)
    }
    pub fn audio_configured(
        &mut self,
        attempt: BrowserAttempt,
        generation: &str,
        accepted: bool,
        now: u64,
    ) -> Result<(), AudioError> {
        let _ = self.audio_authority(attempt, now)?;
        let result = self.audio.configured(generation, accepted, now);
        self.audio_result(result)
    }
    pub fn take_audio_control(
        &mut self,
        attempt: BrowserAttempt,
        now: u64,
    ) -> Result<Option<Vec<u8>>, AudioError> {
        self.audio_owner(attempt)?;
        if !self.audio.feedback_pending() {
            return Ok(None);
        }
        let _ = self.audio_authority(attempt, now)?;
        let result = self.audio.take_control(now);
        self.audio_result(result)
    }
    pub fn audio_control_queued(
        &mut self,
        attempt: BrowserAttempt,
        now: u64,
    ) -> Result<(), AudioError> {
        let _ = self.audio_authority(attempt, now)?;
        let result = self.audio.control_queued(now);
        self.audio_result(result)
    }
    pub fn take_audio_packet(
        &mut self,
        attempt: BrowserAttempt,
        now: u64,
    ) -> Result<Option<Packet>, AudioError> {
        self.audio_owner(attempt)?;
        if !self.audio.packet_pending() {
            return Ok(None);
        }
        let _ = self.audio_authority(attempt, now)?;
        let result = self.audio.take_packet(now);
        self.audio_result(result)
    }
    pub fn audio_can_play(
        &mut self,
        attempt: BrowserAttempt,
        callback: u64,
        now: u64,
        horizon_us: u64,
    ) -> bool {
        if self.audio_owner(attempt).is_err() || !self.audio.owns_callback(callback) {
            return false;
        }
        let Ok(auth) = self.audio_authority(attempt, now) else {
            return false;
        };
        self.audio
            .can_play(callback, now, horizon_us, auth.observation_until)
    }
    /// Disposal does not require a still-live transport, observation or clock.
    /// The retained attempt identity is checked before touching its owner.
    pub fn audio_released(
        &mut self,
        attempt: BrowserAttempt,
        callback: u64,
    ) -> Result<(), AudioError> {
        self.audio_owner(attempt)?;
        self.audio.released(callback)
    }
    pub fn stop_audio(&mut self, attempt: BrowserAttempt) -> Result<(), AudioError> {
        self.audio_owner(attempt)?;
        self.audio.stop(AudioError::Stopped);
        Ok(())
    }
    /// Called only after original decoder closure and `AudioContext.close` resolve.
    pub fn audio_disposed(&mut self, attempt: BrowserAttempt) -> Result<(), AudioError> {
        self.audio_owner(attempt)?;
        self.audio.disposed();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fr_core::limits::ProtocolLimits;
    use fr_wire::negotiation::browser;

    #[test]
    fn periodic_tick_retires_missing_audio_ticket_after_video_startup_is_complete() {
        let mut adapter = BrowserConnectionAdapter::new();
        let attempt = adapter.begin("observer", 1000).unwrap();
        adapter.request_audio(attempt, true, 1001).unwrap();
        adapter.audio.negotiate(
            &browser::select(
                &browser::audio::with_playback(browser::offer(ProtocolLimits::ABSOLUTE)).unwrap(),
            )
            .unwrap(),
        );
        // Isolate the adapter's independent timer wiring after its video phase
        // completes. Canonical negotiation and decoder readiness have their own
        // integration fixtures; this synthetic phase is not native video proof.
        adapter.phase = Phase::Viewing;
        adapter.tick(attempt, 10_000_999).unwrap();
        assert_eq!(
            adapter
                .audio_snapshot(attempt, 10_000_999)
                .unwrap()
                .refusal_code,
            None
        );
        adapter.tick(attempt, 10_001_000).unwrap();
        assert_eq!(adapter.snapshot().attempt, Some(attempt.get()));
        assert_eq!(adapter.snapshot().state_label, "viewing");
        assert_eq!(
            adapter
                .audio_snapshot(attempt, 10_001_000)
                .unwrap()
                .refusal_code,
            Some("browser_audio_startup_expired"),
        );
        assert!(
            !adapter
                .audio_snapshot(attempt, 10_001_000)
                .unwrap()
                .cleanup_complete
        );
        adapter.audio_disposed(attempt).unwrap();
        assert!(
            adapter
                .audio_snapshot(attempt, 10_001_000)
                .unwrap()
                .cleanup_complete
        );
    }
}
