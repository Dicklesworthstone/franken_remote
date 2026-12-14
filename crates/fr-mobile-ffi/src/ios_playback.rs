//! Explicit iOS playback on the shared observer, with original native custody.
//! Native `AudioQueue` and Opus work stay on fr-native's bounded output thread;
//! the app sees only preferences and content-free completion receipts.
#![forbid(unsafe_code)]
use crate::{
    playback_state::{self, Control, Counts, Receipt},
    session::{Playback, PlaybackFactory},
};
use fr_client::audio::output::Unavailable;
use fr_native::audio_output::{Output, Report, Retirement};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

pub(crate) fn factory(control: Arc<Control>) -> PlaybackFactory {
    Box::new(move |observer| -> Box<dyn Playback> {
        let Some((id, volume)) = control.begin() else {
            return Box::new(Refused(Arc::clone(&control)));
        };
        let (gain, muted) = volume.snapshot();
        let mut report = Report::new(gain, muted);
        report.volume = volume.clone();
        let report = Rc::new(RefCell::new(report));
        let output = Output::ios_with_stop(Rc::clone(&report), volume, control.fence());
        let owner = Owner {
            id,
            control: Arc::clone(&control),
            report,
            retirement: output.retirement(),
            stopped: Cell::new(false),
        };
        if let Err(reason) = observer.configure_audio(Box::new(output)) {
            owner.report.borrow_mut().absent(match reason {
                Unavailable::NotSelected => "host_audio_not_selected",
                Unavailable::AlreadyConfigured => "audio_output_already_configured",
            });
            owner.stop();
        }
        owner.poll();
        Box::new(owner)
    })
}

struct Owner {
    id: u64,
    control: Arc<Control>,
    report: Rc<RefCell<Report>>,
    retirement: Retirement,
    stopped: Cell<bool>,
}
impl Playback for Owner {
    fn stop(&self) {
        // This attempt's stop must not revoke the explicit audio choice for a
        // later observer after verified reconnect cleanup. Only the app/session
        // lifecycle sets Control's irreversible external stop flag.
        self.stopped.set(true);
        self.retirement.stop();
        self.poll();
    }
    fn is_complete(&self) -> bool {
        let native_complete = self.retirement.is_complete();
        self.stopped.get() && native_complete
    }
    fn poll(&self) {
        if self.control.stopped() {
            self.stopped.set(true);
            self.retirement.stop();
        }
        // Collection runs before the report borrow. A local stop, a timeout or
        // a native failure cannot substitute for positive worker/device exit.
        let complete = self.is_complete();
        let report = self.report.borrow();
        self.control.update(
            self.id,
            Receipt {
                counts: Counts {
                    submitted: report.submitted,
                    dropped_packets: report.dropped_packets,
                    resets: report.resets,
                    expired_generations: report.expired_generations,
                    failed_generations: report.failed_generations,
                },
                acknowledged: report.acknowledged,
                active: report.active(),
                complete,
                reason: reason(report.absence),
            },
        );
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Refused(Arc<Control>);
impl Playback for Refused {
    fn stop(&self) {}
    fn is_complete(&self) -> bool {
        self.0.status().cleanup_complete
    }
    fn poll(&self) {}
}

fn reason(absence: Option<&'static str>) -> u32 {
    match absence {
        None => playback_state::NONE,
        Some("host_audio_not_selected" | "host_audio_unavailable") => playback_state::NOT_SELECTED,
        Some("host_audio_stopped" | "host_audio_session_ended") => playback_state::STOPPED,
        Some(
            "audio_output_late"
            | "audio_output_permission_expired"
            | "audio_receive_expired"
            | "audio_send_expired",
        ) => playback_state::EXPIRED,
        Some(_) => playback_state::FAILED,
    }
}
