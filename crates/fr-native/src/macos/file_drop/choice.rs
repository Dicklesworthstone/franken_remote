//! Original input continuity for the connected chooser's portable lifecycle.
//! All locks protect metadata only. Never call AppKit or open a source here.
//! Admission lock order is latest -> intake -> choices -> inbox; input queue
//! checks use try_lock, so they cannot wait behind a dispatcher holding intake.
use super::{Ingress, Surface};
pub(crate) use crate::macos_file_choice::connected::Step;
use crate::{
    file_drop::ChoiceStatus,
    macos_file_choice::connected::{Timeline, fresh},
};
use frd::session_startup::viewer_events::InputGuard;
use std::time::Instant;

type Clock = fn() -> Option<u64>;
struct Pending {
    guard: InputGuard,
    timeline: Timeline,
}
struct Selected {
    captured: Instant,
    native: u64,
    guard: InputGuard,
}
#[derive(Default)]
pub(super) struct Choices {
    clock: Option<Clock>,
    context: Option<InputGuard>,
    next: u64,
    pending: Option<Pending>,
    selected: Option<Selected>,
    failed: bool,
}
impl Ingress {
    pub(crate) fn choice_status(&self) -> u32 {
        self.0
            .inbox
            .choice()
            .map_or(4, |snapshot| match snapshot.status {
                ChoiceStatus::Idle => 0,
                ChoiceStatus::Choosing => 1,
                ChoiceStatus::Returning => 2,
                ChoiceStatus::Cancelled => 3,
                ChoiceStatus::Unavailable => 4,
                ChoiceStatus::CleanupIncomplete => 5,
            })
    }
    /// Installed once with the original native window, never on a folder job.
    pub(crate) fn enable_choice(&self, clock: Clock) -> bool {
        let mut choices = self
            .0
            .choices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if choices.clock.is_some() || !self.live() || !self.0.inbox.enable_choice() {
            return false;
        }
        choices.clock = Some(clock);
        true
    }
    /// Only the next explicit gesture may capture this context. An open chooser
    /// and an exported selection retain their own immutable original guards.
    pub(crate) fn choice_context(&self, context: Option<InputGuard>) {
        self.0
            .choices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .context = context;
    }
    pub(crate) fn request_choice(&self, captured: u64) -> u64 {
        let mut choices = self
            .0
            .choices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(now) = choices.clock.and_then(|clock| clock()) else {
            return 0;
        };
        let Some(guard) = choices.context.clone() else {
            return 0;
        };
        let Some(id) = choices.next.checked_add(1) else {
            return 0;
        };
        let Some(timeline) = Timeline::new(id, captured, now) else {
            return 0;
        };
        if choices.failed
            || choices.pending.is_some()
            || !self.ready()
            || guard.ready() != Ok(true)
            || !self.0.inbox.reserve_choice()
        {
            return 0;
        }
        choices.next = id;
        choices.pending = Some(Pending { guard, timeline });
        id
    }
    pub(crate) fn choice_step(&self) -> Step {
        let mut choices = self
            .0
            .choices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if choices.failed {
            return Step::Failed;
        }
        let now = choices.clock.and_then(|clock| clock());
        let Some(pending) = choices.pending.as_mut() else {
            return Step::None;
        };
        let current = self.live() && pending.guard.ready().is_ok();
        let step = pending.timeline.step(now, current);
        if step == Step::Failed {
            choices.failed = true;
            self.0.inbox.finish_choice(ChoiceStatus::CleanupIncomplete);
        }
        step
    }
    pub(crate) fn choice_opened(&self, id: u64) -> bool {
        let mut choices = self
            .0
            .choices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = choices.clock.and_then(|clock| clock());
        choices
            .pending
            .as_mut()
            .filter(|pending| pending.timeline.id() == id)
            .is_some_and(|pending| pending.timeline.opened(now))
    }
    pub(crate) fn choice_result(&self, id: u64, bytes: Option<&[u8]>, captured: u64) {
        let mut choices = self
            .0
            .choices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = choices.clock.and_then(|clock| clock());
        if let Some(pending) = choices
            .pending
            .as_mut()
            .filter(|pending| pending.timeline.id() == id)
        {
            pending.timeline.result(bytes, captured, now);
        }
    }
    pub(crate) fn choice_refuse(&self, id: u64) {
        let mut choices = self
            .0
            .choices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pending) = choices
            .pending
            .as_mut()
            .filter(|pending| pending.timeline.id() == id)
        {
            pending.timeline.refuse();
        }
    }
    pub(crate) fn choice_closed(&self, id: u64, clean: bool) -> bool {
        let mut choices = self
            .0
            .choices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = choices.clock.and_then(|clock| clock());
        let closed = choices
            .pending
            .as_mut()
            .filter(|pending| pending.timeline.id() == id)
            .is_some_and(|pending| pending.timeline.closed(clean, now));
        if !closed {
            choices.failed = true;
            self.0.inbox.finish_choice(ChoiceStatus::CleanupIncomplete);
            return false;
        }
        self.0.inbox.returning_choice();
        true
    }
    /// Called after actual native return and the original Input::resume. This
    /// hands URLs to the same worker; no descriptor is opened on the UI thread.
    pub(crate) fn choice_returned(&self, id: u64) -> bool {
        let mut choices = self
            .0
            .choices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if choices.failed {
            return false;
        }
        let now = choices.clock.and_then(|clock| clock());
        let Some(pending) = choices
            .pending
            .as_mut()
            .filter(|pending| pending.timeline.id() == id)
        else {
            return false;
        };
        let ready = self.live() && pending.guard.ready() == Ok(true);
        let Some((selected, mut outcome)) = pending.timeline.returned(now, ready) else {
            return false;
        };
        let guard = pending.guard.clone();
        choices.pending = None;
        if let Some((dropped, native)) = selected {
            choices.selected = Some(Selected {
                captured: dropped.captured,
                native,
                guard,
            });
            if self.0.inbox.publish_choice(dropped.paths, dropped.captured) {
                return true;
            }
            choices.selected = None;
            outcome = ChoiceStatus::Unavailable;
        }
        self.0.inbox.finish_choice(outcome);
        true
    }
    pub(crate) fn choice_retired(&self, clean: bool) -> bool {
        let mut choices = self
            .0
            .choices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        choices.failed |= !clean;
        choices.context = None;
        choices.selected = None;
        if clean {
            choices.pending = None;
        }
        self.0.inbox.finish_choice(if choices.failed {
            ChoiceStatus::CleanupIncomplete
        } else {
            ChoiceStatus::Cancelled
        });
        !choices.failed
    }
    pub(super) fn choice_selection_fresh(&self, captured: Instant) -> bool {
        let choices = self
            .0
            .choices
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(selected) = choices
            .selected
            .as_ref()
            .filter(|selected| selected.captured == captured)
        else {
            return true;
        };
        selected.guard.ready() == Ok(true)
            && choices
                .clock
                .and_then(|clock| clock())
                .is_some_and(|now| fresh(now, selected.native))
    }
}
