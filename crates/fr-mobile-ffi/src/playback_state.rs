//! Local playback preferences and content-free receipts for one app session.
//! The stop flag is irreversible and shared with the original native output;
//! a UI callback never needs the session executor to run before fencing audio.
#![forbid(unsafe_code)]
// The production factory is iOS-only. Other targets run this exact policy's
// tests without compiling a substitute native output or Apple frameworks.
#![cfg_attr(not(target_os = "ios"), allow(dead_code))]
use fr_client::audio::AudioVolumeControl;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

pub(crate) const NONE: u32 = 0;
pub(crate) const NOT_SELECTED: u32 = 1;
pub(crate) const STOPPED: u32 = 2;
pub(crate) const FAILED: u32 = 3;
pub(crate) const EXPIRED: u32 = 4;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counts {
    pub submitted: u64,
    pub dropped_packets: u64,
    pub resets: u64,
    pub expired_generations: u64,
    pub failed_generations: u64,
}
impl Counts {
    fn add(self, other: Self) -> Self {
        Self {
            submitted: self.submitted.saturating_add(other.submitted),
            dropped_packets: self.dropped_packets.saturating_add(other.dropped_packets),
            resets: self.resets.saturating_add(other.resets),
            expired_generations: self
                .expired_generations
                .saturating_add(other.expired_generations),
            failed_generations: self
                .failed_generations
                .saturating_add(other.failed_generations),
        }
    }
}

/// A receipt from the original session-thread native owner. `complete` means
/// its native device was disposed and its actual worker thread exited.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Receipt {
    pub counts: Counts,
    pub acknowledged: bool,
    pub active: bool,
    pub complete: bool,
    pub reason: u32,
}

#[derive(Clone, Copy, Debug)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent native receipts and local preferences"
)]
pub(crate) struct Status {
    pub requested: bool,
    pub enabled: bool,
    pub acknowledged: bool,
    pub active: bool,
    pub cleanup_complete: bool,
    pub volume_percent: u32,
    pub muted: bool,
    pub reason: u32,
    pub counts: Counts,
}
impl Default for Status {
    fn default() -> Self {
        Self {
            requested: false,
            enabled: false,
            acknowledged: false,
            active: false,
            cleanup_complete: true,
            volume_percent: 100,
            muted: false,
            reason: NONE,
            counts: Counts::default(),
        }
    }
}

struct State {
    owner: u64,
    current: Option<(AudioVolumeControl, Receipt)>,
    retired: Counts,
    volume_percent: u32,
    muted: bool,
    failed: bool,
}
impl Default for State {
    fn default() -> Self {
        Self {
            owner: 0,
            current: None,
            retired: Counts::default(),
            volume_percent: 100,
            muted: false,
            failed: false,
        }
    }
}

pub(crate) struct Control {
    stop: Arc<AtomicBool>,
    state: Mutex<State>,
}
impl Default for Control {
    fn default() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            state: Mutex::new(State::default()),
        }
    }
}
impl Control {
    pub(crate) fn fence(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }
    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Initial display/geometry selection can cover the surface before the
    /// observer has constructed an audio owner. That does not spend the user's
    /// explicit playback choice. Once any attempt begins, a hide fences this
    /// session permanently, including between verified reconnect attempts.
    pub(crate) fn stop_if_attempted(&self) {
        let Ok(state) = self.state.lock() else {
            self.stop();
            return;
        };
        if state.owner != 0 {
            self.stop();
        }
    }

    /// A new observer may start playback only after the original native owner
    /// positively completed. A fresh volume handle cannot change retired PCM.
    pub(crate) fn begin(&self) -> Option<(u64, AudioVolumeControl)> {
        let Ok(mut state) = self.state.lock() else {
            self.stop();
            return None;
        };
        if self.stopped() || state.failed {
            return None;
        }
        if state.current.as_ref().is_some_and(|(_, r)| !r.complete) {
            state.failed = true;
            self.stop();
            return None;
        }
        let Some(owner) = state.owner.checked_add(1) else {
            state.failed = true;
            self.stop();
            return None;
        };
        if let Some((_, previous)) = state.current.take() {
            state.retired = state.retired.add(previous.counts);
        }
        let volume =
            AudioVolumeControl::from_parts(percent_gain(state.volume_percent), state.muted);
        state.owner = owner;
        state.current = Some((volume.clone(), Receipt::default()));
        Some((owner, volume))
    }

    pub(crate) fn update(&self, owner: u64, receipt: Receipt) {
        let Ok(mut state) = self.state.lock() else {
            self.stop();
            return;
        };
        if state.owner == owner
            && let Some((_, current)) = &mut state.current
            && !current.complete
        {
            *current = receipt;
        }
    }

    pub(crate) fn set_volume(&self, percent: u32) -> bool {
        if percent > 100 || self.stopped() {
            return false;
        }
        let Ok(mut state) = self.state.lock() else {
            self.stop();
            return false;
        };
        if self.stopped() || state.failed {
            return false;
        }
        state.volume_percent = percent;
        if let Some((volume, _)) = &mut state.current {
            volume.set_volume(percent_gain(percent));
        }
        true
    }

    pub(crate) fn set_muted(&self, muted: bool) -> bool {
        if self.stopped() {
            return false;
        }
        let Ok(mut state) = self.state.lock() else {
            self.stop();
            return false;
        };
        if self.stopped() || state.failed {
            return false;
        }
        state.muted = muted;
        if let Some((volume, _)) = &mut state.current {
            volume.set_muted(muted);
        }
        true
    }

    pub(crate) fn status(&self) -> Status {
        let Ok(state) = self.state.lock() else {
            self.stop();
            return Status {
                requested: true,
                cleanup_complete: false,
                reason: FAILED,
                ..Status::default()
            };
        };
        let receipt = state.current.as_ref().map(|(_, receipt)| *receipt);
        let stopped = self.stopped();
        Status {
            requested: true,
            enabled: !stopped && !state.failed,
            acknowledged: receipt.is_some_and(|r| r.acknowledged),
            active: !stopped && receipt.is_some_and(|r| r.active && !r.complete),
            cleanup_complete: !state.failed && receipt.is_none_or(|r| r.complete),
            volume_percent: state.volume_percent,
            muted: state.muted,
            reason: if state.failed {
                FAILED
            } else if stopped {
                STOPPED
            } else {
                receipt.map_or(NONE, |r| r.reason)
            },
            counts: state
                .retired
                .add(receipt.map_or(Counts::default(), |r| r.counts)),
        }
    }
}

fn percent_gain(percent: u32) -> f32 {
    // Every caller checks the public integer bound before storing preferences.
    f32::from(u16::try_from(percent.min(100)).expect("bounded percentage")) / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_display_picker_preserves_choice_but_any_attempt_spends_it_on_hide() {
        let control = Control::default();
        control.stop_if_attempted();
        assert!(!control.stopped());
        let (original, _) = control.begin().unwrap();
        control.update(
            original,
            Receipt {
                complete: true,
                ..Receipt::default()
            },
        );
        // Even between verified reconnect attempts, a hide belongs to a
        // session which already started sound. It cannot create a fresh choice.
        control.stop_if_attempted();
        assert!(control.stopped());
        assert!(control.begin().is_none());
        assert!(control.status().cleanup_complete);

        let pending = Control::default();
        let _ = pending.begin().unwrap();
        pending.stop_if_attempted();
        assert!(pending.stopped());
        assert!(!pending.status().cleanup_complete);
    }

    #[test]
    fn local_stop_fences_without_a_session_poll_and_never_proves_disposal() {
        let control = Control::default();
        let fence = control.fence();
        let (owner, _) = control.begin().unwrap();
        control.update(
            owner,
            Receipt {
                acknowledged: true,
                active: true,
                ..Receipt::default()
            },
        );
        assert!(control.status().active);
        control.stop();
        assert!(fence.load(Ordering::Acquire));
        let status = control.status();
        assert!(!status.enabled && !status.active && !status.cleanup_complete);
        assert_eq!(status.reason, STOPPED);
        assert!(!control.set_muted(false));
        assert!(control.begin().is_none());
        control.update(
            owner,
            Receipt {
                complete: true,
                ..Receipt::default()
            },
        );
        assert!(control.status().cleanup_complete);
        let replacement = Control::default();
        assert!(!replacement.stopped());
    }

    #[test]
    fn lifecycle_stop_never_waits_for_status_or_preference_publication() {
        let control = Control::default();
        let fence = control.fence();
        let state = control.state.lock().unwrap();
        control.stop();
        assert!(fence.load(Ordering::Acquire));
        drop(state);
        assert_eq!(control.status().reason, STOPPED);
        assert!(
            control.status().cleanup_complete,
            "no native owner was allocated"
        );
    }

    #[test]
    fn reconnect_needs_original_disposal_and_retired_callbacks_cannot_change_it() {
        let control = Control::default();
        let (old, mut old_volume) = control.begin().unwrap();
        control.update(
            old,
            Receipt {
                complete: true,
                counts: Counts {
                    submitted: 960,
                    failed_generations: 1,
                    ..Counts::default()
                },
                ..Receipt::default()
            },
        );
        let (new, new_volume) = control.begin().unwrap();
        old_volume.set_muted(true);
        assert!(!new_volume.is_muted());
        control.update(
            old,
            Receipt {
                complete: true,
                active: true,
                ..Receipt::default()
            },
        );
        assert!(!control.status().cleanup_complete);
        assert!(!control.status().active);
        assert_eq!(control.status().counts.submitted, 960);
        control.update(
            new,
            Receipt {
                acknowledged: true,
                active: true,
                counts: Counts {
                    submitted: 480,
                    ..Counts::default()
                },
                ..Receipt::default()
            },
        );
        assert_eq!(control.status().counts.submitted, 1440);
        assert_eq!(control.status().counts.failed_generations, 1);
    }

    #[test]
    fn pending_native_cleanup_poisoning_cannot_turn_into_replacement_permission() {
        let control = Control::default();
        let (owner, _) = control.begin().unwrap();
        assert!(control.begin().is_none());
        control.update(
            owner,
            Receipt {
                complete: true,
                ..Receipt::default()
            },
        );
        assert!(!control.status().cleanup_complete);
        assert_eq!(control.status().reason, FAILED);
        assert!(control.begin().is_none());
    }

    #[test]
    fn preferences_do_not_start_output_and_control_only_the_current_owner() {
        let control = Control::default();
        assert!(control.set_volume(25));
        assert!(control.set_muted(true));
        assert!(!control.set_volume(101));
        let before = control.status();
        assert!(!before.active && !before.acknowledged && before.cleanup_complete);
        let (owner, volume) = control.begin().unwrap();
        assert_eq!(volume.snapshot(), (0.25, true));
        assert!(control.set_volume(50));
        assert!(control.set_muted(false));
        assert_eq!(volume.snapshot(), (0.5, false));
        control.update(
            owner,
            Receipt {
                reason: EXPIRED,
                ..Receipt::default()
            },
        );
        assert_eq!(control.status().reason, EXPIRED);
        control.update(
            owner,
            Receipt {
                active: true,
                acknowledged: true,
                ..Receipt::default()
            },
        );
        assert_eq!(control.status().reason, NONE);
        assert!(control.status().enabled);
    }
}
