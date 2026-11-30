//! Browser I/O ABI for the independently bounded original audio direction.
use super::{BrowserAdapter, BrowserAttempt, microseconds};
use crate::audio::AudioError;
use wasm_bindgen::prelude::{JsValue, wasm_bindgen};

fn error(error: AudioError) -> JsValue {
    JsValue::from_str(error.code())
}
fn now(value: f64) -> Result<u64, JsValue> {
    microseconds(value).map_err(|_| error(AudioError::Clock))
}
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn callback(value: f64) -> Result<u64, JsValue> {
    if !value.is_finite() || value < 1.0 || value > 9_007_199_254_740_991.0 || value.fract() != 0.0
    {
        return Err(error(AudioError::Cancelled));
    }
    Ok(value as u64)
}
#[wasm_bindgen(js_name = maxAudioRecordBytes)]
pub fn max_audio_record_bytes() -> usize {
    fr_wire::negotiation::browser::audio::MAX_RECORD_BYTES
}
#[wasm_bindgen]
impl BrowserAdapter {
    #[wasm_bindgen(js_name = requestAudio)]
    pub fn request_audio(
        &mut self,
        attempt: u32,
        enabled: bool,
        now_ms: f64,
    ) -> Result<(), JsValue> {
        self.inner
            .request_audio(BrowserAttempt(attempt), enabled, now(now_ms)?)
            .map_err(error)
    }
    #[wasm_bindgen(js_name = audioSnapshot)]
    pub fn audio_snapshot(&mut self, attempt: u32, now_ms: f64) -> Result<String, JsValue> {
        let value = self
            .inner
            .audio_snapshot(BrowserAttempt(attempt), now(now_ms)?)
            .map_err(error)?;
        serde_json::to_string(&value).map_err(|_| error(AudioError::State))
    }
    #[wasm_bindgen(js_name = takeAudioAttach)]
    pub fn take_audio_attach(
        &mut self,
        attempt: u32,
        now_ms: f64,
    ) -> Result<Option<Vec<u8>>, JsValue> {
        self.inner
            .take_audio_attach(BrowserAttempt(attempt), now(now_ms)?)
            .map_err(error)
    }
    #[wasm_bindgen(js_name = receiveAudio)]
    pub fn receive_audio(
        &mut self,
        attempt: u32,
        bytes: &[u8],
        now_ms: f64,
    ) -> Result<(), JsValue> {
        self.inner
            .receive_audio(BrowserAttempt(attempt), bytes, now(now_ms)?)
            .map_err(error)
    }
    #[wasm_bindgen(js_name = takeAudioConfiguration)]
    pub fn take_audio_configuration(
        &mut self,
        attempt: u32,
        now_ms: f64,
    ) -> Result<Option<String>, JsValue> {
        self.inner
            .take_audio_configuration(BrowserAttempt(attempt), now(now_ms)?)
            .map_err(error)?
            .map(|value| serde_json::to_string(&value).map_err(|_| error(AudioError::State)))
            .transpose()
    }
    #[wasm_bindgen(js_name = audioConfigured)]
    pub fn audio_configured(
        &mut self,
        attempt: u32,
        generation: &str,
        accepted: bool,
        now_ms: f64,
    ) -> Result<(), JsValue> {
        self.inner
            .audio_configured(BrowserAttempt(attempt), generation, accepted, now(now_ms)?)
            .map_err(error)
    }
    #[wasm_bindgen(js_name = takeAudioControl)]
    pub fn take_audio_control(
        &mut self,
        attempt: u32,
        now_ms: f64,
    ) -> Result<Option<Vec<u8>>, JsValue> {
        self.inner
            .take_audio_control(BrowserAttempt(attempt), now(now_ms)?)
            .map_err(error)
    }
    #[wasm_bindgen(js_name = audioControlQueued)]
    pub fn audio_control_queued(&mut self, attempt: u32, now_ms: f64) -> Result<(), JsValue> {
        self.inner
            .audio_control_queued(BrowserAttempt(attempt), now(now_ms)?)
            .map_err(error)
    }
    #[wasm_bindgen(js_name = takeAudioPacket)]
    pub fn take_audio_packet(
        &mut self,
        attempt: u32,
        now_ms: f64,
    ) -> Result<Option<String>, JsValue> {
        self.inner
            .take_audio_packet(BrowserAttempt(attempt), now(now_ms)?)
            .map_err(error)?
            .map(|value| serde_json::to_string(&value).map_err(|_| error(AudioError::State)))
            .transpose()
    }
    #[wasm_bindgen(js_name = audioCanPlay)]
    pub fn audio_can_play(
        &mut self,
        attempt: u32,
        token: f64,
        now_ms: f64,
        horizon_ms: f64,
    ) -> Result<bool, JsValue> {
        Ok(self.inner.audio_can_play(
            BrowserAttempt(attempt),
            callback(token)?,
            now(now_ms)?,
            now(horizon_ms)?,
        ))
    }
    #[wasm_bindgen(js_name = audioReleased)]
    pub fn audio_released(&mut self, attempt: u32, token: f64, now_ms: f64) -> Result<(), JsValue> {
        let _ = now(now_ms)?;
        self.inner
            .audio_released(BrowserAttempt(attempt), callback(token)?)
            .map_err(error)
    }
    #[wasm_bindgen(js_name = stopAudio)]
    pub fn stop_audio(&mut self, attempt: u32, now_ms: f64) -> Result<(), JsValue> {
        let _ = now(now_ms)?;
        self.inner
            .stop_audio(BrowserAttempt(attempt))
            .map_err(error)
    }
    #[wasm_bindgen(js_name = audioDisposed)]
    pub fn audio_disposed(&mut self, attempt: u32, now_ms: f64) -> Result<(), JsValue> {
        let _ = now(now_ms)?;
        self.inner
            .audio_disposed(BrowserAttempt(attempt))
            .map_err(error)
    }
}
