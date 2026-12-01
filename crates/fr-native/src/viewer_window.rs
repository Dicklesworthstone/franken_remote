//! A client-owned fixed-size X11 window, never a decoder-selected input target.
//!
//! Retain the ORIGINAL viewer stop handle before starting this window or its
//! decoder. One locally created drawable is shared with the supervised decoder
//! and the existing input capture adapter. Mapping is not optical visibility,
//! observation permission, or an input grant. The local clipboard-space policy
//! may choose a smaller initial target. A checked resize always retires that
//! target; an opted-in supervisor may open fresh viewing only after cleanup.
mod choice;
pub(crate) use crate::file_drop;
pub(crate) use crate::file_selection as file_send;
mod focus;
mod focus_recovery;
mod resize;
use crate::viewer_input::display_switch;
pub use crate::viewer_input::display_switch::Mode as DisplaySwitchMode;
pub use file_send::{
    BatchStatus as DroppedBatchStatus, Control as FileDropControl, Error as FileDropError,
};
use fr_media::worker::{Role, presentation::X11Target};
use frd::{session_startup::StreamingViewerControl, worker::Launch};
use std::{
    ffi::{CString, c_char, c_int, c_void},
    fmt,
    future::Future,
    path::Path,
    pin::Pin,
    ptr::NonNull,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    task::{Context, Poll, Waker},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const TURN_EVENTS: usize = 64;
const TURN: Duration = Duration::from_millis(10);
const MAP_TIMEOUT: Duration = Duration::from_secs(2);
// Local fallback for a parked orderly-close owner, not a renewed transport or
// authority budget. Covers a network turn plus the existing 250ms exchange.
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);
const CLOSE_DISARMED: u8 = 0;
const CLOSE_ARMED: u8 = 1;
const CLOSE_REQUESTED: u8 = 2;
unsafe extern "C" {
    fn fr_viewer_window_open(
        display: *const c_char,
        width: u32,
        height: u32,
        window: *mut u32,
    ) -> *mut c_void;
    fn fr_viewer_window_open_with_controls(
        display: *const c_char,
        width: u32,
        height: u32,
        window: *mut u32,
        actual_width: *mut u32,
        actual_height: *mut u32,
    ) -> *mut c_void;
    fn fr_viewer_window_close(handle: *mut c_void);
    fn fr_viewer_screen_area(
        display: *const c_char,
        width: *mut u32,
        height: *mut u32,
        root_width: *mut u32,
        root_height: *mut u32,
    ) -> c_int;
    fn fr_viewer_clipboard_limit(
        root_width: u32,
        root_height: u32,
        width: *mut u32,
        height: *mut u32,
    ) -> c_int;
    fn fr_viewer_window_next(handle: *mut c_void, kind: *mut u32) -> c_int;
    fn fr_viewer_window_resize_offer(handle: *mut c_void, width: u32, height: u32) -> c_int;
    fn fr_viewer_window_resized(handle: *mut c_void, width: *mut u32, height: *mut u32) -> c_int;
    fn fr_viewer_window_resize_next(handle: *mut c_void, kind: *mut u32) -> c_int;
    fn fr_viewer_window_control_offer(handle: *mut c_void, enabled: c_int) -> c_int;
    fn fr_viewer_window_control_released(handle: *mut c_void) -> c_int;
    fn fr_viewer_window_drop_offer(handle: *mut c_void, enabled: c_int) -> c_int;
    fn fr_viewer_window_drop_cancel(handle: *mut c_void);
    fn fr_viewer_window_drop_age(handle: *mut c_void) -> u32;
    fn fr_viewer_window_drop_read(handle: *mut c_void, out: *mut u8, capacity: u32) -> u32;
    fn fr_viewer_window_drop_complete(handle: *mut c_void, accepted: c_int);
    fn fr_viewer_window_control_age(handle: *mut c_void) -> u32;
    fn fr_viewer_window_control_reset(handle: *mut c_void);
    fn fr_viewer_window_display_switch_offer(
        handle: *mut c_void,
        mode: c_int,
        grab_title: c_int,
    ) -> c_int;
    fn fr_viewer_window_display_switch_released(handle: *mut c_void) -> c_int;
    fn fr_viewer_window_display_switch_age(handle: *mut c_void) -> u32;
    fn fr_viewer_window_display_switch_reset(handle: *mut c_void);
    fn fr_viewer_window_focus_begin(handle: *mut c_void) -> c_int;
    fn fr_viewer_window_focus_poll(handle: *mut c_void) -> c_int;
    fn fr_viewer_window_recovery_begin(handle: *mut c_void) -> c_int;
    fn fr_viewer_window_recovery_poll(handle: *mut c_void) -> c_int;
    fn fr_viewer_window_recovery_next(handle: *mut c_void, kind: *mut u32) -> c_int;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StopReason {
    User = 2,
    Hidden,
    WindowLost,
    GeometryChanged,
    SessionEnded,
    NativeFailure,
    OwnerDropped,
    MappingExpired,
    EventFlood,
    CloseExpired,
    FocusLost,
    FocusUnavailable,
}
impl StopReason {
    fn from_state(value: u8) -> Option<Self> {
        match value {
            2 => Some(Self::User),
            3 => Some(Self::Hidden),
            4 => Some(Self::WindowLost),
            5 => Some(Self::GeometryChanged),
            6 => Some(Self::SessionEnded),
            7 => Some(Self::NativeFailure),
            8 => Some(Self::OwnerDropped),
            9 => Some(Self::MappingExpired),
            10 => Some(Self::EventFlood),
            11 => Some(Self::CloseExpired),
            12 => Some(Self::FocusLost),
            13 => Some(Self::FocusUnavailable),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Opening,
    /// Server-authored map notification, not compositor visibility or consent.
    Mapped,
    /// Local WM close intent; no new target may be borrowed. The observation
    /// owner must retire media and close within the original bounded fallback.
    CloseRequested,
    /// A fresh local display-change gesture. This original session must close
    /// and reap successfully before the application may open a new selection.
    DisplaySwitchRequested,
    Stopped(StopReason),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidDisplay,
    InvalidSize,
    SessionEnded,
    ThreadUnavailable,
    ObservationUnavailable,
    NotReady,
    NativeStopped(StopReason),
    Launch(frd::worker::Error),
}
struct Shared {
    session: StreamingViewerControl,
    observation: Arc<crate::linux_observation::Projection>,
    state: AtomicU8,
    first_stop: AtomicU8,
    orderly_close: AtomicU8,
    control_choice: choice::Choice,
    display_switch: display_switch::Intent,
    grab_title: AtomicBool,
    resize: resize::Intent,
    automation_focus: focus::Gate,
    focus_loss_recovery: focus_recovery::Gate,
    automation_focus_stop: AtomicU8,
    file_drops: file_drop::Inbox,
    file_choice: Arc<crate::viewer_input::file_choice::Gate>,
    target: OnceLock<X11Target>,
    width: u32,
    height: u32,
    clipboard_space: bool,
    waiter: Mutex<Option<Waker>>,
}
impl Shared {
    fn notify(&self) {
        let wake = self
            .waiter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        // Never run a wake callback under the registration lock.
        if let Some(wake) = wake {
            wake.wake();
        }
    }
    fn stop(&self, reason: StopReason) {
        let first =
            self.first_stop
                .compare_exchange(0, reason as u8, Ordering::AcqRel, Ordering::Acquire);
        let cause = first.unwrap_or_else(|first| first);
        let cause = if cause == 0 { reason as u8 } else { cause };
        if !matches!(
            reason,
            StopReason::GeometryChanged | StopReason::SessionEnded | StopReason::OwnerDropped
        ) {
            self.resize.cancel();
        }
        if !matches!(
            reason,
            StopReason::User | StopReason::OwnerDropped | StopReason::SessionEnded
        ) {
            self.display_switch.cancel();
        }
        if matches!(reason, StopReason::FocusLost | StopReason::FocusUnavailable)
            && self.state.load(Ordering::Acquire) < 2
            && !self.session.is_stopped()
        {
            // Reporting only: retain the first native focus cause BEFORE
            // cancellation wakes the supervisor. A concurrent status reader
            // may publish SessionEnded, but cannot erase this original cause.
            // An already stopped owner cannot acquire a late focus diagnosis.
            let _ = self.automation_focus_stop.compare_exchange(
                0,
                reason as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        // No native lock, codec call, network round trip, or replacement grant.
        // Fence first; publishing Stopped never claims cleanup has completed.
        if !matches!(reason, StopReason::SessionEnded | StopReason::OwnerDropped) {
            self.focus_loss_recovery.cancel();
        }
        self.session.stop();
        self.automation_focus.stop();
        self.file_drops.close();
        self.file_choice.stop();
        let _ = self
            .state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state < 2).then_some(cause)
            });
        self.notify();
    }
    fn live(&self) -> bool {
        if self.state.load(Ordering::Acquire) >= 2 {
            return false;
        }
        if self.session.is_stopped() {
            self.stop(StopReason::SessionEnded);
            return false;
        }
        true
    }
}
/// Content-free local window controls. An explicit gesture is only user intent;
/// this handle cannot change the drawable, grant a lease or resume old input.
#[derive(Clone)]
pub struct WindowControl(Arc<Shared>);
impl WindowControl {
    pub(crate) fn file_choice_gate(&self) -> Arc<crate::viewer_input::file_choice::Gate> {
        Arc::clone(&self.0.file_choice)
    }

    /// One explicit local dialog on the original interactive input producer.
    /// Automation's independent focus contract cannot be relaxed by this UI.
    #[cfg(feature = "linux-desktop")]
    pub(crate) fn pause_file_choice(&self) -> Result<crate::viewer_input::file_choice::Pause, ()> {
        if self.status() != Status::Mapped || self.0.automation_focus.enabled() {
            return Err(());
        }
        crate::viewer_input::file_choice::Pause::new(self.clone(), self.file_choice_gate())
    }
    pub fn stop(&self) {
        self.0.focus_loss_recovery.cancel();
        self.0.resize.cancel();
        self.0.stop(StopReason::User);
    }
    /// Original-owner cleanup, distinct from a new explicit local stop. A
    /// checked resize receipt remains diagnostic after its session was fenced.
    pub(crate) fn retire(&self) {
        self.0.stop(StopReason::SessionEnded);
    }
    /// Enable local resize only after the original desktop completed startup.
    /// The selected image bounds the replacement viewport; no upscaling or
    /// mutation of this window's existing decoder/input mapping is permitted.
    pub(crate) fn enable_resize(&self, width: u32, height: u32) -> Result<(), Error> {
        if self.status() != Status::Mapped || !self.0.resize.enable(width, height) {
            return Err(Error::NotReady);
        }
        self.0.notify();
        Ok(())
    }
    /// One checked native size, retained through cleanup. It is no evidence of
    /// native retirement, remote release, approval or a replacement input grant.
    pub fn resize_requested(&self) -> Option<(u32, u32)> {
        self.0.resize.requested()
    }
    pub(crate) fn resize_enabled(&self) -> bool {
        self.0.resize.limits().is_some()
    }
    pub(crate) fn cancel_resize(&self) {
        self.0.resize.cancel();
    }
    /// Opt in only after this original desktop has presented its first frame.
    /// This does not grant input or authorize a replacement observation.
    /// A move, reconfiguration or obscuring after arming conservatively ends
    /// eligibility, even when the window later becomes visible again.
    pub(crate) fn enable_focus_loss_recovery(&self) -> Result<(), Error> {
        if self.status() != Status::Mapped || !self.0.focus_loss_recovery.enable() {
            return Err(Error::NotReady);
        }
        if self.status() != Status::Mapped {
            self.0.focus_loss_recovery.cancel();
            return Err(Error::NotReady);
        }
        Ok(())
    }
    pub(crate) fn focus_loss_recovery_enabled(&self) -> bool {
        self.0.focus_loss_recovery.enabled()
    }
    /// The running input owner calls this BEFORE its first focus-loss fence.
    /// The native window owner still has to prove a focus-only retirement.
    pub(crate) fn request_focus_loss_recovery(&self) -> bool {
        self.0.state.load(Ordering::Acquire) == 1
            && self.0.first_stop.load(Ordering::Acquire) == 0
            && !self.0.session.is_stopped()
            && !self.close_requested()
            && self.0.display_switch.requested().is_none()
            && !self.0.resize.pending()
            && self.0.focus_loss_recovery.request(Instant::now())
    }
    pub(crate) fn cancel_focus_loss_recovery(&self) {
        self.0.focus_loss_recovery.cancel();
    }
    /// Retained evidence from the exact original window's native thread.
    /// This is neither proof of cleanup nor permission to reconnect. The
    /// enclosing attempt consumes its owner once and rechecks explicit stops.
    pub fn focus_loss_recovered(&self) -> bool {
        self.0.focus_loss_recovery.verified()
    }
    /// Only native window/input event owners call this after a real server
    /// `ConfigureNotify`. The first cause is reserved before cancellation wakes
    /// cleanup; the one target may coalesce within the bounded native drain.
    pub(crate) fn record_resize(&self, width: u32, height: u32) -> bool {
        record_resize(&self.0, width, height, false)
    }
    pub(crate) fn file_drop_inbox(&self) -> file_drop::Inbox {
        self.0.file_drops.clone()
    }
    /// Whether this original window published a window-manager close request.
    /// The latch survives session cancellation and native retirement. Reading
    /// it does not poll liveness, change terminal status, or grant authority.
    pub fn close_requested(&self) -> bool {
        self.0.orderly_close.load(Ordering::Acquire) == CLOSE_REQUESTED
    }
    pub fn status(&self) -> Status {
        self.0.live();
        match self.0.state.load(Ordering::Acquire) {
            0 => Status::Opening,
            1 if self.0.orderly_close.load(Ordering::Acquire) == CLOSE_REQUESTED => {
                Status::CloseRequested
            }
            1 if self.display_switch_requested() => Status::DisplaySwitchRequested,
            1 => Status::Mapped,
            value => Status::Stopped(StopReason::from_state(value).expect("private state")),
        }
    }
    /// Require fresh focus evidence for an explicitly automated controller on
    /// this original window. No physical event producer, keyboard grab or new
    /// input authority is created. Acquisition is bounded to thirty seconds;
    /// after the first verified focus, losing it ends this original session.
    /// Call once before requesting control and check readiness before dispatch.
    pub fn enable_automation_focus(&self) -> Result<(), Error> {
        if self.status() != Status::Mapped || !self.0.automation_focus.enable(Instant::now()) {
            return Err(Error::NotReady);
        }
        if self.status() != Status::Mapped {
            return Err(Error::NotReady);
        }
        Ok(())
    }
    /// A recent server reply named this exact local window as keyboard focus.
    /// The age includes the native round trip; unknown/stale evidence refuses.
    /// This is a best-effort local focus check, never proof of source freshness,
    /// compositor visibility, host application focus or input authorization.
    pub fn automation_focus_ready(&self) -> bool {
        self.status() == Status::Mapped
            && self.0.automation_focus.ready(Instant::now())
            && self.status() == Status::Mapped
    }
    /// The first native automation focus failure, retained before its original
    /// session was cancelled. This reporting-only latch survives cleanup and
    /// never polls liveness, changes readiness, or proves completed cleanup.
    pub fn automation_focus_stop(&self) -> Option<StopReason> {
        StopReason::from_state(self.0.automation_focus_stop.load(Ordering::Acquire))
    }
    /// Offer F8 on this fresh viewing window. It never grants input; the UI must
    /// consume a fresh gesture and use the session's ordinary control request.
    pub fn enable_control_request(&self) -> Result<(), Error> {
        if self.status() != Status::Mapped || !self.0.control_choice.enable() {
            return Err(Error::NotReady);
        }
        Ok(())
    }
    /// Missing evidence discards this gesture instead of deferring it until a
    /// future frame or focus event. Trying again needs another physical gesture.
    pub fn take_control_request(&self, ready: bool) -> bool {
        self.0
            .control_choice
            .take(ready && self.status() == Status::Mapped)
    }
    /// The local shell chooses which original native owner may consume the
    /// display-change chord. Requesting control and automation keep it Disabled.
    /// Changing mode invalidates in-flight gestures; an accepted choice is
    /// one-use and cannot be erased by a subsequent request to disable it.
    /// This desktop's control takes the keyboard, whose confirmed grab names
    /// itself in the title. Controlled mode then leaves that title alone.
    pub(crate) fn leave_controlled_title_to_grab(&self) {
        self.0.grab_title.store(true, Ordering::Release);
    }
    pub fn set_display_switch_mode(&self, mode: DisplaySwitchMode) -> Result<(), Error> {
        if self.status() != Status::Mapped || !self.0.display_switch.set_mode(mode) {
            return Err(Error::NotReady);
        }
        self.0.notify();
        Ok(())
    }
    /// Historical local intent only. It survives ordinary cleanup, while a
    /// genuine window close or native failure cancels it. It is never proof of
    /// successful teardown, new session approval, or a selected display.
    pub fn display_switch_requested(&self) -> bool {
        self.0.display_switch.requested().is_some()
            && self.0.orderly_close.load(Ordering::Acquire) != CLOSE_REQUESTED
    }
    pub(crate) fn display_switch_scope(&self) -> Option<display_switch::Scope> {
        (self.status() == Status::Mapped)
            .then(|| self.0.display_switch.scope())
            .flatten()
            .filter(|scope| scope.mode == DisplaySwitchMode::Controlled)
    }
    pub(crate) fn request_display_switch(&self, scope: display_switch::Scope, at: Instant) -> bool {
        if self.status() != Status::Mapped || !self.0.display_switch.request(scope, at) {
            return false;
        }
        // A published choice wins even if the separate window reader reserved
        // a resize concurrently. Cancellation is sticky through native cleanup.
        self.0.resize.cancel();
        self.0.focus_loss_recovery.cancel();
        self.0.notify();
        self.display_switch_requested()
    }
    pub(crate) fn display_switch_at(&self) -> Option<Instant> {
        self.0.display_switch.requested()
    }
    pub(crate) fn cancel_display_switch(&self) {
        self.0.display_switch.cancel();
    }
    /// Only the observation-only Desktop service may arm this policy, after
    /// decoder startup. Default, control, bootstrap and direct stop stay terminal.
    pub(crate) fn enable_orderly_close(&self) -> Result<(), Error> {
        if self.status() != Status::Mapped {
            return Err(Error::NotReady);
        }
        self.0
            .orderly_close
            .compare_exchange(
                CLOSE_DISARMED,
                CLOSE_ARMED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map_err(|_| Error::NotReady)?;
        Ok(())
    }
    /// The locally created, exact-size window. A later lifecycle change can
    /// invalidate it; neither a cached target nor a numeric XID is authority.
    pub fn target(&self) -> Result<X11Target, Error> {
        if self.status() != Status::Mapped {
            return Err(Error::NotReady);
        }
        self.0.target.get().copied().ok_or(Error::NotReady)
    }
    /// Feed the SAME target to the original viewer's owned native input capture.
    /// The capture adapter still requires its actual Layout/focus/lease checks.
    pub fn input_window(&self) -> Result<crate::viewer_input::Window, Error> {
        let target = self.target()?;
        Ok(crate::viewer_input::Window {
            id: target.window(),
            width: target.width(),
            height: target.height(),
        })
    }
}
impl fmt::Debug for WindowControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ViewerWindowControl")
            .field(&self.status())
            .finish()
    }
}
/// Keep the owner through bootstrap, streaming and media cleanup. Drop stops the
/// ORIGINAL session immediately; it does not join or kill blocked native calls.
/// Retain it and collect `finish` separately when native cleanup must be proven.
#[must_use]
pub struct ViewerWindow {
    display: String,
    control: WindowControl,
    task: Option<JoinHandle<()>>,
}
impl ViewerWindow {
    /// Only a locally selected Unix X display is accepted. Obtain `session` from
    /// `Viewer::control` or `ViewerSession::control` BEFORE decoder startup. The
    /// same handle follows subsequent observation/control promotion unchanged.
    /// Every failure fences that owner; no desktop input is enabled here.
    pub fn start(
        display: &str,
        width: u32,
        height: u32,
        session: StreamingViewerControl,
    ) -> Result<Self, Error> {
        Self::start_policy(display, width, height, session, false)
    }
    /// Reserve local space for the separate clipboard off surface BEFORE the
    /// original target is created. Dimensions can only shrink from this upper
    /// bound. Use `fitted_decoder_launch` and the matching validated input
    /// viewport even if a particular screen did not need a smaller target.
    /// Window-manager placement is still checked by the independent panel;
    /// this policy never permits it to cover remote pixels or remain obscured.
    pub fn start_with_clipboard_space(
        display: &str,
        width: u32,
        height: u32,
        session: StreamingViewerControl,
    ) -> Result<Self, Error> {
        Self::start_policy(display, width, height, session, true)
    }
    fn start_policy(
        display: &str,
        width: u32,
        height: u32,
        session: StreamingViewerControl,
        clipboard_space: bool,
    ) -> Result<Self, Error> {
        let refused = |error| {
            session.stop();
            error
        };
        if !local_display(display) {
            return Err(refused(Error::InvalidDisplay));
        }
        X11Target::new(1, width, height).map_err(|_| refused(Error::InvalidSize))?;
        if session.is_stopped() {
            return Err(refused(Error::SessionEnded));
        }
        let native_display = CString::new(display).map_err(|_| refused(Error::InvalidDisplay))?;
        let observation = crate::linux_observation::Projection::new(&session)
            .map_err(|()| refused(Error::ObservationUnavailable))?;
        let control = WindowControl(Arc::new(Shared {
            session,
            observation,
            state: AtomicU8::new(0),
            first_stop: AtomicU8::new(0),
            orderly_close: AtomicU8::new(CLOSE_DISARMED),
            control_choice: choice::Choice::default(),
            display_switch: display_switch::Intent::default(),
            grab_title: AtomicBool::new(false),
            resize: resize::Intent::default(),
            automation_focus: focus::Gate::default(),
            focus_loss_recovery: focus_recovery::Gate::default(),
            automation_focus_stop: AtomicU8::new(0),
            file_drops: file_drop::Inbox::default(),
            file_choice: Arc::default(),
            target: OnceLock::new(),
            width,
            height,
            clipboard_space,
            waiter: Mutex::new(None),
        }));
        let shared = control.0.clone();
        let started = Instant::now();
        let task = thread::Builder::new()
            .name("fr-viewer-window".into())
            .spawn(move || {
                run(&shared, &native_display, started);
            })
            .map_err(|_| {
                control.0.stop(StopReason::NativeFailure);
                Error::ThreadUnavailable
            })?;
        Ok(Self {
            display: display.into(),
            control,
            task: Some(task),
        })
    }
    /// Wait for the actual native map event without polling timers or blocking
    /// the session runtime. At most one waiter is registered. Dropping this wait
    /// only unregisters it; the enclosing owner still decides session teardown.
    /// Mapping is not a visibility witness and does not grant input.
    pub fn ready(&mut self) -> impl Future<Output = Result<X11Target, Error>> + '_ {
        Ready { window: self }
    }
    pub fn control(&self) -> WindowControl {
        self.control.clone()
    }
    /// Use the same immutable local display and target for decoding and input.
    /// `image`/`xauthority` come from trusted local package/session configuration,
    /// never a peer, worker reply, URL, or bearer argument.
    pub fn decoder_launch(
        &self,
        image: &Path,
        xauthority: Option<&Path>,
        epoch: u128,
    ) -> Result<Launch, Error> {
        let target = self.control.target()?;
        Launch::new(image, &self.display, xauthority, Role::Present, epoch)
            .and_then(|launch| launch.present_in(target))
            .and_then(|launch| self.bind_observation(launch))
            .map_err(Error::Launch)
    }
    /// Explicit local downscale into this immutable window. This retains the
    /// same native target and lifetime as `decoder_launch`; it never resizes the
    /// remote desktop or treats a changed target as renewed input authority.
    pub fn fitted_decoder_launch(
        &self,
        image: &Path,
        xauthority: Option<&Path>,
        epoch: u128,
    ) -> Result<Launch, Error> {
        let target = self.control.target()?;
        Launch::new(image, &self.display, xauthority, Role::Present, epoch)
            .and_then(|launch| launch.present_fitted_in(target))
            .and_then(|launch| self.bind_observation(launch))
            .map_err(Error::Launch)
    }
    /// Bind the original selected display to this immutable local target. A
    /// scaled decoded picture supplies samples; rendering, input and cursor
    /// coordinates continue to use the original display-space rectangle.
    pub fn mapped_decoder_launch(
        &self,
        image: &Path,
        xauthority: Option<&Path>,
        epoch: u128,
        display: fr_wire::display::Display,
    ) -> Result<Launch, Error> {
        let mapping = fr_media::worker::presentation::MappedX11Target::new(
            self.control.target()?,
            display.pixel_width,
            display.pixel_height,
        )
        .map_err(|_| Error::InvalidSize)?;
        Launch::new(image, &self.display, xauthority, Role::Present, epoch)
            .and_then(|launch| launch.present_mapped_in(mapping))
            .and_then(|launch| self.bind_observation(launch))
            .map_err(Error::Launch)
    }
    fn bind_observation(&self, launch: Launch) -> Result<Launch, frd::worker::Error> {
        let descriptor = self
            .control
            .0
            .observation
            .duplicate_fd()
            .map_err(|()| frd::worker::Error::Unavailable)?;
        launch.with_observation_fd(descriptor)
    }
    /// Nonblocking and idempotent. Some proves only this native thread ended,
    /// not remote key release, decoder cleanup, or physical pixel erasure.
    pub fn finish(&mut self) -> Option<StopReason> {
        if self.task.as_ref().is_some_and(|task| !task.is_finished()) {
            return None;
        }
        if let Some(task) = self.task.take()
            && task.join().is_err()
        {
            self.control.0.stop(StopReason::NativeFailure);
        }
        StopReason::from_state(self.control.0.state.load(Ordering::Acquire))
    }
}
impl fmt::Debug for ViewerWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewerWindow")
            .field("control", &self.control)
            .field("cleanup_collected", &self.task.is_none())
            .finish_non_exhaustive()
    }
}
impl Drop for ViewerWindow {
    fn drop(&mut self) {
        if self.task.is_some() {
            self.control.cancel_focus_loss_recovery();
        }
        self.control.0.stop(StopReason::OwnerDropped);
    }
}
struct Native<'a> {
    handle: NonNull<c_void>,
    shared: &'a Shared,
}
impl Drop for Native<'_> {
    fn drop(&mut self) {
        // Also fence BEFORE window destruction during unwinding. An outer task
        // guard alone would run too late, after this native owner's destructor.
        self.shared.stop(if thread::panicking() {
            StopReason::NativeFailure
        } else {
            StopReason::SessionEnded
        });
        // SAFETY: unique handle allocated and always used on this native thread.
        unsafe {
            fr_viewer_window_close(self.handle.as_ptr());
        }
    }
}
/// The local X screen as a viewer window sees it, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenArea {
    /// The usable size (even axes): the root window, narrowed to the window
    /// manager's work area when it publishes one. A viewer window can never
    /// be larger; it bounds the default picture box.
    pub usable: (u32, u32),
    /// The root window's own size.
    pub root: (u32, u32),
}

/// The local screen's [`ScreenArea`]. `None` when the display is not local
/// or cannot be read.
#[must_use]
pub fn screen_area(display: &str) -> Option<ScreenArea> {
    if !local_display(display) {
        return None;
    }
    let native = CString::new(display).ok()?;
    let (mut width, mut height, mut root_width, mut root_height) = (0_u32, 0_u32, 0_u32, 0_u32);
    // SAFETY: a NUL-terminated display name and four writable scalars; the
    // native call opens, reads and closes its own connection.
    let read = unsafe {
        fr_viewer_screen_area(
            native.as_ptr(),
            &raw mut width,
            &raw mut height,
            &raw mut root_width,
            &raw mut root_height,
        )
    };
    let (width, height) = (width & !1, height & !1);
    (read == 1 && width >= 16 && height >= 16).then_some(ScreenArea {
        usable: (width, height),
        root: (root_width, root_height),
    })
}

/// The largest window a control session's viewer opens beside its clipboard
/// panel on a root of `root` pixels (even axes), the rule the native window
/// itself applies; `None` when the panel does not fit and the window keeps
/// the ordinary policy.
#[must_use]
pub fn clipboard_limit(root: (u32, u32)) -> Option<(u32, u32)> {
    let (mut width, mut height) = (0_u32, 0_u32);
    // SAFETY: two writable scalars; pure arithmetic in the native layout.
    let fits =
        unsafe { fr_viewer_clipboard_limit(root.0, root.1, &raw mut width, &raw mut height) };
    (fits == 1).then_some((width, height))
}
pub(crate) fn local_display(display: &str) -> bool {
    let Some(number) = display.strip_prefix(':') else {
        return false;
    };
    let mut pieces = number.split('.');
    let valid = |s: &str| !s.is_empty() && s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit());
    pieces.next().is_some_and(valid) && pieces.next().is_none_or(valid) && pieces.next().is_none()
}
fn open_native<'a>(shared: &'a Shared, display: &CString) -> Option<Native<'a>> {
    if !shared.live() {
        return None;
    }
    let mut window = 0;
    let (mut width, mut height) = (shared.width, shared.height);
    // SAFETY: valid display and scalar pointers retained for the call only;
    // returned C resources are unique and never leave this thread.
    let Some(handle) = NonNull::new(unsafe {
        if shared.clipboard_space {
            fr_viewer_window_open_with_controls(
                display.as_ptr(),
                shared.width,
                shared.height,
                &raw mut window,
                &raw mut width,
                &raw mut height,
            )
        } else {
            fr_viewer_window_open(
                display.as_ptr(),
                shared.width,
                shared.height,
                &raw mut window,
            )
        }
    }) else {
        shared.stop(StopReason::NativeFailure);
        return None;
    };
    let native = Native { handle, shared };
    let Ok(target) = X11Target::new(window, width, height) else {
        shared.stop(StopReason::NativeFailure);
        return None;
    };
    if width > shared.width
        || height > shared.height
        || (!shared.clipboard_space && (width != shared.width || height != shared.height))
        || shared.target.set(target).is_err()
    {
        shared.stop(StopReason::NativeFailure);
        return None;
    }
    // Publish one target before Mapped. Decoder, input and privacy UI borrow
    // these exact dimensions; neither reconnect nor a later WM event replaces it.
    Some(native)
}
/// Local UI only. No intent mutex is held across foreign XCB calls.
#[derive(Default)]
struct ControlGesture {
    armed: bool,
    barrier_at: Option<Instant>,
}
impl ControlGesture {
    fn offer(&mut self, native: &Native<'_>) -> Result<(), ()> {
        if !self.armed && native.shared.control_choice.offered() {
            // SAFETY: the sole window thread owns this handle and its event mask.
            match unsafe { fr_viewer_window_control_offer(native.handle.as_ptr(), 1) } {
                1 => self.armed = true,
                0 => native.shared.control_choice.unavailable(),
                _ => return Err(()),
            }
        }
        Ok(())
    }
    fn invalidate(&mut self, native: &Native<'_>, remap: bool) -> Result<(), ()> {
        self.barrier_at = None;
        native.shared.control_choice.invalidate();
        if remap && self.armed {
            // SAFETY: discard this shortcut mapping, never change the session.
            if unsafe { fr_viewer_window_control_offer(native.handle.as_ptr(), 0) } != 1 {
                return Err(());
            }
            self.armed = false;
        }
        Ok(())
    }
    fn finish(&mut self, native: &Native<'_>, chosen: bool, fresh: bool) -> Result<(), ()> {
        if !fresh {
            // SAFETY: a parked batch cannot arm a future release from an old press.
            unsafe { fr_viewer_window_control_reset(native.handle.as_ptr()) };
            self.barrier_at = None;
        }
        if !chosen || !self.armed || !fresh {
            return Ok(());
        }
        let before = self.barrier_at.take().ok_or(())?;
        // SAFETY: fixed scalars from the original owner after the whole batch.
        let age = unsafe { fr_viewer_window_control_age(native.handle.as_ptr()) };
        let Some(captured) = before.checked_sub(Duration::from_millis(u64::from(age))) else {
            return Ok(());
        };
        if captured.elapsed() >= choice::MAX_AGE {
            return Ok(());
        }
        // Native age comes from the post-release server barrier, never dequeue.
        // SAFETY: current focus and real held keys are checked independently.
        match unsafe { fr_viewer_window_control_released(native.handle.as_ptr()) } {
            0 => return Ok(()),
            1 => {}
            _ => return Err(()),
        }
        // The server acknowledges disabling this shortcut before the runtime can
        // request a new lease. The input owner inherits no event subscription.
        // SAFETY: same exclusive native owner and handle.
        if unsafe { fr_viewer_window_control_offer(native.handle.as_ptr(), 0) } != 1 {
            return Err(());
        }
        self.armed = false;
        if native.shared.live() {
            native.shared.control_choice.publish(captured);
        }
        Ok(())
    }
}
#[derive(Default)]
struct DisplayGesture {
    scope: Option<display_switch::Scope>,
    barrier_at: Option<Instant>,
}
impl DisplayGesture {
    fn offer(&mut self, native: &Native<'_>) -> Result<(), ()> {
        let scope = native.shared.display_switch.scope();
        if scope == self.scope {
            return Ok(());
        }
        let mode = scope.map_or(DisplaySwitchMode::Disabled, |scope| scope.mode);
        let grab_title = c_int::from(native.shared.grab_title.load(Ordering::Acquire));
        // SAFETY: the original window thread exclusively owns this connection.
        if unsafe {
            fr_viewer_window_display_switch_offer(native.handle.as_ptr(), mode as c_int, grab_title)
        } < 0
        {
            return Err(());
        }
        self.scope = scope;
        self.barrier_at = None;
        Ok(())
    }
    fn invalidate(&mut self, native: &Native<'_>) {
        self.scope = None;
        self.barrier_at = None;
        native.shared.display_switch.invalidate();
        // SAFETY: no native work beyond resetting this owner's gesture metadata.
        unsafe { fr_viewer_window_display_switch_reset(native.handle.as_ptr()) };
    }
    fn finish(&mut self, native: &Native<'_>, chosen: bool, fresh: bool) -> Result<(), ()> {
        if !fresh {
            self.invalidate(native);
            return Ok(());
        }
        let Some(scope) = self
            .scope
            .filter(|scope| scope.mode == DisplaySwitchMode::Viewing)
        else {
            return Ok(());
        };
        if !chosen {
            return Ok(());
        }
        let before = self.barrier_at.take().ok_or(())?;
        // SAFETY: original event's bounded scalar metadata; no native pointer escapes.
        let age = unsafe { fr_viewer_window_display_switch_age(native.handle.as_ptr()) };
        let Some(captured) = before.checked_sub(Duration::from_millis(u64::from(age))) else {
            return Ok(());
        };
        if captured.elapsed() >= display_switch::MAX_AGE {
            return Ok(());
        }
        // SAFETY: final focus/held query on the sole connection owner, before intent.
        match unsafe { fr_viewer_window_display_switch_released(native.handle.as_ptr()) } {
            0 => return Ok(()),
            1 => {}
            _ => return Err(()),
        }
        // Disable the old subscription before publishing one-shot intent. A
        // mode change during any native query makes the exact scope refuse.
        // SAFETY: original window owner; independent F8/file subscriptions remain.
        if unsafe { fr_viewer_window_display_switch_offer(native.handle.as_ptr(), 0, 0) } != 1 {
            return Err(());
        }
        self.scope = None;
        if native.shared.live()
            && native.shared.orderly_close.load(Ordering::Acquire) != CLOSE_REQUESTED
            && native.shared.display_switch.request(scope, captured)
        {
            native.shared.resize.cancel();
            native.shared.notify();
        }
        Ok(())
    }
}
/// Local drag intent stays separate from the existing input-capture owner.
/// A server timestamp barrier fixes the original age; neither a late selection
/// reply nor polling the mailbox gives a drop another lifetime.
#[derive(Default)]
struct FileGesture {
    offered: bool,
    clock_at: Option<Instant>,
    captured: Option<Instant>,
    data: bool,
    buffer: Option<Box<[u8]>>,
}
impl FileGesture {
    fn cancel(&mut self, native: &Native<'_>) {
        // SAFETY: the original native window thread exclusively owns the handle.
        unsafe { fr_viewer_window_drop_cancel(native.handle.as_ptr()) };
        self.clock_at = None;
        self.captured = None;
        self.data = false;
    }
    fn tick(&mut self, native: &Native<'_>, fresh: bool) {
        if !fresh
            || self
                .clock_at
                .is_some_and(|at| at.elapsed() >= file_drop::MAX_AGE)
        {
            self.cancel(native);
        }
        let ready = fresh && native.shared.file_drops.ready() && native.shared.live();
        if ready != self.offered {
            // SAFETY: atom/property setup remains on this sole XCB owner.
            if unsafe { fr_viewer_window_drop_offer(native.handle.as_ptr(), i32::from(ready)) } == 1
            {
                self.offered = ready;
            } else {
                native.shared.file_drops.close();
                self.offered = false;
            }
        }
    }
    fn event(&mut self, native: &Native<'_>, kind: u32, before: Instant) {
        match kind {
            10 => {
                self.clock_at = Some(before);
                self.captured = None;
                self.data = false;
            }
            11 => {
                // SAFETY: a scalar from this exact drop's checked server barrier.
                let age = unsafe { fr_viewer_window_drop_age(native.handle.as_ptr()) };
                self.captured = self
                    .clock_at
                    .and_then(|at| at.checked_sub(Duration::from_millis(u64::from(age))));
            }
            12 => self.data = true,
            _ => {}
        }
    }
    fn finish(&mut self, native: &Native<'_>, fresh: bool) {
        if !self.data {
            return;
        }
        let mut accepted = false;
        if fresh
            && native.shared.live()
            && native.shared.file_drops.ready()
            && let Some(captured) = self.captured.filter(|at| at.elapsed() < file_drop::MAX_AGE)
        {
            let buffer = self
                .buffer
                .get_or_insert_with(|| vec![0; file_drop::MAX_BYTES].into_boxed_slice());
            #[allow(clippy::cast_possible_truncation)] // MAX_BYTES is a small constant.
            // SAFETY: fixed-size owned byte storage; C checks the supplied cap,
            // writes only the retained property and never retains this pointer.
            let length = unsafe {
                fr_viewer_window_drop_read(
                    native.handle.as_ptr(),
                    buffer.as_mut_ptr(),
                    file_drop::MAX_BYTES as u32,
                )
            } as usize;
            if length <= buffer.len()
                && let Ok(paths) = file_drop::paths(&buffer[..length])
            {
                accepted = native.shared.file_drops.publish(paths, captured);
            }
            buffer.fill(0);
        }
        // This acknowledges only local selection admission. The upload panel
        // and original sender's receipts report preparation and host publication.
        // SAFETY: finish the same bounded native drop after the whole event batch.
        unsafe { fr_viewer_window_drop_complete(native.handle.as_ptr(), i32::from(accepted)) };
        self.clock_at = None;
        self.captured = None;
        self.data = false;
    }
}
fn lifecycle_event(
    shared: &Shared,
    mapped: &mut bool,
    close_started: &mut Option<Instant>,
    kind: u32,
) -> Option<StopReason> {
    match kind {
        0 => None,
        1 => {
            *mapped = true;
            None
        }
        2 => Some(StopReason::Hidden),
        3 => Some(StopReason::WindowLost),
        4 => Some(StopReason::GeometryChanged),
        5 if *mapped && shared.orderly_close.load(Ordering::Acquire) != CLOSE_DISARMED => {
            shared.focus_loss_recovery.cancel();
            shared.display_switch.cancel();
            shared.resize.cancel();
            // The first WM request fixes the local deadline. Repeated
            // requests never reset it. Keep the drawable owned until the
            // original observation loop retires its decoder; all other
            // negative native events and direct stop still fence NOW.
            if close_started.is_none() {
                *close_started = Some(Instant::now());
                shared
                    .orderly_close
                    .store(CLOSE_REQUESTED, Ordering::Release);
                shared.notify();
            }
            None
        }
        5 => {
            shared.focus_loss_recovery.cancel();
            shared.display_switch.cancel();
            shared.resize.cancel();
            // Publish native WM intent before stop cancels the session:
            // another thread may observe cancellation before User.
            // This unarmed path still stops immediately, with no grace.
            shared
                .orderly_close
                .store(CLOSE_REQUESTED, Ordering::Release);
            Some(StopReason::User)
        }
        _ => Some(StopReason::NativeFailure),
    }
}
fn record_resize(shared: &Shared, width: u32, height: u32, native: bool) -> bool {
    shared.focus_loss_recovery.invalidate();
    if shared.orderly_close.load(Ordering::Acquire) == CLOSE_REQUESTED
        || shared.display_switch.requested().is_some()
        || !shared.resize.begin(width, height, || {
            shared.state.load(Ordering::Acquire) == 1
                && !shared.session.is_stopped()
                && shared
                    .first_stop
                    .compare_exchange(
                        0,
                        StopReason::GeometryChanged as u8,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
        })
        || (native && !shared.resize.observe(width, height))
    {
        shared.resize.cancel();
        return false;
    }
    // First-cause reservation above is not public Stopped. Fence before publishing.
    shared.stop(StopReason::GeometryChanged);
    true
}
fn native_resize(native: &Native<'_>) -> bool {
    let (mut width, mut height) = (0, 0);
    // SAFETY: sole native owner and writable scalars. These values came only
    // from a real ConfigureNotify on this exact owned drawable.
    (unsafe { fr_viewer_window_resized(native.handle.as_ptr(), &raw mut width, &raw mut height) }
        == 1)
        && record_resize(native.shared, width, height, true)
}
/// Input is already fenced. Coalesce at most 64 native events and 100 ms,
/// ending after two quiet turns; lifecycle/flood failures erase the request.
/// No new native query, input event, gesture or file operation is admitted.
fn drain_resize_events(native: &Native<'_>) {
    let until = Instant::now() + Duration::from_millis(100);
    let mut quiet = Instant::now() + TURN * 2;
    let mut events = 0;
    while events < TURN_EVENTS {
        if !native.shared.resize.pending() {
            return;
        }
        let mut kind = 0;
        // SAFETY: original exclusive native owner, one writable scalar.
        match unsafe { fr_viewer_window_resize_next(native.handle.as_ptr(), &raw mut kind) } {
            0 if Instant::now() >= until
                || (native.shared.resize.observed() && Instant::now() >= quiet) =>
            {
                native.shared.resize.seal();
                return;
            }
            0 => {
                thread::sleep(TURN);
                continue;
            }
            1 if Instant::now() >= until => {
                native.shared.resize.cancel();
                return;
            }
            1 => events += 1,
            _ => {
                native.shared.resize.cancel();
                return;
            }
        }
        match kind {
            4 if native_resize(native) => {
                quiet = Instant::now() + TURN * 2;
            }
            0 | 1 | 6..=12 | 14..=17 => {}
            _ => {
                if kind == 5 {
                    native
                        .shared
                        .orderly_close
                        .store(CLOSE_REQUESTED, Ordering::Release);
                }
                native.shared.resize.cancel();
                return;
            }
        }
    }
    native.shared.resize.cancel();
}
#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
struct Gestures {
    control: bool,
    display: bool,
    control_invalidated: bool,
    display_invalidated: bool,
}
/// Publish neither gesture until the complete native batch passes lifecycle
/// and flood checks. Every refusal fences the same original window owner.
fn drain_events(
    native: &Native<'_>,
    gesture: &mut ControlGesture,
    display: &mut DisplayGesture,
    files: &mut FileGesture,
    mapped: &mut bool,
    close_started: &mut Option<Instant>,
    turn: Instant,
) -> Option<Gestures> {
    let shared = native.shared;
    let mut observed = Gestures::default();
    for _ in 0..TURN_EVENTS {
        if !shared.live() {
            return None;
        }
        let mut kind = 0;
        let before = Instant::now();
        // SAFETY: single thread exclusively owns the handle; writable scalar.
        match unsafe { fr_viewer_window_next(native.handle.as_ptr(), &raw mut kind) } {
            0 => return Some(observed),
            1 => {}
            _ => {
                shared.stop(StopReason::NativeFailure);
                return None;
            }
        }
        let reason = match kind {
            4 if native_resize(native) => return None,
            19 => {
                shared.focus_loss_recovery.invalidate();
                None
            }
            18 => {
                shared.resize.cancel();
                Some(StopReason::GeometryChanged)
            }
            6 => {
                observed.control = true;
                None
            }
            7 | 8 => {
                observed.control = false;
                observed.control_invalidated = true;
                if kind == 8 {
                    display.invalidate(native);
                    observed.display = false;
                    observed.display_invalidated = true;
                }
                gesture
                    .invalidate(native, kind == 8)
                    .err()
                    .map(|()| StopReason::NativeFailure)
            }
            9 => {
                gesture.barrier_at = Some(turn);
                None
            }
            10..=12 => {
                files.event(native, kind, before);
                None
            }
            13 => {
                observed.control = false;
                observed.control_invalidated = true;
                observed.display = false;
                observed.display_invalidated = true;
                display.invalidate(native);
                gesture
                    .invalidate(native, false)
                    .err()
                    .map(|()| StopReason::NativeFailure)
                    .or_else(|| shared.automation_focus.lost().err())
            }
            14 => {
                observed.display = true;
                None
            }
            15 | 16 => {
                observed.display = false;
                observed.display_invalidated = true;
                display.invalidate(native);
                None
            }
            17 => {
                display.barrier_at = Some(turn);
                None
            }
            _ => lifecycle_event(shared, mapped, close_started, kind),
        };
        if let Some(reason) = reason {
            shared.stop(reason);
            return None;
        }
    }
    shared.stop(StopReason::EventFlood);
    None
}
fn run(shared: &Shared, display: &CString, started: Instant) {
    let Some(native) = open_native(shared, display) else {
        return;
    };
    run_window(&native, started);
    // Close the first-cause reservation before checking for a pending resize.
    // An input reader cannot start a new intent after this retirement fence.
    shared.stop(StopReason::SessionEnded);
    if shared.resize.pending() {
        drain_resize_events(&native);
    }
    if shared.focus_loss_recovery.pending(Instant::now()) {
        verify_focus_loss(&native);
    }
}
/// The original input session is already fenced. Query only this same native
/// window's map state and geometry, then drain its lifecycle metadata. The
/// deadline includes the time since input first requested verification; no
/// gestures, file drops, key queries, grabs or new input are serviced here.
fn verify_focus_loss(native: &Native<'_>) {
    let shared = native.shared;
    let gate = &shared.focus_loss_recovery;
    if !gate.pending(Instant::now())
        // SAFETY: the original thread exclusively owns this live handle.
        || unsafe { fr_viewer_window_recovery_begin(native.handle.as_ptr()) } != 1
    {
        gate.cancel();
        return;
    }
    let mut confirmed = false;
    let mut quiet = Instant::now() + TURN * 2;
    let mut events = 0;
    while gate.pending(Instant::now()) && events < TURN_EVENTS {
        let mut kind = 0;
        // SAFETY: original owner and one writable scalar; no callbacks.
        match unsafe { fr_viewer_window_recovery_next(native.handle.as_ptr(), &raw mut kind) } {
            0 => {
                if confirmed && Instant::now() >= quiet {
                    let _ = gate.seal(Instant::now());
                    return;
                }
                if !confirmed {
                    // SAFETY: fixed-size replies for this owner's two requests.
                    match unsafe { fr_viewer_window_recovery_poll(native.handle.as_ptr()) } {
                        0 => {}
                        1 => {
                            confirmed = true;
                            quiet = Instant::now() + TURN * 2;
                            // Polling replies may buffer additional events.
                            // Drain those before accepting a quiet interval.
                            continue;
                        }
                        _ => break,
                    }
                }
                thread::sleep(TURN);
            }
            1 if matches!(kind, 0 | 13) => {
                events += 1;
                quiet = Instant::now() + TURN * 2;
            }
            1 => {
                if kind == 5 {
                    shared
                        .orderly_close
                        .store(CLOSE_REQUESTED, Ordering::Release);
                }
                break;
            }
            _ => break,
        }
    }
    gate.cancel();
}
fn run_window(native: &Native<'_>, started: Instant) {
    let shared = native.shared;
    let mut mapped = false;
    let mut close_started: Option<Instant> = None;
    let mut gesture = ControlGesture::default();
    let mut display = DisplayGesture::default();
    let mut files = FileGesture::default();
    let mut focus = focus::Probe::default();
    let mut previous_turn = Instant::now();
    let mut resize_offered = false;
    loop {
        if shared.resize.pending() {
            return;
        }
        if !shared.live() {
            return;
        }
        if close_started.is_some_and(|at| at.elapsed() >= CLOSE_TIMEOUT)
            || shared
                .display_switch
                .requested()
                .is_some_and(|at| at.elapsed() >= CLOSE_TIMEOUT)
        {
            shared.stop(StopReason::CloseExpired);
            return;
        }
        if !mapped && started.elapsed() >= MAP_TIMEOUT {
            shared.stop(StopReason::MappingExpired);
            return;
        }
        let turn = Instant::now();
        let fresh = turn.duration_since(previous_turn) < choice::MAX_AGE;
        if !resize_offered && let Some((width, height)) = shared.resize.limits() {
            // SAFETY: only this native thread changes the original window's hints.
            if unsafe { fr_viewer_window_resize_offer(native.handle.as_ptr(), width, height) } != 1
            {
                shared.stop(StopReason::NativeFailure);
                return;
            }
            resize_offered = true;
        }
        if gesture.offer(native).is_err() {
            shared.stop(StopReason::NativeFailure);
            return;
        }
        if display.offer(native).is_err() {
            shared.stop(StopReason::NativeFailure);
            return;
        }
        files.tick(native, fresh);
        let Some(observed) = drain_events(
            native,
            &mut gesture,
            &mut display,
            &mut files,
            &mut mapped,
            &mut close_started,
            turn,
        ) else {
            return;
        };
        if gesture
            .finish(
                native,
                observed.control,
                fresh && !observed.control_invalidated,
            )
            .is_err()
        {
            shared.stop(StopReason::NativeFailure);
            return;
        }
        if display
            .finish(
                native,
                observed.display,
                fresh && !observed.display_invalidated,
            )
            .is_err()
        {
            shared.stop(StopReason::NativeFailure);
            return;
        }
        files.finish(native, fresh && turn.elapsed() < choice::MAX_AGE);
        if let Err(reason) = focus.tick(native) {
            shared.stop(reason);
            return;
        }
        previous_turn = turn;
        if mapped
            && shared.live()
            && shared
                .state
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            shared.notify();
        }
        thread::sleep(TURN);
    }
}

// Exclusive borrowing prevents concurrent ready futures from replacing each
// other's registration. Recheck after registration to close the map/stop race.
struct Ready<'a> {
    window: &'a mut ViewerWindow,
}
impl Future for Ready<'_> {
    type Output = Result<X11Target, Error>;
    fn poll(self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<Self::Output> {
        let shared = &self.window.control.0;
        if self.window.control.status() == Status::Opening {
            let mut waiter = shared
                .waiter
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !waiter
                .as_ref()
                .is_some_and(|wake| wake.will_wake(task.waker()))
            {
                *waiter = Some(task.waker().clone());
            }
        }
        match self.window.control.status() {
            Status::Opening => Poll::Pending,
            Status::Mapped => Poll::Ready(self.window.control.target()),
            Status::CloseRequested | Status::DisplaySwitchRequested => {
                Poll::Ready(Err(Error::NotReady))
            }
            Status::Stopped(reason) => Poll::Ready(Err(Error::NativeStopped(reason))),
        }
    }
}
impl Drop for Ready<'_> {
    fn drop(&mut self) {
        self.window
            .control
            .0
            .waiter
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
}

#[cfg(test)]
mod tests;
