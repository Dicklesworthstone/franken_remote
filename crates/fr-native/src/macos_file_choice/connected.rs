//! Lifecycle of one connected native chooser. The native window supplies
//! positive close/return receipts; the original source supplies continuity.
//! These scalar receipts never establish control authority or renew a choice.
use crate::file_drop::{self, ChoiceStatus, Dropped};
use std::time::{Duration, Instant};

const DIALOG_NS: u64 = 120_000_000_000;
const GESTURE_NS: u64 = 2_000_000_000;
const RETURN_NS: u64 = 5_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    None,
    Open(u64),
    Poll(u64),
    Close(u64),
    Return(u64),
    Failed,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Requested,
    Open,
    Closing,
    Returning(u64),
    Consumed,
    Failed,
}
pub(crate) struct Timeline {
    id: u64,
    began: u64,
    phase: Phase,
    selected: Option<(Dropped, u64)>,
    outcome: ChoiceStatus,
}
pub(crate) fn fresh(now: u64, captured: u64) -> bool {
    age(now, captured, GESTURE_NS)
}
fn age(now: u64, then: u64, limit: u64) -> bool {
    then != 0 && now.checked_sub(then).is_some_and(|spent| spent < limit)
}
impl Timeline {
    pub(crate) fn new(id: u64, captured: u64, now: u64) -> Option<Self> {
        (id != 0 && fresh(now, captured)).then_some(Self {
            id,
            began: captured,
            phase: Phase::Requested,
            selected: None,
            outcome: ChoiceStatus::Idle,
        })
    }
    pub(crate) const fn id(&self) -> u64 {
        self.id
    }

    /// Only an actual context failure retires a pending choice. A temporary
    /// compositor gap may disable eligibility without changing its identity.
    pub(crate) fn step(&mut self, now: Option<u64>, current: bool) -> Step {
        if self.phase == Phase::Consumed {
            return Step::None;
        }
        if self.phase == Phase::Failed {
            return Step::Failed;
        }
        let valid = current
            && now.is_some_and(|now| age(now, self.began, DIALOG_NS))
            && (self.phase != Phase::Requested || now.is_some_and(|now| fresh(now, self.began)));
        let selected_fresh = self
            .selected
            .as_ref()
            .is_none_or(|(_, at)| now.is_some_and(|now| fresh(now, *at)));
        if !valid || !selected_fresh {
            self.selected = None;
            self.outcome = ChoiceStatus::Unavailable;
            if !matches!(self.phase, Phase::Returning(_)) {
                self.phase = Phase::Closing;
            }
        }
        match self.phase {
            Phase::Requested => Step::Open(self.id),
            Phase::Open => Step::Poll(self.id),
            Phase::Closing => Step::Close(self.id),
            Phase::Returning(since) => {
                if now.is_none_or(|now| !age(now, since, RETURN_NS)) {
                    self.selected = None;
                    self.phase = Phase::Failed;
                    Step::Failed
                } else {
                    Step::Return(self.id)
                }
            }
            Phase::Consumed => Step::None,
            Phase::Failed => Step::Failed,
        }
    }
    pub(crate) fn opened(&mut self, now: Option<u64>) -> bool {
        if self.phase != Phase::Requested {
            return false;
        }
        if !now.is_some_and(|now| fresh(now, self.began)) {
            self.refuse();
            return false;
        }
        self.phase = Phase::Open;
        true
    }
    pub(crate) fn result(&mut self, bytes: Option<&[u8]>, captured: u64, now: Option<u64>) {
        if self.phase != Phase::Open {
            return;
        }
        self.phase = Phase::Closing;
        self.outcome = ChoiceStatus::Cancelled;
        if let Some(bytes) = bytes {
            self.outcome = ChoiceStatus::Unavailable;
            if let Some(now) = now.filter(|now| {
                fresh(*now, captured) && age(*now, self.began, DIALOG_NS) && captured >= self.began
            }) && let Ok(paths) = file_drop::paths(bytes)
                && let Some(instant) =
                    Instant::now().checked_sub(Duration::from_nanos(now - captured))
            {
                self.selected = Some((
                    Dropped {
                        paths,
                        captured: instant,
                    },
                    captured,
                ));
                self.outcome = ChoiceStatus::Idle;
            }
        }
    }
    pub(crate) fn refuse(&mut self) {
        if matches!(self.phase, Phase::Consumed | Phase::Failed) {
            return;
        }
        self.selected = None;
        self.outcome = ChoiceStatus::Unavailable;
        self.phase = Phase::Closing;
    }
    pub(crate) fn closed(&mut self, clean: bool, now: Option<u64>) -> bool {
        if !clean || now.is_none() || self.phase != Phase::Closing {
            self.selected = None;
            self.phase = Phase::Failed;
            self.outcome = ChoiceStatus::CleanupIncomplete;
            return false;
        }
        self.phase = Phase::Returning(now.unwrap_or(0));
        true
    }
    /// Positive native return precedes this one-use export. The caller must
    /// also resume its original source and require its original guard ready.
    pub(crate) fn returned(
        &mut self,
        now: Option<u64>,
        ready: bool,
    ) -> Option<(Option<(Dropped, u64)>, ChoiceStatus)> {
        let Phase::Returning(since) = self.phase else {
            return None;
        };
        if now.is_none_or(|now| !age(now, since, RETURN_NS)) {
            self.selected = None;
            self.phase = Phase::Failed;
            self.outcome = ChoiceStatus::CleanupIncomplete;
            return None;
        }
        if !ready
            || !now.is_some_and(|now| age(now, self.began, DIALOG_NS))
            || self
                .selected
                .as_ref()
                .is_some_and(|(_, captured)| !now.is_some_and(|now| fresh(now, *captured)))
        {
            self.selected = None;
            self.outcome = ChoiceStatus::Unavailable;
        }
        self.phase = Phase::Consumed;
        Some((self.selected.take(), self.outcome))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const START: u64 = 1_000_000_000;

    #[test]
    fn delayed_open_spends_the_original_click_before_any_native_panel_exists() {
        let mut choice = Timeline::new(1, START, START).unwrap();
        assert_eq!(choice.step(Some(START + GESTURE_NS), true), Step::Close(1));
        assert!(!choice.opened(Some(START + GESTURE_NS)));
        choice.result(
            Some(b"file:///late"),
            START + GESTURE_NS,
            Some(START + GESTURE_NS),
        );
        assert!(choice.closed(true, Some(START + GESTURE_NS + 1)));
        assert!(
            choice
                .returned(Some(START + GESTURE_NS + 2), true)
                .unwrap()
                .0
                .is_none()
        );

        let mut raced = Timeline::new(2, START, START).unwrap();
        assert_eq!(raced.step(Some(START), true), Step::Open(2));
        assert!(!raced.opened(Some(START + GESTURE_NS)));
        assert_eq!(
            raced.step(Some(START + GESTURE_NS + 1), true),
            Step::Close(2)
        );
    }

    #[test]
    fn exact_choice_requires_native_close_and_original_return_before_one_export() {
        let mut choice = Timeline::new(7, START, START).unwrap();
        assert_eq!(choice.id(), 7);
        assert_eq!(choice.step(Some(START), true), Step::Open(7));
        assert!(choice.opened(Some(START)));
        choice.result(
            Some(b"file:///private/first\nfile:///private/folder"),
            START + 1,
            Some(START + 2),
        );
        assert!(choice.returned(Some(START + 3), true).is_none());
        assert_eq!(choice.step(Some(START + 3), true), Step::Close(7));
        assert!(choice.closed(true, Some(START + 4)));
        assert_eq!(choice.step(Some(START + 5), true), Step::Return(7));
        let (selected, outcome) = choice.returned(Some(START + 6), true).unwrap();
        let (selected, captured) = selected.unwrap();
        assert_eq!(selected.paths.len(), 2);
        assert_eq!(captured, START + 1);
        assert_eq!(outcome, ChoiceStatus::Idle);
        assert!(choice.returned(Some(START + 7), true).is_none());
        assert_eq!(choice.step(Some(START + 8), true), Step::None);
    }

    #[test]
    fn cancel_and_malformed_selection_produce_no_files_but_still_require_cleanup() {
        for bytes in [
            None,
            Some(b"file://remote/secret".as_slice()),
            Some(b"file:///same\nfile:///same".as_slice()),
        ] {
            let mut choice = Timeline::new(1, START, START).unwrap();
            assert!(choice.opened(Some(START)));
            choice.result(bytes, START + 1, Some(START + 2));
            assert_eq!(choice.step(Some(START + 3), true), Step::Close(1));
            assert!(choice.closed(true, Some(START + 4)));
            let (files, result) = choice.returned(Some(START + 5), true).unwrap();
            assert!(files.is_none());
            assert_eq!(
                result,
                if bytes.is_none() {
                    ChoiceStatus::Cancelled
                } else {
                    ChoiceStatus::Unavailable
                }
            );
        }
    }

    #[test]
    fn context_loss_cannot_rebind_a_late_success_or_restart_original_dialog_budget() {
        let mut choice = Timeline::new(1, START, START).unwrap();
        assert!(choice.opened(Some(START)));
        assert_eq!(choice.step(Some(START + 1), false), Step::Close(1));
        choice.result(Some(b"file:///late"), START + 2, Some(START + 3));
        assert!(choice.closed(true, Some(START + 4)));
        let (files, result) = choice.returned(Some(START + 5), true).unwrap();
        assert!(files.is_none());
        assert_eq!(result, ChoiceStatus::Unavailable);

        let mut expired = Timeline::new(2, START, START).unwrap();
        assert!(expired.opened(Some(START)));
        assert_eq!(expired.step(Some(START + DIALOG_NS), true), Step::Close(2));
        expired.result(
            Some(b"file:///late"),
            START + DIALOG_NS,
            Some(START + DIALOG_NS),
        );
        assert!(expired.closed(true, Some(START + DIALOG_NS + 1)));
        assert!(
            expired
                .returned(Some(START + DIALOG_NS + 2), true)
                .unwrap()
                .0
                .is_none()
        );
    }

    #[test]
    fn sleep_or_cleanup_delay_spends_original_accepted_gesture_age() {
        let mut choice = Timeline::new(1, START, START).unwrap();
        assert!(choice.opened(Some(START)));
        choice.result(Some(b"file:///never-opened"), START + 1, Some(START + 2));
        assert!(choice.closed(true, Some(START + GESTURE_NS)));
        assert_eq!(
            choice.step(Some(START + GESTURE_NS + 1), true),
            Step::Return(1)
        );
        let (files, result) = choice.returned(Some(START + GESTURE_NS + 2), true).unwrap();
        assert!(files.is_none());
        assert_eq!(result, ChoiceStatus::Unavailable);
        assert!(!fresh(START + GESTURE_NS, START));
        assert!(!fresh(START - 1, START));
    }

    #[test]
    fn native_cleanup_failure_and_unreturned_window_never_allow_successor_handoff() {
        let mut failed = Timeline::new(1, START, START).unwrap();
        assert!(failed.opened(Some(START)));
        failed.result(Some(b"file:///never-opened"), START + 1, Some(START + 2));
        assert!(!failed.closed(false, Some(START + 3)));
        assert_eq!(failed.step(Some(START + 4), true), Step::Failed);
        assert!(!failed.closed(true, Some(START + 5)));
        assert!(failed.returned(Some(START + 6), true).is_none());

        let mut away = Timeline::new(2, START, START).unwrap();
        assert!(away.opened(Some(START)));
        away.result(None, 0, Some(START + 1));
        assert!(away.closed(true, Some(START + 2)));
        assert_eq!(away.step(Some(START + 2 + RETURN_NS), true), Step::Failed);
        assert!(away.returned(Some(START + 3 + RETURN_NS), true).is_none());
    }
}
