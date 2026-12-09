//! Lifetime policy for one explicit viewing intent, outside per-socket and
//! per-adapter ownership. The caller supplies original local disposal receipts.
use super::microseconds;
use crate::reconnect::{Loss, Reconnect};
use wasm_bindgen::prelude::wasm_bindgen;

#[wasm_bindgen]
#[derive(Default)]
pub struct BrowserReconnect {
    inner: Reconnect,
}

impl BrowserReconnect {
    fn time(&mut self, now_ms: f64) -> Option<u64> {
        microseconds(now_ms).map_or_else(
            |_| {
                self.inner.invalid_clock();
                None
            },
            Some,
        )
    }
    fn owned_sample(&mut self, serial: f64, now_ms: f64) -> Option<(u32, u64)> {
        let original = self.inner.serial();
        // A wasm-bindgen u32 parameter wraps JS negatives, fractions and
        // values ≥2^32 before we can distinguish them from the active serial.
        if serial.to_bits() != f64::from(original).to_bits() || !self.inner.owns(original) {
            return None;
        }
        self.time(now_ms).map(|now| (original, now))
    }
}

#[wasm_bindgen]
impl BrowserReconnect {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn serial(&self) -> u32 {
        self.inner.serial()
    }
    pub fn retries(&self) -> u32 {
        self.inner.retries()
    }

    pub fn viewing(&mut self, serial: f64, now_ms: f64) -> bool {
        self.owned_sample(serial, now_ms)
            .is_some_and(|(serial, now)| self.inner.viewing(serial, now))
    }

    pub fn unverified(&mut self, serial: f64, now_ms: f64) -> bool {
        self.owned_sample(serial, now_ms)
            .is_some_and(|(serial, now)| self.inner.unverified(serial, now))
    }

    pub fn loss(&mut self, serial: f64, reason: &str, now_ms: f64) -> bool {
        let reason = match reason {
            "abnormal_close" => Loss::AbnormalClose,
            "host_busy" => Loss::HostBusy,
            _ => Loss::Terminal,
        };
        self.owned_sample(serial, now_ms)
            .is_some_and(|(serial, now)| self.inner.loss(serial, reason, now))
    }

    pub fn poll(&mut self, ready_for_attempt: bool, now_ms: f64) -> String {
        let status = self.time(now_ms);
        match status {
            Some(now) => self.inner.poll(ready_for_attempt, now),
            None => self.inner.invalid_clock(),
        }
        .label()
        .to_owned()
    }

    pub fn cancel(&mut self) {
        self.inner.cancel();
    }
}
