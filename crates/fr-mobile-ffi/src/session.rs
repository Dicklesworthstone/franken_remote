//! One viewer session on its own thread: frd's reconnecting supervisor over
//! an installed-daemon or named (`MagicDNS` + strict `WebPKI`) client, the
//! platform's in-process presenter, and the granted event source the app's
//! input calls push into.
//!
//! The app's main thread never blocks on the session. It polls events,
//! copies the newest picture, reports what it actually drew, and pushes input;
//! each input call takes one short lock and either queues one event in frd's
//! bounded source or refuses. Physical key bursts may wait in the app while
//! that source is busy. A completed Unicode value is captured synchronously
//! once, or refused whole; the app never queues or retries it. Other native
//! input failures end control (frd's contract for a producer); so do closing,
//! backgrounding and an invisible view. Ending control ends the session (`CONTROL_STOPPED` when
//! this device stopped it); viewing again is a new session.
mod clipboard;
mod completion;
pub mod connection;
mod control_policy;
mod control_request;
mod display;
mod download;
mod file_offer;
mod files;
mod focus_close;
mod key_capture;
mod local_cursor_adapter;
mod playback;
mod text;
mod typing;
#[cfg(any(target_os = "ios", target_os = "macos"))]
mod upload;

pub use clipboard::Report as ClipboardReport;
#[cfg(test)]
use completion::classify;
pub use completion::end;
pub(crate) use completion::tailnet_end;
use completion::{LocalStop, ending, requested_terminal};
use control_policy::requested_capabilities;
pub use control_request::{Request as ControlRequest, State as ControlState};
pub use display::{
    Choice as DisplayChoice, Error as DisplayError, MAX_CHOICES as MAX_DISPLAY_CHOICES,
    Request as DisplayRequest,
};
pub use download::{Download, Receipt as DownloadReceipt, Report as DownloadReport};
pub use files::{MAX_UPLOADS, PreparedUpload, Report as UploadReport, Upload};
pub use frd::native_files::{
    ConflictPolicy as DownloadConflictPolicy, DirectoryRefusal as DownloadRefusal,
    Limits as DownloadLimits,
};
pub use playback::{Playback, PlaybackFactory};
pub use text::{CapturedText, TextDraft};
#[cfg(any(target_os = "ios", target_os = "macos"))]
pub(crate) use upload::Error as UploadError;

use crate::{
    events::{self, Event, Events, kind, state},
    input::{self, ScrollAccumulator},
    local_cursor,
    video::{Cursor, Decoder, FrameSlot},
};
use asupersync::{
    cx::Cx,
    runtime::RuntimeBuilder,
    time::sleep,
    types::{Budget, CancelKind},
};
use fr_client::input::viewport::SurfaceRect;
use fr_core::input::{DesktopPoint, InputBounds, KeyTransition, ScrollUnit};
use fr_core::input_submission::Capability;
use fr_media::{
    access_unit::EncodedAccessUnit,
    freshness::{ClockPolicy, Error as FreshnessError},
    hevc::DecoderRecord,
    worker::{
        Configuration as WorkerConfiguration, Error as WorkerError, overlay::Update as CursorUpdate,
    },
};
use fr_wire::display::{Catalog, Display};
use frd::{
    media::PresentationStage,
    native_connection::{
        Configuration, PinWatch,
        reconnect::{self, Application, CallbackError, Failure, Status},
    },
    session_startup::{
        ControlledViewer, ControlledViewerError, InteractiveViewerState, NativeObserver,
        ObserverError, ObserverPolicy, Presentation, StreamingViewerControl, StreamingViewerError,
        Viewer, ViewerControl,
        viewer_events::{
            ClientInstant, Event as InputEvent, InputContext, Layout, LocalPoint, Located,
            NativeCapture, PositionedAction, Source,
        },
    },
    worker::{Deadline, Launch, LocalPresenter, LocalRetirement},
};
use std::{
    cell::RefCell,
    future::{Future, poll_fn},
    ops::ControlFlow,
    pin::pin,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering},
    },
    task::Poll,
    time::{Duration, Instant},
};

/// Input call results (`FR_INPUT_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputResult {
    Sent,
    /// Accepted locally with nothing to send yet (a sub-line scroll).
    Pending,
    NotControlled,
    Outside,
    Unsupported,
    Invalid,
    /// The push failed: control (and with it this session) is ending.
    ControlLost,
    /// Nothing was accepted because input is busy or the text context is not
    /// ready. Physical keys may be paced; completed text must be discarded.
    Busy,
    /// The app is in the background ([`Shared::set_active`]): nothing was
    /// sent or queued, and control continues. Drop the event; never retry it.
    Inactive,
}

/// A native event's original input source, picture mapping and exclusive send
/// deadline. Capture BEFORE native coordinate conversion or queue waits, then
/// charge the event's native queue age. This token grants no authority.
/// No Debug: the mapping belongs to private input state.
pub struct CapturedInput {
    capture: key_capture::Capture,
    layout: Layout,
    picture: (u32, u32),
    /// Original readiness epoch, never reacquired when queued scroll submits.
    /// Optional so held-button release cleanup retains its existing behavior
    /// while new input is fenced or the view is temporarily suspended.
    context: Option<InputContext>,
}
impl CapturedInput {
    /// Charge time already spent in the native event queue. Call once, after
    /// capture, with the native clock sampled after the source-clock sample.
    pub fn with_queue_age(mut self, age: Duration) -> Option<Self> {
        self.capture = self.capture.with_queue_age(age)?;
        Some(self)
    }

    fn current(&self, granted: &Granted) -> bool {
        granted
            .source
            .clock()
            .is_ok_and(|now| self.capture.current(&granted.stop, now.0))
    }
}

/// A single key captured from one original grant. Busy retries must retain this
/// exact value; creating another capture would grant old input a new lifetime.
/// No Debug: physical keys are content, never diagnostics.
pub struct CapturedKey {
    slot: usize,
    key: fr_core::input::PhysicalKey,
    pressed: bool,
    capture: CapturedInput,
}

/// One file chooser's original input source and uninterrupted visible view.
/// Contains no file path, ticket, or authority and is never refreshed in place.
#[derive(Clone)]
pub struct FileChoiceContext {
    input: frd::session_startup::viewer_events::InputContext,
    /// Exact original grant identity, retained even after that grant is gone.
    /// A native callback may stop this token, never a replacement source.
    stop: Arc<AtomicBool>,
}
impl CapturedKey {
    /// Charge native queue time without changing the original source or stamp.
    pub fn with_queue_age(mut self, age: Duration) -> Option<Self> {
        self.capture = self.capture.with_queue_age(age)?;
        Some(self)
    }
}

#[derive(Clone)]
pub struct Config {
    pub target: connection::Target,
    pub port: u16,
    pub control: bool,
    /// Optional native text clipboard for a controlling Windows or iOS client.
    /// Observation never configures or advertises native clipboard access.
    pub clipboard: bool,
    /// One explicit, already selected local file. Clones retain its original
    /// one-use owner; replacement sessions must omit it rather than replay it.
    pub upload: Option<Arc<Upload>>,
    /// An explicitly selected, pinned local destination for this original
    /// controlled session. Replacements must omit it rather than replay consent.
    pub download: Option<Arc<Download>>,
    /// The largest picture this device shows 1:1 (`scaled-picture`); `None`
    /// keeps the host's native pixels.
    pub picture: Option<(u32, u32)>,
    /// Select only from each attempt's current approved display catalog.
    pub display: DisplayChoice,
}

/// The granted producer frd owns for this session (see `NativeCapture`).
struct Capture {
    stop: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
    cursor: Option<Arc<local_cursor::Owner>>,
}
impl NativeCapture for Capture {
    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(cursor) = &self.cursor {
            cursor.stop();
        }
    }
    fn try_reap(&mut self) -> bool {
        self.released.load(Ordering::SeqCst)
            && self.cursor.as_ref().is_none_or(|cursor| cursor.completed())
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The granted session's event source and the layout it was attached with.
struct Granted {
    source: Source,
    opened: ClientInstant,
    layout: Layout,
    picture: (u32, u32),
    stop: Arc<AtomicBool>,
    released: Arc<AtomicBool>,
    keys: [bool; 256],
    buttons: [bool; 5],
    /// Where the host last saw the pointer: an app switch releases held
    /// buttons here, as no later native point exists.
    last: Option<Located>,
    scroll: ScrollAccumulator,
    scroll_context: Option<InputContext>,
    /// Last checked send bound for this exact text context. The native Send
    /// gesture freezes it; later renewals cannot extend a queued commit.
    text_window: Option<(
        frd::session_startup::viewer_events::TextContext,
        ClientInstant,
    )>,
    key_window: Option<(
        frd::session_startup::viewer_events::InputContext,
        ClientInstant,
    )>,
    typing: input::typing::Batches<typing::Capture>,
}
impl Drop for Granted {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.source.stop();
        self.released.store(true, Ordering::SeqCst);
    }
}

/// Published together with one granted producer. Its short publication lock
/// never performs native work and never waits for the granted/source lock.
/// The independent control fence stops queued dispatch while that lock is busy.
struct FocusOwner {
    original: focus_close::Original,
    control: ViewerControl,
}

/// Original approved display coordinates, retained with their frame owner.
/// Encoded pictures may be smaller; decoder configuration cannot change this
/// scope within an attempt.
#[derive(Clone, Copy)]
struct PresentationDisplay {
    attempt: u64,
    size: (u32, u32),
}

struct PresentationControl {
    attempt: u64,
    control: StreamingViewerControl,
}

/// Everything the app's threads and the session thread share.
pub struct Shared {
    pub events: Events,
    pub frames: FrameSlot,
    pub cursor: Mutex<Cursor>,
    local_cursor: Option<local_cursor::Hub>,
    granted: Mutex<Option<Granted>>,
    focus_owner: Mutex<Option<FocusOwner>>,
    clipboard: clipboard::Clipboard,
    /// Optional iOS playback lifetime. The native output observes this same
    /// irreversible stop flag independently of the session executor.
    playback_control: Option<Arc<crate::playback_state::Control>>,
    /// Published only after the original session thread returns normally,
    /// including retained auxiliary cleanup and final receipt collection.
    clipboard_collected: AtomicBool,
    upload: Option<Arc<Upload>>,
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    upload_selection: Mutex<crate::upload_selection::Selections<PreparedUpload>>,
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    upload_preparing: AtomicBool,
    /// Positive collection of original source owners, distinct from the
    /// terminal result published before a failed bounded cleanup completes.
    upload_sources_released: AtomicBool,
    download: Option<Arc<Download>>,
    close: AtomicBool,
    want_control: AtomicBool,
    /// Keep control: ask for it again whenever this session can (each new
    /// attempt after an internal reconnect, the app returning to the front).
    auto_control: AtomicBool,
    control_capable: bool,
    control_requests: Mutex<control_request::Requests>,
    control_retirement: control_request::Retirement,
    requesting_control: AtomicBool,
    visible: AtomicBool,
    /// The app is in the foreground. Only [`Shared::set_active`] clears it;
    /// shells that never call it (iOS) stay active.
    active: AtomicBool,
    /// How many times the view went from visible to hidden: a control
    /// request made before a hide never completes after it.
    hides: AtomicU64,
    /// [`LocalStop`] code, 0 until this device stopped control.
    local_stop: AtomicU32,
    serving: AtomicBool,
    finished: AtomicBool,
    /// The original service and bounded cleanup succeeded for a local close.
    /// Published before `finished`; never inferred from the UI's end code.
    orderly_closed: AtomicBool,
    /// Positive bounded cleanup plus the original reconnect policy. Finished
    /// alone can still mean auxiliary native owners are being retained.
    reconnect_ready: AtomicBool,
    /// An active native controller requested an orderly close specifically
    /// because its original window lost focus. Hidden remains its end reason.
    focus_close_requested: AtomicBool,
    /// Positive original service/cleanup proof for that focus-close request.
    focus_closed: AtomicBool,
    picture: Mutex<(u32, u32)>,
    display: Mutex<Option<PresentationDisplay>>,
    /// The original protocol owner's live deadline, shared with the native
    /// renderer. Cleanup withdraws it before waiting for native work.
    presentation_control: Mutex<Option<PresentationControl>>,
    full_range: AtomicBool,
    hardware: AtomicI32,
    pin: Mutex<Option<String>>,
    detail: Mutex<Option<String>>,
    display_selection: Mutex<display::Selection>,
    end: AtomicU32,
    started: Instant,
    first_view_micros: AtomicU64,
}
impl Shared {
    /// The optional native UI exchange. Its owner belongs to one exact grant,
    /// and reports only cursor effects, never input or visible-frame evidence.
    pub fn local_cursor(&self) -> Option<&local_cursor::Hub> {
        self.local_cursor.as_ref()
    }

    /// Original approved display dimensions for this live frame owner.
    /// A lossy VIDEO notification is not a geometry authority. The frame gate
    /// prevents an earlier attempt's dimensions from describing a new picture.
    pub fn display_for(&self, attempt: u64) -> Option<(u32, u32)> {
        self.frames
            .with_current(attempt, || {
                if self.close.load(Ordering::SeqCst) || self.finished() {
                    return None;
                }
                self.display
                    .lock()
                    .ok()?
                    .filter(|display| display.attempt == attempt)
                    .map(|display| display.size)
            })
            .ok()
            .flatten()
    }

    /// Original display dimensions for a retained app-visible frame id.
    /// Attempt generations never repeat. A reconnect between either snapshot
    /// below and the guarded lookup therefore refuses instead of supplying
    /// the replacement display's coordinates for an older picture.
    pub fn display_for_frame(&self, frame: u64) -> Option<(u32, u32)> {
        let attempt = self.frames.app_id(0);
        if frame == 0 || frame != self.frames.app_id(frame) {
            return None;
        }
        self.display_for(attempt)
    }

    /// Final presentation liveness for this original frame owner. The protocol
    /// handle samples its own published observation deadline even if the session
    /// task is not running. Geometry alone, or a replacement control, cannot
    /// authorize pixels. No metadata lock survives this call or reaches native
    /// presentation, and this method cannot renew the original deadline.
    pub fn presentation_live(&self, attempt: u64) -> bool {
        let Ok(slot) = self.presentation_control.lock() else {
            return false;
        };
        let Some(original) = slot.as_ref().filter(|original| original.attempt == attempt) else {
            return false;
        };
        attempt != 0
            && self.frames.app_id(0) == attempt
            && !self.close.load(Ordering::SeqCst)
            && !self.finished()
            && !original.control.is_stopped()
    }

    fn bind_presentation_control(
        &self,
        attempt: u64,
        control: StreamingViewerControl,
    ) -> Result<(), ()> {
        let previous = self
            .frames
            .with_current(attempt, || {
                let mut slot = self.presentation_control.lock().map_err(|_| ())?;
                if self.close.load(Ordering::SeqCst)
                    || self.finished()
                    || control.is_stopped()
                    || slot
                        .as_ref()
                        .is_some_and(|original| original.attempt == attempt)
                {
                    return Err(());
                }
                Ok(slot.replace(PresentationControl { attempt, control }))
            })
            .map_err(|_| ())??;
        drop(previous);
        Ok(())
    }

    fn retire_presentation_control(&self) {
        let previous = self
            .presentation_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        drop(previous);
    }

    /// Copy only bounded cursor metadata for the original retained picture.
    /// The callback runs under the frame and cursor gates: it must not allocate,
    /// call native code or acquire any other session lock.
    #[cfg(any(target_os = "ios", target_os = "macos", test))]
    pub(crate) fn with_cursor_for_frame<T>(
        &self,
        frame: u64,
        sequence: u64,
        bounded_copy: impl FnOnce(&Cursor) -> T,
    ) -> Option<T> {
        let attempt = self.frames.app_id(0);
        self.frames
            .with_current(attempt, || {
                if self.close.load(Ordering::SeqCst)
                    || self.finished()
                    || frame == 0
                    || frame != self.frames.app_id(frame)
                    || sequence == 0
                    || sequence > self.frames.sequence()
                {
                    return None;
                }
                let display = {
                    let display = self.display.lock().ok()?;
                    display.filter(|display| display.attempt == attempt)?.size
                };
                let cursor = self.cursor.lock().ok()?;
                if cursor.attempt != attempt
                    || cursor.generation == 0
                    || (cursor.source_width, cursor.source_height) != display
                    || sequence <= cursor.frame_after
                {
                    return None;
                }
                Some(bounded_copy(&cursor))
            })
            .ok()
            .flatten()
    }

    fn clear_presentation(&self) {
        self.retire_presentation_control();
        self.frames.clear();
        if let Ok(mut cursor) = self.cursor.lock() {
            let _ = cursor.reset(0, self.frames.sequence());
            cursor.visible = false;
            cursor.rgba.clear();
        }
    }

    /// Commit a native decoder's bounded metadata after it returns, while its
    /// original frame owner is still live. Native creation, probing and drops
    /// stay outside the frame gate. Retirement acquires that gate before
    /// publishing ENDED, so no delayed completion can append another VIDEO.
    fn publish_configuration(
        &self,
        attempt: u64,
        display: (u32, u32),
        picture: (u32, u32),
        full_range: bool,
        hardware: Option<bool>,
    ) -> Result<(), WorkerError> {
        self.frames
            .with_current(attempt, || {
                if self.close.load(Ordering::SeqCst) || self.finished() {
                    return Err(WorkerError::WrongEpoch);
                }
                let mut original = self
                    .display
                    .lock()
                    .map_err(|_| WorkerError::NativeFailure)?;
                if !fr_wire::display::picture::is_picture(display, picture)
                    || original
                        .is_some_and(|value| value.attempt == attempt && value.size != display)
                {
                    return Err(WorkerError::GeometryChanged);
                }
                let previous = self
                    .picture
                    .lock()
                    .map(|mut p| std::mem::replace(&mut *p, picture))
                    .map_err(|_| WorkerError::NativeFailure)?;
                *original = Some(PresentationDisplay {
                    attempt,
                    size: display,
                });
                drop(original);
                // A changed picture invalidates the original control layout.
                // No native call runs here; the independent authority owner
                // performs release/cleanup after the granted source is stopped.
                if previous != (0, 0) && previous != picture {
                    self.stop_control(Some(LocalStop::PictureChanged));
                }
                self.hardware
                    .store(hardware.map_or(-1, i32::from), Ordering::Relaxed);
                self.full_range.store(full_range, Ordering::Relaxed);
                self.events.push(Event {
                    kind: kind::VIDEO,
                    picture_width: picture.0,
                    picture_height: picture.1,
                    ..Event::default()
                });
                Ok(())
            })
            .map_err(worker_error)?
    }

    #[cfg(test)]
    fn new() -> Self {
        Self::with_control(true)
    }
    #[cfg(test)]
    fn with_control(control_capable: bool) -> Self {
        Self::with_auxiliary(control_capable, false, None, None)
    }
    fn with_auxiliary(
        control_capable: bool,
        clipboard: bool,
        upload: Option<Arc<Upload>>,
        download: Option<Arc<Download>>,
    ) -> Self {
        Self {
            events: Events::default(),
            frames: FrameSlot::default(),
            cursor: Mutex::default(),
            local_cursor: None,
            granted: Mutex::default(),
            focus_owner: Mutex::default(),
            clipboard: clipboard::Clipboard::new(
                control_capable && clipboard && cfg!(any(windows, target_os = "ios")),
            ),
            playback_control: None,
            clipboard_collected: AtomicBool::new(false),
            upload_sources_released: AtomicBool::new(upload.is_none()),
            upload,
            #[cfg(any(target_os = "ios", target_os = "macos"))]
            upload_selection: Mutex::default(),
            #[cfg(any(target_os = "ios", target_os = "macos"))]
            upload_preparing: AtomicBool::new(false),
            download,
            close: AtomicBool::new(false),
            want_control: AtomicBool::new(false),
            auto_control: AtomicBool::new(false),
            control_capable,
            control_requests: Mutex::default(),
            control_retirement: control_request::Retirement::default(),
            requesting_control: AtomicBool::new(false),
            visible: AtomicBool::new(false),
            active: AtomicBool::new(true),
            hides: AtomicU64::new(0),
            local_stop: AtomicU32::new(0),
            serving: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            orderly_closed: AtomicBool::new(false),
            reconnect_ready: AtomicBool::new(false),
            focus_close_requested: AtomicBool::new(false),
            focus_closed: AtomicBool::new(false),
            picture: Mutex::new((0, 0)),
            display: Mutex::default(),
            presentation_control: Mutex::default(),
            full_range: AtomicBool::new(false),
            hardware: AtomicI32::new(-1),
            pin: Mutex::default(),
            detail: Mutex::default(),
            display_selection: Mutex::default(),
            end: AtomicU32::new(u32::MAX),
            started: Instant::now(),
            first_view_micros: AtomicU64::new(0),
        }
    }
    /// Orderly close: a serving session sends its close; anything earlier
    /// is cancelled by the supervisor. Idempotent.
    pub fn close(&self) {
        self.close.store(true, Ordering::SeqCst);
        self.stop_playback();
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        self.clear_upload_selection();
        // Fence new native input immediately, but retain the original source
        // and its receipts until the existing close exchange and cleanup run.
        // Source::stop cancels in-flight service; using it here would turn an
        // explicit orderly close into an unconfirmed emergency cancellation.
        {
            let granted = self
                .granted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(granted) = granted.as_ref() {
                granted.stop.store(true, Ordering::SeqCst);
                granted.source.fence_for_close();
            }
        }
        self.clipboard.stop();
        if let Some(upload) = &self.upload {
            upload.retire();
        }
        if let Some(download) = &self.download {
            download.retire();
        }
        self.retire_control_request();
        self.retire_display();
    }
    /// Fence this exact active controller on native focus loss while retaining
    /// its source through the original orderly close and held-input cleanup.
    /// This never resumes control. A native shell may wait for `focus_closed`
    /// and a new local foreground choice before opening a fresh viewing owner.
    /// A stale callback, a failed input source or an earlier close cannot create
    /// that proof. `attempt` is the drawn frame's original `app_id(0)` scope.
    pub fn close_for_focus_loss(&self, attempt: u64) -> bool {
        self.close_original_input(attempt, LocalStop::Hidden)
    }

    /// A native producer lost an ordered event on this exact connection
    /// attempt. Claim its irreversible close under the original grant witness
    /// before cleanup, rather than checking an attempt then stopping whichever
    /// grant happens to exist later. No focus-cleanup success is implied.
    pub fn input_failed_for_attempt(&self, attempt: u64) -> bool {
        self.close_original_input(attempt, LocalStop::InputRefused)
    }

    fn close_original_input(&self, attempt: u64, reason: LocalStop) -> bool {
        {
            let Ok(owner) = self.focus_owner.lock() else {
                return false;
            };
            let Some(owner) = owner.as_ref() else {
                return false;
            };
            if self.finished()
                || !self.serving.load(Ordering::SeqCst)
                || !self.visible.load(Ordering::SeqCst)
                || !owner
                    .original
                    .claim(attempt, self.frames.app_id(0), &self.close)
            {
                return false;
            }
            // Close is claimed for this published original without waiting on
            // native/file admission. A competing callback cannot drop the
            // retained source when it notices this permanent input fence.
            owner.control.fence_for_close();
            if self
                .local_stop
                .compare_exchange(0, reason as u32, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return false;
            }
            // Cleanup retires this witness under the same short lock before
            // any later attempt may begin. Publish the request here, so fast
            // original cleanup cannot race the callback out of its real proof.
            self.focus_close_requested
                .store(reason == LocalStop::Hidden, Ordering::SeqCst);
            self.events.state(state::CONTROL_ENDED, 0);
        }
        // The close fence precedes every auxiliary/native cleanup. Hiding a
        // closing owner retains its already-fenced input source, never revives it.
        self.set_visible(false);
        self.clipboard.stop();
        if let Some(upload) = &self.upload {
            upload.retire();
        }
        if let Some(download) = &self.download {
            download.retire();
        }
        self.retire_display();
        true
    }
    /// A new native picker request, published only after host approval. The
    /// original startup budget and transport continue while the UI decides.
    pub fn display_request(&self) -> Option<DisplayRequest> {
        let selection = self.display_selection.lock().ok()?;
        if self.close.load(Ordering::SeqCst) || self.finished() {
            return None;
        }
        selection.request()
    }
    pub fn display_request_current(&self, request: &DisplayRequest) -> bool {
        self.display_selection.lock().is_ok_and(|selection| {
            !self.close.load(Ordering::SeqCst) && !self.finished() && selection.current(request)
        })
    }
    /// Queue one handle from this exact original catalog. Acceptance does not
    /// grant observation, input, a new deadline, or permission to switch later.
    pub fn select_display(
        &self,
        request: &DisplayRequest,
        handle: u128,
    ) -> Result<(), DisplayError> {
        let mut selection = self
            .display_selection
            .lock()
            .map_err(|_| DisplayError::Closed)?;
        if self.close.load(Ordering::SeqCst) || self.finished() {
            return Err(DisplayError::Closed);
        }
        selection.submit(request, handle)
    }
    /// Cancel only this still-current picker. A delayed old window cannot
    /// cancel the replacement attempt or a choice already submitted once.
    pub fn cancel_display(&self, request: &DisplayRequest) -> Result<(), DisplayError> {
        let mut selection = self
            .display_selection
            .lock()
            .map_err(|_| DisplayError::Closed)?;
        selection.cancel(request)?;
        self.close.store(true, Ordering::SeqCst);
        drop(selection);
        self.clipboard.stop();
        self.cancel_upload();
        self.cancel_download();
        self.stop_control(None);
        Ok(())
    }
    fn begin_display(&self) -> Result<(), ObserverError> {
        let mut selection = self
            .display_selection
            .lock()
            .map_err(|_| ObserverError::Application)?;
        if self.close.load(Ordering::SeqCst) || self.finished() {
            return Err(ObserverError::Application);
        }
        selection.begin();
        Ok(())
    }
    fn choose_display(&self, choice: DisplayChoice, catalog: &Catalog) -> Result<Option<u128>, ()> {
        let mut selection = self.display_selection.lock().map_err(|_| ())?;
        if self.close.load(Ordering::SeqCst) || self.finished() {
            return Err(());
        }
        selection.poll(choice, catalog).map_err(|_| ())
    }
    fn retire_display(&self) {
        self.display_selection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retire();
    }
    pub fn finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }
    /// A completed local close whose original service and cleanup succeeded,
    /// with no adverse terminal report or local control stop. A resize may
    /// open a new viewing session only after this; control needs a fresh choice.
    pub fn orderly_closed(&self) -> bool {
        self.finished() && self.end_code() == end::OK && self.orderly_closed.load(Ordering::SeqCst)
    }
    /// The original bounded cleanup completed and its outcome permits a fresh
    /// connection. Late collection after failed cleanup never grants this.
    pub fn reconnect_ready(&self) -> bool {
        self.finished() && self.reconnect_ready.load(Ordering::SeqCst)
    }
    /// A focus-close whose original service AND cleanup succeeded. The public
    /// result stays `CONTROL_STOPPED` / `Hidden`; merely seeing that result or
    /// waiting longer cannot establish this separate proof.
    pub fn focus_closed(&self) -> bool {
        self.finished()
            && self.end_code() == end::CONTROL_STOPPED
            && self.focus_closed.load(Ordering::SeqCst)
    }
    /// The view is on screen (not backgrounded, covered or detached; a
    /// desktop app switch alone is [`Shared::set_active`]). Frames count as
    /// seen only while this holds; losing it ends control at once, and a
    /// pending control request with it.
    pub fn set_visible(&self, visible: bool) {
        let was = self.visible.swap(visible, Ordering::SeqCst);
        if !visible {
            self.clipboard.hide(was);
            if was {
                // Initial layout and display selection may cover the surface
                // before the admitted observer constructs its first output.
                // A genuine hide after any audio attempt retires playback;
                // close, foreground loss and Off always fence it immediately.
                if let Some(playback) = &self.playback_control {
                    playback.stop_if_attempted();
                }
                self.cancel_upload();
                self.cancel_download();
                self.hides.fetch_add(1, Ordering::SeqCst);
            }
            self.retire_control_request();
            // Close already fences native input and retains the source until
            // its original service settles. A repeated native hide must not
            // turn that orderly drain into an emergency source cancellation.
            if !self.close.load(Ordering::SeqCst) {
                self.stop_control(Some(LocalStop::Hidden));
            }
        }
    }
    /// The app left (`false`) or regained (`true`) the foreground while its
    /// view stays on screen: a desktop app switch, not a minimize or hide.
    /// Leaving first releases every key and button this grant sent a press
    /// for, then admits nothing (motion over the inactive window included)
    /// until the app is active again. The grant, its lease renewal, the
    /// clipboard lane and viewing all continue, so an app switch does not end
    /// the session (plan Phase 1 exit gate). Unsent control choices retire.
    /// Returning admits only new native events: a release of a key or button
    /// pressed in another app sends nothing, and nothing is replayed.
    ///
    /// `false` only when leaving and a release was refused: control is not
    /// paused with input held, and the shell must end it (an orderly
    /// [`Shared::close_for_focus_loss`], else a hide). A failed source has
    /// already dropped its grant, exactly as any push that loses control.
    #[must_use]
    pub fn set_active(&self, active: bool) -> bool {
        if active {
            self.active.store(true, Ordering::SeqCst);
            return true;
        }
        self.stop_playback();
        self.retire_control_request();
        let mut slot = self
            .granted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Closed under the grant lock: no event admitted after this point
        // can precede the releases below.
        self.active.store(false, Ordering::SeqCst);
        // A closing owner keeps its fenced source for that close's own
        // cleanup and submits nothing more (see `with_granted`).
        if self.close.load(Ordering::SeqCst) {
            return true;
        }
        let released = match slot.as_mut() {
            Some(granted) if !granted.stop.load(Ordering::SeqCst) => release_held(granted),
            _ => InputResult::Sent,
        };
        if released == InputResult::ControlLost {
            drop(slot.take());
            self.note_local_stop(LocalStop::InputRefused);
            self.events.state(state::CONTROL_ENDED, 0);
        }
        released == InputResult::Sent
    }
    /// The app is in the foreground (see [`Shared::set_active`]).
    pub fn active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    pub(crate) fn playback_control(&self) -> Option<&crate::playback_state::Control> {
        self.playback_control.as_deref()
    }
    fn stop_playback(&self) {
        if let Some(control) = &self.playback_control {
            control.stop();
        }
    }
    /// The legacy native/FFI choice can wait for this attempt's first view.
    /// Hiding, attempt retirement and reconnect discard it; they never carry
    /// the choice into another attempt. Native menus use the scoped API below.
    pub fn request_control(&self) {
        let Some(original) = self.control_retirement.capture() else {
            return;
        };
        self.request_control_at(original);
    }
    /// Keep control for this session's whole life: control is requested
    /// again each time it can be (a new attempt after an internal reconnect,
    /// the app back in front), not only once. A shell sets this for a viewer
    /// the user opened with control; Stop control is a new session without it.
    pub fn set_auto_control(&self, on: bool) {
        self.auto_control.store(on, Ordering::SeqCst);
    }
    pub fn auto_control(&self) -> bool {
        self.auto_control.load(Ordering::SeqCst)
    }
    fn request_control_at(&self, original: u64) {
        let Ok(_requests) = self.control_requests.lock() else {
            return;
        };
        if self.control_retirement.current(original)
            && self.control_capable
            && !self.close.load(Ordering::SeqCst)
            && self.local_stop.load(Ordering::SeqCst) == 0
            && !self.finished()
        {
            self.want_control.store(true, Ordering::SeqCst);
        }
    }
    /// A one-use request bound to the current ready, visible view. Merely
    /// obtaining or submitting it grants no input authority.
    pub fn control_request(&self) -> Option<ControlRequest> {
        let requests = self.control_requests.lock().ok()?;
        if !self.control_capable
            || !self.visible.load(Ordering::SeqCst)
            || self.close.load(Ordering::SeqCst)
            || self.local_stop.load(Ordering::SeqCst) != 0
            || self.finished()
        {
            return None;
        }
        requests.request()
    }
    /// Submit a current native menu choice once with its original queue age.
    /// The 250 ms bound includes this lock wait and the session callback wait.
    pub fn request_control_for(&self, request: &ControlRequest, queue_age: Duration) -> bool {
        let sampled = Instant::now();
        let Some(remaining) = control_request::MAX_GESTURE_AGE.checked_sub(queue_age) else {
            return false;
        };
        let Some(until) = sampled.checked_add(remaining) else {
            return false;
        };
        let Ok(mut requests) = self.control_requests.lock() else {
            return false;
        };
        if !self.control_capable
            || !self.visible.load(Ordering::SeqCst)
            || self.close.load(Ordering::SeqCst)
            || self.local_stop.load(Ordering::SeqCst) != 0
            || self.finished()
        {
            return false;
        }
        requests.submit(request, Instant::now(), until)
    }
    /// Current local control stage. A request, fresh image or negotiation is
    /// distinct from an attached host grant; UI labels use this snapshot.
    pub fn control_state(&self) -> ControlState {
        if self.finished() {
            return ControlState::Ended;
        }
        if self.close.load(Ordering::SeqCst) || self.local_stop.load(Ordering::SeqCst) != 0 {
            return ControlState::Closing;
        }
        if !self.control_capable {
            return ControlState::Unavailable;
        }
        if self.controlled() {
            return ControlState::Controlled;
        }
        if self.requesting_control.load(Ordering::SeqCst)
            || self.want_control.load(Ordering::SeqCst)
        {
            return ControlState::Requesting;
        }
        self.control_requests
            .lock()
            .map_or(ControlState::WaitingForView, |requests| {
                if requests.pending() {
                    ControlState::Requesting
                } else if requests.request().is_some() {
                    ControlState::Viewing
                } else {
                    ControlState::WaitingForView
                }
            })
    }
    /// Native mapping or lifecycle changes invalidate old menu choices before
    /// native cleanup. The next ready callback can offer a new local choice.
    pub fn retire_control_request(&self) {
        self.control_retirement.retire();
        let mut requests = self
            .control_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.want_control.store(false, Ordering::SeqCst);
        requests.retire();
    }
    fn refresh_control_request(&self, ready: bool) -> Result<(), ()> {
        let mut requests = self.control_requests.lock().map_err(|_| ())?;
        requests.ready(
            ready
                && self.control_capable
                && self.visible.load(Ordering::SeqCst)
                && self.active.load(Ordering::SeqCst)
                && !self.close.load(Ordering::SeqCst)
                && self.local_stop.load(Ordering::SeqCst) == 0
                && !self.finished(),
        );
        Ok(())
    }
    fn take_control_request(&self) -> Result<bool, ()> {
        let mut requests = self.control_requests.lock().map_err(|_| ())?;
        if !self.visible.load(Ordering::SeqCst)
            || !self.active.load(Ordering::SeqCst)
            || self.close.load(Ordering::SeqCst)
            || self.local_stop.load(Ordering::SeqCst) != 0
        {
            requests.retire();
            self.want_control.store(false, Ordering::SeqCst);
            return Ok(false);
        }
        let explicit = requests.take(Instant::now());
        let requested = self.want_control.swap(false, Ordering::SeqCst) || explicit;
        if requested {
            requests.retire();
            self.requesting_control.store(true, Ordering::SeqCst);
        }
        Ok(requested)
    }
    /// Ending control ends the session (frd's contract); this asks for the
    /// orderly close and fences input now.
    pub fn release_control(&self) {
        self.want_control.store(false, Ordering::SeqCst);
        self.close();
    }
    pub fn pin(&self) -> Option<String> {
        self.pin.lock().ok()?.clone()
    }
    pub fn detail(&self) -> Option<String> {
        self.detail.lock().ok()?.clone()
    }
    pub fn full_range(&self) -> bool {
        self.full_range.load(Ordering::Relaxed)
    }
    pub fn hardware(&self) -> i32 {
        self.hardware.load(Ordering::Relaxed)
    }
    pub fn first_view_micros(&self) -> u64 {
        self.first_view_micros.load(Ordering::Relaxed)
    }
    /// The `end::*` code once the session ended, else `u32::MAX`.
    pub fn end_code(&self) -> u32 {
        self.end.load(Ordering::SeqCst)
    }
    pub fn controlled(&self) -> bool {
        !self.close.load(Ordering::SeqCst)
            && self
                .granted
                .lock()
                .is_ok_and(|g| !self.close.load(Ordering::SeqCst) && g.is_some())
    }
    /// Original optional clipboard evidence. This contains no clipboard text,
    /// local revision, item identifier or input authority.
    pub fn clipboard_report(&self) -> ClipboardReport {
        self.clipboard.report()
    }

    /// Final collection is distinct from a terminal session or cleanup label:
    /// those can precede the original worker's last publication receipt.
    /// Acquire the witness BEFORE reading receipts; a later witness cannot
    /// make an earlier snapshot complete. False remains conservative.
    pub fn clipboard_completion(
        &self,
    ) -> (ClipboardReport, fr_client::clipboard::history::Collection) {
        use fr_client::clipboard::history::Collection;
        let collection = if self.clipboard_collected.load(Ordering::SeqCst) {
            Collection::Finished
        } else {
            Collection::Unconfirmed
        };
        (self.clipboard.report(), collection)
    }

    pub fn clipboard_enabled(&self) -> bool {
        self.clipboard.enabled()
    }

    pub fn stop_clipboard(&self) {
        self.clipboard.stop();
    }

    pub fn clipboard_presence(&self, visible: bool) {
        self.clipboard.presence(visible);
    }
    /// Original upload evidence, including its final host receipt after the
    /// view closes. Contains no file path, basename, or contents.
    pub fn upload_report(&self) -> Option<UploadReport> {
        self.upload.as_ref().map(|upload| upload.report())
    }
    /// Cancel only the selected upload; the original desktop remains alive.
    pub fn cancel_upload(&self) -> bool {
        self.upload.as_ref().is_some_and(|upload| upload.cancel())
    }
    /// Original download publication and cleanup evidence, containing no path
    /// or file contents. Closing the view cannot erase a committed result.
    pub fn download_report(&self) -> Option<DownloadReport> {
        self.download.as_ref().map(|download| download.report())
    }
    /// Stop only this original destination. No new destination or later session
    /// may inherit the local receive permission.
    pub fn cancel_download(&self) -> bool {
        self.download
            .as_ref()
            .is_some_and(|download| download.cancel())
    }
    fn files_cleaned(&self, result: Result<(), frd::session_startup::FileSendError>) {
        if let Some(upload) = &self.upload {
            upload.cleaned(result);
        }
        if let Some(download) = &self.download {
            download.cleaned(result);
        }
    }
    /// Bind native file selection before opening the OS chooser. A compositor
    /// gap is unavailable; it never authorizes carrying a choice into a later
    /// source, view generation or suspension/recovery cycle.
    pub fn begin_file_choice(&self) -> Result<FileChoiceContext, InputResult> {
        let mut captured = None;
        let result = self.with_granted(|granted| {
            let Ok(Some(context)) = granted.source.input_context() else {
                return InputResult::Busy;
            };
            if !granted
                .source
                .input_context_ready(&context)
                .unwrap_or(false)
            {
                return InputResult::Busy;
            }
            captured = Some(FileChoiceContext {
                input: context,
                stop: Arc::clone(&granted.stop),
            });
            InputResult::Sent
        });
        if result == InputResult::Sent {
            captured.ok_or(InputResult::Busy)
        } else {
            Err(result)
        }
    }
    /// Recheck the exact original choice. A temporary compositor candidate
    /// gap is `Ok(false)`; source/view discontinuity is an error. Neither a
    /// refusal nor a later ready check refreshes this original context.
    pub fn file_choice_ready(&self, context: &FileChoiceContext) -> Result<bool, InputResult> {
        let mut ready = None;
        let result = self.with_granted(|granted| {
            if !Arc::ptr_eq(&context.stop, &granted.stop) {
                return InputResult::Invalid;
            }
            match granted.source.input_context_ready(&context.input) {
                Ok(current) => {
                    ready = Some(current);
                    InputResult::Sent
                }
                Err(_) => InputResult::Invalid,
            }
        });
        if result == InputResult::Sent {
            ready.ok_or(InputResult::Invalid)
        } else {
            Err(result)
        }
    }
    /// A native chooser lost focus outside its original viewer. Stop only its
    /// captured grant, including while waiting for the source lock. A retired
    /// chooser cannot hide a later attempt, cancel its request, or drop a new
    /// grant on the same Shared. This never restores visibility or control.
    ///
    /// True means this call removed the matching original grant. False can
    /// also mean another callback already observed its stop and removed it.
    pub fn hide_file_choice(&self, context: &FileChoiceContext) -> bool {
        self.hide_file_source(&context.stop)
    }

    fn hide_file_source(&self, original: &Arc<AtomicBool>) -> bool {
        original.store(true, Ordering::SeqCst);
        let (was_visible, dropped) = {
            let mut slot = self
                .granted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(granted) = slot.as_ref() else {
                return false;
            };
            if !Arc::ptr_eq(original, &granted.stop) {
                return false;
            }
            let was_visible = self.visible.swap(false, Ordering::SeqCst);
            if was_visible {
                self.hides.fetch_add(1, Ordering::SeqCst);
            }
            // Publish the original reason before cancellation can wake its
            // serving/cleanup owner. Never borrow upload/clipboard while the
            // granted lock is held: final file admission takes them first.
            self.note_local_stop(LocalStop::Hidden);
            granted.source.stop();
            (was_visible, slot.take())
        };
        self.clipboard.hide(was_visible);
        self.clipboard.retire();
        if let Some(upload) = &self.upload {
            upload.retire();
        }
        if let Some(download) = &self.download {
            download.retire();
        }
        self.retire_control_request();
        self.events.state(state::CONTROL_ENDED, 0);
        drop(dropped);
        true
    }
    /// Fence the granted source now (focus loss, backgrounding, close).
    /// `reason`: this device stopped a live grant (not a close it asked
    /// for, and not the attempt's own cleanup).
    fn stop_control(&self, reason: Option<LocalStop>) {
        let dropped = {
            let mut granted = self
                .granted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Retire the published witness before cleanup can finish and a new
            // attempt can begin. Attach uses the same granted -> focus order;
            // focus callbacks never acquire the granted lock.
            self.focus_owner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            granted.take()
        };
        if dropped.is_some() {
            self.clipboard.retire();
            if let Some(upload) = &self.upload {
                upload.retire();
            }
            if let Some(download) = &self.download {
                download.retire();
            }
            if let Some(reason) = reason {
                self.note_local_stop(reason);
            }
            self.events.state(state::CONTROL_ENDED, 0);
        }
        drop(dropped);
    }
    fn note_local_stop(&self, reason: LocalStop) {
        let _ =
            self.local_stop
                .compare_exchange(0, reason as u32, Ordering::SeqCst, Ordering::SeqCst);
    }

    fn with_granted(&self, act: impl FnOnce(&mut Granted) -> InputResult) -> InputResult {
        if self.close.load(Ordering::SeqCst) {
            return InputResult::ControlLost;
        }
        let Ok(mut slot) = self.granted.lock() else {
            return InputResult::ControlLost;
        };
        // A callback may have waited behind the close fence. It must neither
        // submit input nor drop the retained source and cancel its close I/O.
        if self.close.load(Ordering::SeqCst) {
            return InputResult::ControlLost;
        }
        let Some(granted) = slot.as_mut() else {
            return InputResult::NotControlled;
        };
        if granted.stop.load(Ordering::SeqCst) {
            drop(slot.take());
            self.events.state(state::CONTROL_ENDED, 0);
            return InputResult::ControlLost;
        }
        // Read under the grant lock that `set_active` closes the gate under.
        if !self.active.load(Ordering::SeqCst) {
            return InputResult::Inactive;
        }
        let result = act(granted);
        if result == InputResult::ControlLost {
            drop(slot.take());
            self.note_local_stop(LocalStop::InputRefused);
            self.events.state(state::CONTROL_ENDED, 0);
        }
        result
    }

    /// Absolute pointer at encoded picture pixel `(x, y)`.
    pub fn pointer(&self, x: f64, y: f64) -> InputResult {
        self.pointer_inner(None, x, y)
    }
    /// One native motion under the source, mapping and deadline captured before
    /// its native queue/coordinate work. The token is consumed, never renewed.
    pub fn captured_pointer(&self, captured: CapturedInput, x: f64, y: f64) -> InputResult {
        self.pointer_inner(Some(captured), x, y)
    }
    fn pointer_inner(&self, captured: Option<CapturedInput>, x: f64, y: f64) -> InputResult {
        self.with_granted(move |g| {
            if captured.as_ref().is_some_and(|capture| !capture.current(g)) {
                return InputResult::ControlLost;
            }
            if !g.source.capabilities().contains(Capability::Absolute) {
                return InputResult::Unsupported;
            }
            let Some(location) = locate(g, captured.as_ref(), x, y) else {
                return InputResult::Outside;
            };
            g.scroll.reset();
            let result = push_captured(g, InputEvent::Pointer(location.clone()), captured.as_ref());
            if result == InputResult::Sent {
                g.last = Some(location);
            }
            result
        })
    }
    /// A button transition at encoded picture pixel `(x, y)`. A press of a
    /// held button or a release of an unheld one sends nothing.
    pub fn button(&self, index: u32, pressed: bool, x: f64, y: f64) -> InputResult {
        self.button_inner(None, index, pressed, x, y)
    }
    /// A button transition with its original native source and send bound.
    /// Expiry/replacement fences control so the original owner releases holds.
    pub fn captured_button(
        &self,
        captured: CapturedInput,
        index: u32,
        pressed: bool,
        x: f64,
        y: f64,
    ) -> InputResult {
        self.button_inner(Some(captured), index, pressed, x, y)
    }
    fn button_inner(
        &self,
        captured: Option<CapturedInput>,
        index: u32,
        pressed: bool,
        x: f64,
        y: f64,
    ) -> InputResult {
        let Some((slot, button)) = input::button(index) else {
            return InputResult::Invalid;
        };
        self.with_granted(move |g| {
            if captured.as_ref().is_some_and(|capture| !capture.current(g)) {
                return InputResult::ControlLost;
            }
            if !g.source.capabilities().contains(Capability::Buttons) {
                return InputResult::Unsupported;
            }
            let Some(location) = locate(g, captured.as_ref(), x, y) else {
                return InputResult::Outside;
            };
            g.scroll.reset();
            if g.buttons[slot] == pressed {
                return InputResult::Pending;
            }
            let event = InputEvent::Positioned {
                location: location.clone(),
                action: PositionedAction::Button { button, pressed },
            };
            let result = push_captured(g, event, captured.as_ref());
            if result == InputResult::Sent {
                g.buttons[slot] = pressed;
                g.last = Some(location);
            }
            result
        })
    }
    /// Scroll by `dx`, `dy` lines (fractional; positive y scrolls down) at
    /// encoded picture pixel `(x, y)`; whole lines are sent, the rest kept.
    pub fn scroll(&self, dx: f64, dy: f64, x: f64, y: f64) -> InputResult {
        self.scroll_inner(None, ScrollUnit::Lines, (dx, dy), (x, y))
    }
    /// Precise logical scroll distances. Picture size, display scale and
    /// local zoom affect only the target coordinate, never these distances.
    /// An unselected precise mode refuses without emulating line scrolling.
    pub fn scroll_pixels(&self, dx: f64, dy: f64, x: f64, y: f64) -> InputResult {
        self.scroll_inner(None, ScrollUnit::Pixels, (dx, dy), (x, y))
    }
    /// The current actual grant only; a later event still checks its source,
    /// view, deadline and selected capability when it enters the queue.
    pub fn supports_pixel_scroll(&self) -> bool {
        let mut supported = false;
        let _ = self.with_granted(|g| {
            supported = g.source.capabilities().contains(Capability::PixelScroll);
            InputResult::Pending
        });
        supported
    }
    /// Scroll under the original native capture, including its picture mapping.
    /// Stale input never contributes a fractional remainder to a later gesture.
    pub fn captured_scroll(
        &self,
        captured: CapturedInput,
        dx: f64,
        dy: f64,
        x: f64,
        y: f64,
    ) -> InputResult {
        self.scroll_inner(Some(captured), ScrollUnit::Lines, (dx, dy), (x, y))
    }
    fn scroll_inner(
        &self,
        captured: Option<CapturedInput>,
        unit: ScrollUnit,
        delta: (f64, f64),
        (x, y): (f64, f64),
    ) -> InputResult {
        // Capture the callback's time before the grant lock; a delayed native
        // callback cannot create a fresh lifetime after waiting for that lock.
        let started = Instant::now();
        self.with_granted(move |g| {
            // Immediate mobile input and native queued input both retain one
            // original source bound. A later fraction may only shorten it.
            let captured = if let Some(captured) = captured {
                captured
            } else {
                let Some(captured) = capture_input(g) else {
                    return InputResult::ControlLost;
                };
                let Some(captured) = captured.with_queue_age(started.elapsed()) else {
                    // A callback begun before this grant or delayed past its
                    // own bound admits nothing and cannot stop a successor.
                    g.scroll.reset();
                    return InputResult::Busy;
                };
                captured
            };
            if !captured.current(g) {
                return InputResult::ControlLost;
            }
            let required = match unit {
                ScrollUnit::Lines => Capability::LineScroll,
                ScrollUnit::Pixels => Capability::PixelScroll,
            };
            if !g.source.capabilities().contains(required) {
                g.scroll.reset();
                return InputResult::Unsupported;
            }
            let Some(context) = captured.context.as_ref() else {
                g.scroll.reset();
                g.scroll_context = None;
                return InputResult::Busy;
            };
            if g.scroll_context.as_ref() != Some(context) {
                g.scroll.reset();
                g.scroll_context = Some(context.clone());
            }
            let Some(location) = locate(g, Some(&captured), x, y) else {
                g.scroll.reset();
                return InputResult::Outside;
            };
            let Ok(now) = g.source.clock() else {
                return InputResult::ControlLost;
            };
            let delta = match g.scroll.add_captured(
                unit,
                delta,
                captured.capture.bounds(),
                now.0,
                g.source.capabilities(),
            ) {
                Ok(Some(delta)) => delta,
                Ok(None) => return InputResult::Pending,
                Err(_) => return InputResult::ControlLost,
            };
            let event = InputEvent::Positioned {
                location,
                action: PositionedAction::Scroll {
                    x: delta.x,
                    y: delta.y,
                    unit: delta.unit,
                },
            };
            match g.source.push_in_context_until(
                context,
                event,
                ClientInstant(delta.sampled),
                ClientInstant(delta.until),
            ) {
                Ok(()) => InputResult::Sent,
                Err(_) => InputResult::ControlLost,
            }
        })
    }
    /// Forget a scroll gesture's fractional remainder.
    pub fn scroll_end(&self) {
        let _ = self.with_granted(|g| {
            g.scroll.reset();
            InputResult::Pending
        });
    }
    /// A HID keyboard usage press or release. No repeat is ever sent: a
    /// press of a held key and a release of an unheld key send nothing.
    pub fn key(&self, usage: u16, pressed: bool) -> InputResult {
        let Some((slot, key)) = input::key(usage) else {
            return InputResult::Invalid;
        };
        self.with_granted(|g| {
            if !g.source.capabilities().contains(Capability::Keys) {
                return InputResult::Unsupported;
            }
            g.scroll.reset();
            if g.keys[slot] == pressed {
                return InputResult::Pending;
            }
            if pressed && paced(g) {
                return InputResult::Busy;
            }
            let transition = if pressed {
                KeyTransition::Press
            } else {
                KeyTransition::Release
            };
            let result = push(g, InputEvent::Key { key, transition });
            if result == InputResult::Sent {
                g.keys[slot] = pressed;
            }
            result
        })
    }
    /// Stamp a native key once, before any busy retry, against this exact input
    /// source. The native shell then charges its original message-queue age.
    pub fn capture_key(&self, usage: u16, pressed: bool) -> Result<CapturedKey, InputResult> {
        let Some((slot, key)) = input::key(usage) else {
            return Err(InputResult::Invalid);
        };
        let mut captured = None;
        let result = self.with_granted(|g| {
            if !g.source.capabilities().contains(Capability::Keys) {
                return InputResult::Unsupported;
            }
            g.scroll.reset();
            let Some(capture) = capture_input(g) else {
                return InputResult::ControlLost;
            };
            captured = Some(CapturedKey {
                slot,
                key,
                pressed,
                capture,
            });
            InputResult::Pending
        });
        captured.ok_or(result)
    }

    /// Retain this exact source and mapping before entering native coordinate
    /// conversion or other potentially delayed work. The shell must account for
    /// native queue age before submitting with a `captured_*` method.
    pub fn capture_input(&self) -> Result<CapturedInput, InputResult> {
        let mut captured = None;
        let result = self.with_granted(|g| {
            captured = capture_input(g);
            if captured.is_some() {
                InputResult::Pending
            } else {
                InputResult::ControlLost
            }
        });
        captured.ok_or(result)
    }

    /// Retry one captured key without a new timestamp, deadline or source.
    /// Expiry and source replacement fence control, allowing its original
    /// owner to release held input instead of sending dependent keys late.
    pub fn captured_key(&self, captured: &CapturedKey) -> InputResult {
        self.with_granted(|g| {
            if !captured.capture.current(g) {
                return InputResult::ControlLost;
            }
            g.scroll.reset();
            if g.keys[captured.slot] == captured.pressed {
                return InputResult::Pending;
            }
            if captured.pressed && paced(g) {
                return InputResult::Busy;
            }
            let transition = if captured.pressed {
                KeyTransition::Press
            } else {
                KeyTransition::Release
            };
            let result = push_captured(
                g,
                InputEvent::Key {
                    key: captured.key,
                    transition,
                },
                Some(&captured.capture),
            );
            if result == InputResult::Sent {
                g.keys[captured.slot] = captured.pressed;
            }
            result
        })
    }

    /// The native producer lost an ordered event or its original freshness
    /// bound. Fence first; frd's existing owner performs release-only cleanup.
    pub fn input_failed(&self) {
        self.want_control.store(false, Ordering::SeqCst);
        self.note_local_stop(LocalStop::InputRefused);
        self.stop_control(Some(LocalStop::InputRefused));
    }

    /// The native presentation surface failed. Fence before closing even for a
    /// view-only session, and retain the failure instead of claiming user close.
    /// Authenticated host reports and cleanup failures keep their precedence.
    pub fn presentation_failed(&self) {
        self.want_control.store(false, Ordering::SeqCst);
        self.note_local_stop(LocalStop::PresentationFailed);
        self.close();
    }

    /// One complete Unicode value captured synchronously by the caller. A
    /// refused value must be discarded, never queued or captured again later.
    pub fn text(&self, text: &str) -> InputResult {
        if !control_policy::valid_text(text) {
            return InputResult::Invalid;
        }
        self.with_granted(|g| {
            if !g.source.supports_text() {
                return InputResult::Unsupported;
            }
            g.scroll.reset();
            if paced(g) || g.keys.iter().any(|held| *held) || g.buttons.iter().any(|held| *held) {
                return InputResult::Busy;
            }
            let Ok(sampled) = g.source.clock() else {
                return InputResult::ControlLost;
            };
            let context = match g.source.text_context() {
                Ok(Some(context)) => context,
                Ok(None) => return InputResult::Busy,
                Err(error) => return control_policy::text_result(Err(error)),
            };
            // Both the original timestamp and the exact source/view context
            // survive the canonical queue. Renewal cannot restamp this commit.
            control_policy::text_result(g.source.commit_text_in_context(&context, text, sampled))
        })
    }
    /// Release every key this session pressed (keyboard hidden, focus
    /// lost). Buttons are the gesture code's to release; frd's held-state
    /// cleanup also releases anything held when control ends. Returns the
    /// first failure, if any.
    pub fn release_all(&self) -> InputResult {
        self.with_granted(|g| {
            g.scroll.reset();
            release_keys(g)
        })
    }
}

fn release_keys(g: &mut Granted) -> InputResult {
    for slot in 0..256_usize {
        if g.keys[slot] {
            let Ok(usage) = u16::try_from(slot) else {
                continue;
            };
            let Some((_, key)) = input::key(usage) else {
                continue;
            };
            let result = push(
                g,
                InputEvent::Key {
                    key,
                    transition: KeyTransition::Release,
                },
            );
            if result != InputResult::Sent {
                return result;
            }
            g.keys[slot] = false;
        }
    }
    InputResult::Sent
}

/// Every key, then every button (at the host's last pointer point) this
/// grant sent a press for. Returns the first refusal; a held button without
/// a known point cannot be released here, so it refuses too.
fn release_held(g: &mut Granted) -> InputResult {
    g.scroll.reset();
    let keys = release_keys(g);
    if keys != InputResult::Sent {
        return keys;
    }
    for index in 0..5_u32 {
        let Some((slot, button)) = input::button(index) else {
            continue;
        };
        if !g.buttons[slot] {
            continue;
        }
        let Some(location) = g.last.clone() else {
            return InputResult::ControlLost;
        };
        let result = push(
            g,
            InputEvent::Positioned {
                location,
                action: PositionedAction::Button {
                    button,
                    pressed: false,
                },
            },
        );
        if result != InputResult::Sent {
            return result;
        }
        g.buttons[slot] = false;
    }
    InputResult::Sent
}

fn capture_input(g: &Granted) -> Option<CapturedInput> {
    let context = g.source.input_context().ok().flatten();
    let sampled = g.source.clock().ok()?;
    let capture = key_capture::Capture::new(
        &g.stop,
        g.opened.0,
        sampled.0,
        frd::session_startup::viewer_events::MAX_EVENT_AGE_US,
    )?;
    Some(CapturedInput {
        capture,
        layout: g.layout.clone(),
        picture: g.picture,
        context,
    })
}

fn locate(g: &Granted, captured: Option<&CapturedInput>, x: f64, y: f64) -> Option<Located> {
    let (layout, picture) = captured.map_or((&g.layout, g.picture), |c| (&c.layout, c.picture));
    let (sx, sy) = input::subpixel_point(picture, x, y)?;
    Some(layout.at(LocalPoint::subpixels(sx, sy)))
}

fn push_captured(
    g: &mut Granted,
    event: InputEvent,
    captured: Option<&CapturedInput>,
) -> InputResult {
    let Some(captured) = captured else {
        return push(g, event);
    };
    let (sampled, until) = captured.capture.bounds();
    match g
        .source
        .push_until(event, ClientInstant(sampled), ClientInstant(until))
    {
        Ok(()) => InputResult::Sent,
        Err(_) => InputResult::ControlLost,
    }
}

/// New key presses and text wait (`Busy`) while frd's captured-event queue
/// holds this many events. A pasted string typed as keys arrives faster than
/// one dispatch per event drains it; the queue's bound (`MAX_EVENTS`) is
/// terminal, and a press older than `MAX_EVENT_AGE_US` is dropped, so a
/// short queue keeps every press young. The app retries every frame, which
/// still types hundreds of characters a second. Releases always go: they
/// only follow presses that went.
const PACED_EVENTS: usize = frd::session_startup::viewer_events::MAX_EVENTS / 8;
fn paced(g: &Granted) -> bool {
    g.source
        .queued()
        .is_some_and(|queued| queued >= PACED_EVENTS)
}

fn push(g: &mut Granted, event: InputEvent) -> InputResult {
    let Ok(sampled) = g.source.clock() else {
        return InputResult::ControlLost;
    };
    match g.source.push(event, sampled) {
        Ok(()) => InputResult::Sent,
        Err(_) => InputResult::ControlLost,
    }
}

/// The session handle the C ABI owns.
pub struct Session {
    shared: Arc<Shared>,
    control: bool,
}
impl Session {
    pub fn start(config: Config) -> std::io::Result<Self> {
        Self::start_inner(config, false, None, None)
    }
    /// Start with a native UI owner for frd's admitted local cursor requests.
    /// The caller must service this session's exchange and complete its native
    /// cleanup before destroying the UI. The C ABI keeps its existing path.
    pub fn start_with_local_cursor(config: Config) -> std::io::Result<Self> {
        Self::start_inner(config, true, None, None)
    }
    /// Explicit playback on the original observing or controlling connection.
    /// The factory runs on the session thread after host admission, and every
    /// attempt must finish its original playback cleanup before replacement.
    pub fn start_with_local_cursor_and_playback(
        config: Config,
        playback: PlaybackFactory,
    ) -> std::io::Result<Self> {
        Self::start_inner(config, true, Some(playback), None)
    }
    /// The C app keeps its existing native cursor path. Playback uses the same
    /// admitted observer and retained cleanup as desktop shell factories.
    #[cfg(target_os = "ios")]
    pub(crate) fn start_with_playback(config: Config) -> std::io::Result<Self> {
        let control = Arc::new(crate::playback_state::Control::default());
        let factory = crate::ios_playback::factory(Arc::clone(&control));
        Self::start_inner(config, false, Some(factory), Some(control))
    }
    fn start_inner(
        config: Config,
        native_cursor: bool,
        playback: Option<PlaybackFactory>,
        playback_control: Option<Arc<crate::playback_state::Control>>,
    ) -> std::io::Result<Self> {
        if !config.control && (config.upload.is_some() || config.download.is_some()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "file transfer requires control",
            ));
        }
        if let Some(upload) = &config.upload
            && !upload.bind()
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "file selection already belongs to its original session",
            ));
        }
        if let Some(download) = &config.download
            && !download.bind()
        {
            // Only this newly bound upload belongs to the failed start. The
            // already-bound download may serve another original session and
            // must never be cancelled by a rejected clone of its configuration.
            if let Some(upload) = &config.upload {
                upload.finish();
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "receive destination already belongs to its original session",
            ));
        }
        let mut shared = Shared::with_auxiliary(
            config.control,
            config.clipboard,
            config.upload.clone(),
            config.download.clone(),
        );
        shared.playback_control = playback_control;
        if native_cursor && config.control {
            shared.local_cursor = Some(local_cursor::Hub::default());
        }
        let shared = Arc::new(shared);
        let worker = shared.clone();
        let control = config.control;
        // Detached: the thread owns its share of the state and ends on its
        // own (closing in order when asked); nothing ever joins it from the
        // app's thread.
        std::thread::Builder::new()
            .name("fr-session".into())
            .stack_size(4 * 1024 * 1024)
            .spawn(move || {
                // A debug build unwinds: still end exactly once, ENDED last.
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(&worker, config, playback);
                }));
                if ran.is_ok() {
                    // Normal early refusal never created a source; a serving
                    // run returns only after retaining all auxiliary cleanup.
                    worker.upload_sources_released.store(true, Ordering::SeqCst);
                    worker.clipboard_collected.store(true, Ordering::SeqCst);
                } else {
                    worker.reconnect_ready.store(false, Ordering::SeqCst);
                    if !worker.finished() {
                        worker.clear_presentation();
                        finish(&worker, end::INTERNAL, Some("Panic".into()));
                    }
                    // A panic is not proof that a native source was collected.
                }
            })
            .inspect_err(|_| {
                // No native session thread or disk owner exists. Spend and
                // release only the selections just bound by this failed start;
                // retained UI handles observe a terminal original outcome.
                finish(
                    &shared,
                    end::INTERNAL,
                    Some("SessionThreadUnavailable".into()),
                );
                shared.upload_sources_released.store(true, Ordering::SeqCst);
                shared.clipboard_collected.store(true, Ordering::SeqCst);
            })?;
        Ok(Self { shared, control })
    }
    pub fn shared(&self) -> &Shared {
        &self.shared
    }
    /// The exact original session for a native lifecycle fence. A nested OS
    /// callback can fence it without borrowing the window's mutable renderer.
    /// Holding this handle cannot renew authority or survive the source's stop.
    pub fn shared_handle(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }
    /// Whether this session was started control-capable.
    pub const fn control(&self) -> bool {
        self.control
    }
}
impl Drop for Session {
    /// Close: the detached thread finishes its orderly close (bounded by
    /// frd's cleanup deadlines). The app's thread never blocks here.
    fn drop(&mut self) {
        self.shared.close();
    }
}

fn finish(shared: &Shared, code: u32, detail: Option<String>) {
    finish_with_reconnect(shared, code, detail, false);
}

fn finish_with_reconnect(
    shared: &Shared,
    code: u32,
    detail: Option<String>,
    reconnect_ready: bool,
) {
    shared.stop_playback();
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    shared.clear_upload_selection();
    shared.clipboard.stop();
    if let Some(upload) = &shared.upload {
        upload.finish();
    }
    if let Some(download) = &shared.download {
        download.finish();
    }
    shared.retire_control_request();
    shared.retire_display();
    shared.stop_control(None);
    let display_failure = shared
        .display_selection
        .lock()
        .ok()
        .and_then(|selection| selection.failure());
    let detail = match display_failure {
        Some(failure) => Some(format!(
            "DisplaySelection({failure:?}); {}",
            detail.as_deref().unwrap_or("SessionEnded")
        )),
        None => detail,
    };
    if let Ok(mut slot) = shared.detail.lock() {
        *slot = detail;
    }
    shared.end.store(code, Ordering::SeqCst);
    shared.events.push(Event {
        kind: kind::ENDED,
        value: code,
        ..Event::default()
    });
    shared
        .reconnect_ready
        .store(reconnect_ready, Ordering::SeqCst);
    shared.finished.store(true, Ordering::SeqCst);
}

#[allow(clippy::too_many_lines)] // one runtime, destination dispatch and terminal cleanup
fn run(shared: &Arc<Shared>, config: Config, playback: Option<PlaybackFactory>) {
    let Ok(runtime) = RuntimeBuilder::current_thread()
        .enable_platform_reactor(true)
        .build()
    else {
        return finish(shared, end::INTERNAL, Some("MissingRuntime".into()));
    };
    let cx = runtime.request_cx_with_budget(Budget::INFINITE);
    // Independently live while cancellation drains the original connection:
    // the granted controller's closing exchange runs on it.
    let Ok(local) = runtime
        .handle()
        .try_request_cx_with_budget(Budget::INFINITE)
    else {
        return finish(shared, end::INTERNAL, Some("MissingRuntime".into()));
    };
    let control = config.control;
    let target = config.target;
    let mut client = match target.client() {
        Ok(client) => client,
        Err(error) => return finish(shared, end::INTERNAL, Some(format!("{error:?}"))),
    };
    let watch = client.pin_watch();
    let mut epoch = [0_u8; 16];
    cx.random_bytes(&mut epoch);
    let epoch = u128::from_be_bytes(epoch).max(1);
    let audio_requested = playback.is_some();
    let mut app = Mobile::new(shared.clone(), control, config.display, local, epoch, watch);
    app.playback_factory = playback;
    let cfg = Configuration {
        port: config.port,
        family: target.family(),
        picture: config.picture,
        ..Configuration::default()
    };
    let policy = reconnect::Policy {
        max_attempts: 3,
        ..reconnect::Policy::default()
    };
    let Ok(offer) = control_policy::offer_with_playback(
        control,
        shared.clipboard.report().requested,
        shared.upload.is_some(),
        shared.download.is_some(),
        audio_requested,
    ) else {
        return finish(shared, end::INTERNAL, Some("InvalidConfiguration".into()));
    };
    let operation = async {
        match (control, target.selector()) {
            (true, Some(selector)) => {
                client
                    .run_control_capable(
                        cx.clone(),
                        runtime.handle(),
                        selector,
                        cfg,
                        offer,
                        policy,
                        &mut app,
                    )
                    .await
            }
            (false, Some(selector)) => {
                client
                    .run_observing(
                        cx.clone(),
                        runtime.handle(),
                        selector,
                        cfg,
                        offer,
                        policy,
                        &mut app,
                    )
                    .await
            }
            (true, None) => {
                client
                    .run_named_control_capable(
                        cx.clone(),
                        runtime.handle(),
                        cfg,
                        offer,
                        policy,
                        &mut app,
                    )
                    .await
            }
            (false, None) => {
                client
                    .run_named_observing(cx.clone(), runtime.handle(), cfg, offer, policy, &mut app)
                    .await
            }
        }
    };
    let result = runtime.block_on(supervise(&cx, shared, operation));
    publish_pin(shared, client.pin_watch().as_ref());
    let closed = shared.close.load(Ordering::SeqCst);
    let stopped = LocalStop::from_code(shared.local_stop.load(Ordering::SeqCst));
    let terminal = app.terminal_failure();
    let orderly =
        completion::orderly_closed(result, app.service_succeeded, closed, stopped, terminal);
    let focus_closed = shared.focus_close_requested.load(Ordering::SeqCst)
        && completion::focus_closed(result, app.service_succeeded, closed, stopped, terminal);
    let reconnect_ready = completion::reconnect_ready(result, app.cleanup_succeeded, terminal);
    let (code, mut detail) = ending(result, closed, stopped, terminal);
    if terminal.is_none()
        && matches!(result, Err(Failure::Cleanup | Failure::CleanupExpired))
        && let Some(cause) = app.preceding_failure
        && let Some(detail) = &mut detail
    {
        use std::fmt::Write as _;
        let _ = write!(detail, "; preceding: {cause:?}");
    }
    shared.clear_presentation();
    shared.orderly_closed.store(orderly, Ordering::SeqCst);
    shared.focus_closed.store(focus_closed, Ordering::SeqCst);
    let deferred_completion = if reconnect_ready {
        Some((code, detail))
    } else {
        finish(shared, code, detail);
        None
    };
    // A failed bounded cleanup has already ended this command unsuccessfully.
    // Keep the original observer on its original session thread until its
    // clipboard/file workers actually return; dropping pending handles would
    // detach native teardown. This never restores success or permits another attempt.
    runtime.block_on(app.retain_auxiliary());
    // A security-scoped permission must outlive a timed-out source worker too.
    // Publish collection only after its retained owner returns and all original
    // observer descriptors have been dropped. This never repairs the outcome.
    drop(app);
    shared.upload_sources_released.store(true, Ordering::SeqCst);
    shared.clipboard_collected.store(true, Ordering::SeqCst);
    if let Some((code, detail)) = deferred_completion {
        // A replacement that observes finished must also observe collection of
        // every original auxiliary owner; its retained stats cannot freeze a
        // transient uncollected clipboard/source result.
        finish_with_reconnect(shared, code, detail, true);
    }
}

fn publish_pin(shared: &Shared, watch: Option<&PinWatch>) {
    let Some(pin) = watch.and_then(PinWatch::observed) else {
        return;
    };
    let text = pin.to_string();
    let changed = match shared.pin.lock() {
        Ok(mut slot) if slot.as_deref() != Some(text.as_str()) => {
            *slot = Some(text);
            true
        }
        _ => false,
    };
    if changed {
        shared.events.push(Event {
            kind: kind::PIN,
            ..Event::default()
        });
    }
}

/// Drive the supervisor. A close request before the session serves cancels
/// it outright (nothing remote to close yet); a serving session closes in
/// order from its UI callback, and is cancelled if that takes too long.
async fn supervise<T>(
    cx: &Cx,
    shared: &Shared,
    operation: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    const TURN: Duration = Duration::from_millis(10);
    const ORDERLY: Duration = Duration::from_secs(3);
    let mut operation = pin!(operation);
    let timer = cx.timer_driver();
    let mut tick = None;
    let mut closing_since: Option<Instant> = None;
    poll_fn(move |task| {
        loop {
            if let Poll::Ready(result) = operation.as_mut().poll(task) {
                return Poll::Ready(result);
            }
            if shared.close.load(Ordering::SeqCst) {
                let since = *closing_since.get_or_insert_with(Instant::now);
                if !shared.serving.load(Ordering::SeqCst) || since.elapsed() > ORDERLY {
                    cx.cancel_fast(CancelKind::User);
                }
            }
            let Some(timer) = &timer else {
                return Poll::Pending;
            };
            let next = tick.get_or_insert_with(|| Box::pin(sleep(timer.now(), TURN)));
            if next.as_mut().poll(task).is_pending() {
                return Poll::Pending;
            }
            tick = None;
        }
    })
    .await
}

/// The in-process presenter frd's worker drives on its blocking pool.
struct Presenter {
    shared: Arc<Shared>,
    /// Immutable connection generation; a delayed callback cannot target a
    /// newer attempt that happens to reuse this Shared object.
    attempt: u64,
    /// Original selected display pixels, before any host encoding resize.
    display: (u32, u32),
    decoder: Option<Decoder>,
}
fn worker_error(error: crate::video::Error) -> WorkerError {
    use crate::video::Error as E;
    match error {
        E::InvalidConfiguration | E::UnsupportedBitstream => WorkerError::Unsupported,
        E::StaleGeneration => WorkerError::WrongEpoch,
        E::Allocation => WorkerError::Allocation,
        E::Geometry => WorkerError::GeometryChanged,
        _ => WorkerError::NativeFailure,
    }
}
impl LocalPresenter for Presenter {
    fn configure(
        &mut self,
        configuration: &WorkerConfiguration,
        record: &DecoderRecord,
    ) -> Result<(), WorkerError> {
        if record.generation() != configuration.generation
            || self.attempt != self.shared.frames.app_id(0)
        {
            return Err(WorkerError::WrongEpoch);
        }
        {
            let mut cursor = self
                .shared
                .cursor
                .lock()
                .map_err(|_| WorkerError::NativeFailure)?;
            if cursor.attempt != self.attempt || self.attempt != self.shared.frames.app_id(0) {
                return Err(WorkerError::WrongEpoch);
            }
            // Configure and overlay run serially on the same local worker.
            // A fresh binding makes the core re-send its shape; the new
            // cursor can appear only on a later picture of this decoder.
            let frame_after = self.shared.frames.sequence();
            cursor
                .reset(self.attempt, frame_after)
                .map_err(worker_error)?;
            cursor.source_width = self.display.0;
            cursor.source_height = self.display.1;
            if let Some(local) = &self.shared.local_cursor {
                local
                    .configure(self.attempt, frame_after)
                    .map_err(|_| WorkerError::NativeFailure)?;
            }
        }
        let decoder = Decoder::new(
            configuration.codec()?,
            configuration.limits()?,
            record.bytes(),
        )
        .map_err(worker_error)?;
        // The native constructor and hardware query may return after the
        // asynchronous owner has timed out. Recheck under the publication
        // gate only AFTER both foreign calls, before exposing their result.
        let hardware = decoder.hardware();
        self.shared.publish_configuration(
            self.attempt,
            self.display,
            decoder.picture(),
            decoder.full_range(),
            hardware,
        )?;
        // Replacing the decoder may enter native destruction. Its publication
        // guard has already ended, including on the error path above.
        self.decoder = Some(decoder);
        Ok(())
    }
    fn submit(&mut self, unit: &EncodedAccessUnit, present: bool) -> Result<(), WorkerError> {
        let decoder = self.decoder.as_mut().ok_or(WorkerError::WrongState)?;
        let started = Instant::now();
        let image = decoder.submit(unit, present).map_err(worker_error)?;
        let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.shared.frames.record_decode(micros);
        if let Some(image) = image {
            self.shared
                .frames
                .publish_for(self.attempt, image, unit.frame().as_raw())
                .map_err(worker_error)?;
        }
        Ok(())
    }
    fn overlay(&mut self, update: &CursorUpdate<'_>) -> Result<(), WorkerError> {
        if self.attempt != self.shared.frames.app_id(0) {
            return Err(WorkerError::WrongEpoch);
        }
        let mut cursor = self
            .shared
            .cursor
            .lock()
            .map_err(|_| WorkerError::NativeFailure)?;
        if self.attempt != self.shared.frames.app_id(0) {
            return Err(WorkerError::WrongEpoch);
        }
        cursor.apply_for(self.attempt, update).map_err(worker_error)
    }
}

/// A presented frame counts as seen once the app has drawn it (or a later
/// one) into a presented drawable and the view is visible.
/// frd hands a submitted picture to the session callback before the app's
/// Metal pass has drawn it, then calls again with `None` after every network
/// turn. Keep the newest submitted picture pending, even while the view is
/// hidden (an idle host may send nothing newer once it is back), until the
/// app reports it (or a later one) drawn while visible, and report it once.
/// A newer submission replaces it: frd's view tracker accepts visibility of
/// its newest picture only. Drawn ids carry the attempt's generation
/// ([`FrameSlot::app_id`]), so an earlier attempt's drawing never counts.
fn shown(shared: &Shared, pending: &mut Option<u64>, frame: Option<Presentation>) -> Option<u64> {
    if let Some(frame) = frame {
        *pending = submitted(frame);
    }
    let id = (*pending)?;
    if !shared.visible.load(Ordering::SeqCst) || shared.frames.drawn() < shared.frames.app_id(id) {
        return None;
    }
    *pending = None;
    Some(id)
}

/// frd's id for a picture it submitted for display. A decode-only picture is
/// never shown.
fn submitted(frame: Presentation) -> Option<u64> {
    (frame.stage == PresentationStage::SubmittedToCompositor).then(|| frame.frame.as_raw())
}

/// Record the answer to a visibility report for `frame`, which [`shown`] has
/// just taken out of `pending`.
///
/// - The view exists only once the session clock is correlated. A picture
///   drawn while the session opened therefore meets `ClockNotReady` on the
///   first turns, so that refusal puts it back to report on a later turn.
/// - `QueueExpired` means the picture arrived on screen after its display
///   budget. frd still holds it as the visible picture, unqualified, until the
///   host verifies the source again, and its evidence gates input until then.
///   It counts as shown, so the view keeps checking that evidence; otherwise
///   a late opening picture on a static host would never offer control.
/// - Any other refusal waits for a newer picture, as in the Linux viewer.
fn witness<T>(
    result: &Result<T, StreamingViewerError>,
    frame: u64,
    pending: &mut Option<u64>,
    last_shown: &mut Option<u64>,
) {
    match result {
        Ok(_) | Err(StreamingViewerError::Freshness(FreshnessError::QueueExpired)) => {
            *last_shown = Some(frame);
        }
        Err(StreamingViewerError::Control(ControlledViewerError::ClockNotReady)) => {
            *pending = Some(frame);
        }
        Err(_) => {}
    }
}

/// What attaching the granted source did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attach {
    /// No picture yet, or the view is not visible: try again next turn.
    NotYet,
    Installed,
    /// The view hid or the app closed while attaching: the grant was fenced
    /// before any input could use it.
    Fenced,
}

/// Attach the granted source with a layout that maps the whole encoded
/// picture onto the selected display. `hides` is the hide count when control
/// was requested: a hide since then (even one racing this attach) fences.
fn attach(
    viewer: &mut ControlledViewer,
    display: Display,
    shared: &Shared,
    hides: u64,
) -> Result<Attach, ()> {
    let picture = shared.picture.lock().map(|p| *p).map_err(|_| ())?;
    if picture.0 == 0 || picture.1 == 0 || !shared.visible.load(Ordering::SeqCst) {
        return Ok(Attach::NotYet);
    }
    let source = InputBounds::new(
        DesktopPoint {
            x: display.x,
            y: display.y,
        },
        display.pixel_width,
        display.pixel_height,
    )
    .ok_or(())?;
    let area = SurfaceRect::new(0, 0, picture.0, picture.1).map_err(|_| ())?;
    let layout = viewer.configure_viewport(source, area).map_err(|_| ())?;
    viewer.confirm_viewport(&layout).map_err(|_| ())?;
    let stop = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    let mut capture = Capture {
        stop: stop.clone(),
        released: released.clone(),
        cursor: None,
    };
    let mut local_cursor = None;
    let mut outcome = Attach::Fenced;
    viewer
        .capture_input_owned(&layout.clone(), |source| {
            let Ok(mut slot) = shared.granted.lock() else {
                return Err(());
            };
            let opened = source.clock().map_err(|_| ())?;
            if let Some(hub) = &shared.local_cursor {
                match hub.bind(
                    shared.frames.app_id(0),
                    (display.pixel_width, display.pixel_height),
                    Arc::clone(&stop),
                ) {
                    Ok(owner) => {
                        capture.cursor = Some(Arc::clone(&owner));
                        local_cursor = Some(local_cursor_adapter::Handle {
                            owner,
                            control: source.control(),
                        });
                    }
                    // No owner was published. A contended optional cursor
                    // exchange keeps the existing native-default path; it
                    // cannot abort the original input capture or grant.
                    Err(local_cursor::Error::Busy) => {}
                    Err(_) => return Err(()),
                }
            }
            let focus_owner = FocusOwner {
                original: focus_close::Original {
                    attempt: shared.frames.app_id(0),
                    stop: Arc::clone(&stop),
                },
                control: source.control(),
            };
            let granted = Granted {
                source,
                opened,
                layout,
                picture,
                stop,
                released,
                keys: [false; 256],
                buttons: [false; 5],
                last: None,
                scroll: ScrollAccumulator::default(),
                scroll_context: None,
                text_window: None,
                key_window: None,
                typing: input::typing::Batches::default(),
            };
            let Ok(mut focus) = shared.focus_owner.lock() else {
                return Err(());
            };
            // Re-checked under the lock `set_visible` and `close` fence
            // through: one that ran after the check above found nothing to
            // fence, so this grant must not outlive it. Dropping it stops
            // the source and reports it released.
            if shared.visible.load(Ordering::SeqCst)
                && !shared.close.load(Ordering::SeqCst)
                && shared.hides.load(Ordering::SeqCst) == hides
            {
                *slot = Some(granted);
                *focus = Some(focus_owner);
                outcome = Attach::Installed;
            } else {
                drop(granted);
            }
            Ok(capture)
        })
        .map_err(|_| ())?;
    if let Some(cursor) = local_cursor {
        // An attachment refusal stops this original optional owner; input
        // still follows the one capture attachment and its cleanup deadline.
        let _ = viewer.attach_local_cursor(Box::new(cursor));
    }
    Ok(outcome)
}

/// frd's per-attempt application: open the presenter after approval and
/// display selection, serve until closed, and clean up every native owner.
// Independent per-attempt facts (role, start, service result, pending files),
// not one state machine.
#[allow(clippy::struct_excessive_bools)]
struct Mobile {
    shared: Arc<Shared>,
    control: bool,
    display: DisplayChoice,
    close_cx: Cx,
    epoch: u128,
    watch: Option<PinWatch>,
    observer: Option<NativeObserver>,
    started: bool,
    native_retirement: Rc<RefCell<Option<LocalRetirement>>>,
    preceding_failure: Option<Failure>,
    service_succeeded: bool,
    cleanup_succeeded: bool,
    terminal: Option<ObserverError>,
    clipboard_cleanup: Option<Deadline>,
    files_pending: bool,
    playback_factory: Option<PlaybackFactory>,
    playback: Option<Rc<dyn Playback>>,
}
impl Mobile {
    fn new(
        shared: Arc<Shared>,
        control: bool,
        display: DisplayChoice,
        close_cx: Cx,
        epoch: u128,
        watch: Option<PinWatch>,
    ) -> Self {
        Self {
            shared,
            control,
            display,
            close_cx,
            epoch,
            watch,
            observer: None,
            started: false,
            native_retirement: Rc::default(),
            preceding_failure: None,
            service_succeeded: false,
            cleanup_succeeded: false,
            terminal: None,
            clipboard_cleanup: None,
            files_pending: false,
            playback_factory: None,
            playback: None,
        }
    }

    async fn retain_auxiliary(&mut self) {
        let Some(deadline) = self.clipboard_cleanup else {
            return;
        };
        let Some(observer) = self.observer.as_mut() else {
            return;
        };
        while self.shared.clipboard.pending()
            || self.files_pending
            || playback::pending(self.playback.as_deref())
        {
            // Reaping first observes completion, even after this exact original
            // deadline expired. We never renew the clipboard's cleanup budget.
            let _ = observer.reap_clipboard(&self.close_cx, deadline).await;
            if self.files_pending
                && let Some(result) = observer.collect_files()
            {
                self.files_pending = false;
                self.shared.files_cleaned(result);
            }
            for _ in 0..2 {
                let _ = observer.collect_clipboard();
                self.shared.clipboard.collect();
            }
            if self.shared.clipboard.pending()
                || self.files_pending
                || playback::pending(self.playback.as_deref())
            {
                if let Some(timer) = self.close_cx.timer_driver() {
                    sleep(timer.now(), Duration::from_millis(25)).await;
                } else {
                    // Even a failed runtime clock cannot justify detaching
                    // pending native teardown. Only this retired owner waits.
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
}

impl Application for Mobile {
    type Output = ();
    fn offer(
        &mut self,
        _attempt: u8,
        original: &fr_wire::negotiation::Offer,
    ) -> Result<fr_wire::negotiation::Offer, CallbackError> {
        let offered = self
            .shared
            .clipboard
            .offer(original)
            .map_err(|()| CallbackError)?;
        files::offer(
            &offered,
            self.shared
                .upload
                .as_ref()
                .is_some_and(|upload| upload.available()),
            self.shared
                .download
                .as_ref()
                .is_some_and(|download| download.available()),
        )
        .map_err(|()| CallbackError)
    }
    #[allow(clippy::too_many_lines)] // one attempt: open, serve, control
    async fn run(&mut self, attempt: u8, viewer: Viewer) -> Result<(), ObserverError> {
        self.cleanup_succeeded = false;
        if self.started
            || self.native_retirement.borrow().is_some()
            || self.observer.is_some()
            || self.playback.is_some()
        {
            return Err(ObserverError::Order);
        }
        self.started = true;
        self.service_succeeded = false;
        self.shared.begin_display()?;
        self.shared
            .frames
            .begin_attempt()
            .map_err(|_| ObserverError::InvalidConfiguration)?;
        let presentation_attempt = self.shared.frames.app_id(0);
        self.shared
            .cursor
            .lock()
            .map_err(|_| ObserverError::InvalidConfiguration)?
            .reset(presentation_attempt, self.shared.frames.sequence())
            .map_err(|_| ObserverError::InvalidConfiguration)?;
        if let Some(local) = &self.shared.local_cursor {
            local
                .begin_attempt(presentation_attempt)
                .map_err(|_| ObserverError::InvalidConfiguration)?;
        }
        publish_pin(&self.shared, self.watch.as_ref());
        let attempt_number = u32::from(attempt);
        let epoch = self
            .epoch
            .checked_add(u128::from(attempt))
            .filter(|epoch| *epoch != 0)
            .ok_or(ObserverError::InvalidConfiguration)?;
        let shared = self.shared.clone();
        let native_retirement = self.native_retirement.clone();
        let approvals = self.shared.clone();
        let selection = self.shared.clone();
        let display_choice = self.display;
        let opening = viewer.observe_with_renderer(
            move |display, original| async move {
                shared.bind_presentation_control(presentation_attempt, original)?;
                shared.events.push(Event {
                    kind: kind::VIDEO,
                    display_width: display.pixel_width,
                    display_height: display.pixel_height,
                    ..Event::default()
                });
                let (launch, retirement) = Launch::in_process(
                    Box::new(Presenter {
                        shared,
                        attempt: presentation_attempt,
                        display: (display.pixel_width, display.pixel_height),
                        decoder: None,
                    }),
                    epoch,
                )
                .and_then(Launch::retain_local_cleanup)
                .map_err(|_| ())?;
                *native_retirement.borrow_mut() = Some(retirement);
                Ok(launch)
            },
            ObserverPolicy::default(),
            self.control.then(ClockPolicy::default),
            move |catalog| selection.choose_display(display_choice, catalog),
            move |_notice| {
                approvals
                    .events
                    .state(state::AWAITING_APPROVAL, attempt_number);
                Ok(())
            },
        );
        let opened = opening.await?;
        let display = opened.display();
        let initial = opened.initial_presentation();
        let observer = self.observer.insert(opened);
        if let Some(factory) = self.playback_factory.as_mut() {
            self.playback = Some(Rc::from(factory(observer)));
        }
        let playback = self.playback.clone();
        self.shared
            .clipboard
            .configure(observer, &self.close_cx, || {
                !self.shared.close.load(Ordering::SeqCst)
            });
        if let Some(upload) = &self.shared.upload {
            upload.configure(observer);
        }
        if let Some(download) = &self.shared.download {
            download.configure(observer);
        }
        self.shared.serving.store(true, Ordering::SeqCst);
        let shared = self.shared.clone();
        let mut viewing = false;
        let mut announce_view = move |shared: &Shared| {
            if !viewing {
                viewing = true;
                let micros = u64::try_from(shared.started.elapsed().as_micros()).unwrap_or(0);
                let _ = shared.first_view_micros.compare_exchange(
                    0,
                    micros.max(1),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                shared.events.state(state::VIEWING, attempt_number);
            }
        };
        // frd decodes and submits the opening picture before serving, and its
        // callbacks carry only later pictures. On a static host the opening
        // picture is the only one, so it starts pending: without it the view
        // would never be announced or offer control.
        let mut pending = submitted(initial);
        let outcome = if self.control {
            let mut mapped = false;
            let mut last_shown = None;
            let mut attached = false;
            let mut requested = false;
            let mut hides_at_request = 0;
            let mut announced_control = false;
            let ui = move |state: InteractiveViewerState<'_>, frame: Option<Presentation>| {
                playback::poll(playback.as_deref());
                // Free the bounded content-free receipt slot on every turn,
                // including while viewing, requesting, stopping or hidden.
                shared.clipboard.collect();
                if shared.close.load(Ordering::SeqCst) {
                    shared.events.state(state::CLOSING, attempt_number);
                    return Ok(ControlFlow::Break(fr_wire::closure::Reason::Requested));
                }
                let fresh = shown(&shared, &mut pending, frame).filter(|f| last_shown != Some(*f));
                match state {
                    InteractiveViewerState::Viewing(view) => {
                        let original_hides = shared.hides.load(Ordering::SeqCst);
                        let Some(frame) = fresh.or(last_shown) else {
                            shared.refresh_control_request(false)?;
                            return Ok(ControlFlow::Continue(()));
                        };
                        if !mapped {
                            let request = view.request();
                            view.confirm_mapping(request.parent, request.target.view)
                                .map_err(|_| ())?;
                            mapped = true;
                        }
                        if fresh.is_some() {
                            witness(&view.visible(frame), frame, &mut pending, &mut last_shown);
                        }
                        announce_view(&shared);
                        // A session that keeps control asks again on every
                        // attempt (an internal reconnect retired the old
                        // request) and whenever the app returns to the front.
                        if !requested && shared.auto_control() {
                            shared.request_control();
                        }
                        let ready = !requested
                            && shared.visible.load(Ordering::SeqCst)
                            && view.evidence().is_ok();
                        shared.refresh_control_request(ready)?;
                        if ready && shared.take_control_request()? {
                            requested = true;
                            hides_at_request = original_hides;
                            view.request_control().map_err(|_| ())?;
                            shared
                                .events
                                .state(state::REQUESTING_CONTROL, attempt_number);
                        }
                    }
                    InteractiveViewerState::Requesting(pending) => {
                        if shared.hides.load(Ordering::SeqCst) != hides_at_request {
                            // Hidden while asking: the grant must not attach
                            // when the view returns (no automatic
                            // reacquisition), so the request ends the session.
                            shared.note_local_stop(LocalStop::Hidden);
                            return Ok(ControlFlow::Break(fr_wire::closure::Reason::Requested));
                        }
                        if let Some(frame) = fresh
                            && pending.visible(frame).is_ok()
                        {
                            last_shown = Some(frame);
                        }
                    }
                    InteractiveViewerState::Controlled(viewer) => {
                        if !requested {
                            return Err(()); // no local request on this owner
                        }
                        if let Some(frame) = fresh {
                            let _ = viewer.visible(frame);
                            last_shown = Some(frame);
                        }
                        if !attached {
                            match attach(viewer, display, &shared, hides_at_request)? {
                                Attach::NotYet
                                    if shared.hides.load(Ordering::SeqCst) == hides_at_request => {}
                                Attach::NotYet | Attach::Fenced => {
                                    if !shared.close.load(Ordering::SeqCst) {
                                        shared.note_local_stop(LocalStop::Hidden);
                                    }
                                    return Ok(ControlFlow::Break(
                                        fr_wire::closure::Reason::Requested,
                                    ));
                                }
                                Attach::Installed => {
                                    attached = true;
                                    if !announced_control {
                                        announced_control = true;
                                        shared.events.state(state::CONTROLLED, attempt_number);
                                    }
                                }
                            }
                        } else if !shared.controlled() {
                            // The local source was fenced (hidden view, a
                            // refused push): control, and so the session, ends.
                            return Ok(ControlFlow::Break(fr_wire::closure::Reason::Requested));
                        }
                        text::refresh_window(viewer, &shared);
                    }
                }
                Ok(ControlFlow::Continue(()))
            };
            observer
                .serve_interactive_session_until(
                    &self.close_cx,
                    1,
                    requested_capabilities(),
                    fr_client::input::Policy::default(),
                    ui,
                    |_result| {},
                )
                .await
                .map(|_| ())
        } else {
            observer
                .serve_until(move |frame| {
                    playback::poll(playback.as_deref());
                    if shown(&shared, &mut pending, frame).is_some() {
                        announce_view(&shared);
                    }
                    Ok(if shared.close.load(Ordering::SeqCst) {
                        shared.events.state(state::CLOSING, attempt_number);
                        ControlFlow::Break(fr_wire::closure::Reason::Requested)
                    } else {
                        ControlFlow::Continue(())
                    })
                })
                .await
                .map(|_| ())
                .map_err(ObserverError::Streaming)
        };
        self.shared.serving.store(false, Ordering::SeqCst);
        self.service_succeeded = outcome.is_ok();
        outcome
    }
    fn cleanup(
        &mut self,
        cx: &Cx,
        deadline: Deadline,
    ) -> impl Future<Output = Result<(), CallbackError>> {
        self.cleanup_succeeded = false;
        // Fence at call time: no input or local file choice outlives the attempt.
        self.shared.retire_presentation_control();
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        self.shared.clear_upload_selection();
        self.shared.retire_control_request();
        self.shared
            .requesting_control
            .store(false, Ordering::SeqCst);
        self.shared.retire_display();
        self.shared.stop_control(None);
        self.shared.clipboard.retire();
        if let Some(playback) = &self.playback {
            playback.stop();
        }
        if let Some(upload) = &self.shared.upload {
            upload.retire();
        }
        if let Some(download) = &self.shared.download {
            download.retire();
        }
        self.clipboard_cleanup = Some(deadline);
        self.shared.serving.store(false, Ordering::SeqCst);
        async move {
            let result = match self.observer.as_mut() {
                Some(observer) => {
                    self.terminal = self.terminal.or_else(|| reported_terminal(observer));
                    observer.close();
                    let media = observer.reap_media(cx, deadline).await;
                    let input = observer.reap_input_capture(cx, deadline).await;
                    let files = observer.reap_files(cx, deadline).await;
                    if let Err(error) = files {
                        // Retain the original bounded cleanup failure even if
                        // the source finishes immediately afterward. A later
                        // join is collection, not a repaired transfer result.
                        self.shared.files_cleaned(Err(error));
                    }
                    // Reap may time out before polling a just-finished source.
                    // Collect without a renewed wait budget, retaining the
                    // original timeout as failure even if joining now succeeds.
                    let collected_files = observer.collect_files();
                    self.files_pending = collected_files.is_none();
                    if let Some(result) = collected_files {
                        self.shared.files_cleaned(result);
                    }
                    let clipboard = observer.reap_clipboard(cx, deadline).await;
                    for _ in 0..2 {
                        let _ = observer.collect_clipboard();
                        self.shared.clipboard.collect();
                    }
                    media.is_ok()
                        && input.is_ok()
                        && files.is_ok()
                        && clipboard::cleanup_finished(clipboard)
                }
                None => {
                    let retirement = self.native_retirement.borrow().clone();
                    if let Some(retirement) = retirement {
                        retirement.reap(cx, deadline).await.is_ok()
                    } else {
                        true // Approval or selection ended before the factory ran.
                    }
                }
            };
            let audio = playback::reap(self.playback.as_deref(), cx, deadline).await;
            if !result || !audio {
                return Err(CallbackError);
            }
            self.playback = None;
            self.observer = None;
            self.started = false;
            *self.native_retirement.borrow_mut() = None;
            self.cleanup_succeeded = true;
            Ok(())
        }
    }
    fn status(&mut self, status: Status) -> Result<(), CallbackError> {
        let closing = self.shared.close.load(Ordering::SeqCst);
        match status {
            Status::Connecting { attempt } => {
                self.cleanup_succeeded = false;
                if self.started
                    || self.native_retirement.borrow().is_some()
                    || self.observer.is_some()
                    || self.playback.is_some()
                {
                    return Err(CallbackError);
                }
                if closing {
                    return Err(CallbackError);
                }
                self.terminal = None;
                self.preceding_failure = None;
                self.service_succeeded = false;
                self.shared
                    .events
                    .state(state::CONNECTING, u32::from(attempt));
            }
            Status::Authenticated { attempt } => {
                publish_pin(&self.shared, self.watch.as_ref());
                self.shared
                    .events
                    .state(state::AUTHENTICATED, u32::from(attempt));
            }
            Status::Reconnecting { attempt, .. } | Status::Reopening { attempt } => {
                self.shared.retire_control_request();
                self.shared
                    .requesting_control
                    .store(false, Ordering::SeqCst);
                if closing {
                    return Err(CallbackError);
                }
                self.shared
                    .events
                    .state(state::RECONNECTING, u32::from(attempt));
            }
            Status::Cleaning { failure, .. } => self.preceding_failure = failure,
            Status::Completed { .. } | Status::Stopped { .. } => {}
        }
        Ok(())
    }
    fn terminal_failure(&self) -> Option<ObserverError> {
        self.terminal
            .filter(|error| !self.service_succeeded || !requested_terminal(*error))
    }
}

/// Retain the original owner's authenticated result before its cleanup can
/// remove it (fr-native's macOS session's rule). Local close, media exit and
/// source release create no host proof.
fn reported_terminal(observer: &NativeObserver) -> Option<ObserverError> {
    use frd::session_startup::{ControlledViewerError, Error, StreamingViewerError};
    let viewing = observer.disconnect_outcome();
    let control = observer.control_disconnect_outcome();
    let revocation = control.and_then(|outcome| outcome.revocation);
    let exchanges = [viewing, control.map(|outcome| outcome.exchange)];
    let lease_error = |report| {
        ObserverError::Streaming(StreamingViewerError::Control(
            ControlledViewerError::LeaseRevoked(report),
        ))
    };
    let session_error = |report| {
        ObserverError::Streaming(StreamingViewerError::Session(Error::RemoteClosed(report)))
    };
    if let Some(report) = revocation
        && (!matches!(
            report.reason,
            fr_wire::lease_revoked::Reason::ClientRequested
                | fr_wire::lease_revoked::Reason::SessionEnded
        ) || report.cleanup == fr_wire::lease_revoked::CleanupStage::Failed)
    {
        return Some(lease_error(report));
    }
    if let Some(report) = exchanges
        .into_iter()
        .flatten()
        .filter_map(|outcome| outcome.report)
        .find(|report| {
            report.reason != fr_wire::closure::ClosedReason::ClientRequested
                || report.cleanup == fr_wire::closure::Cleanup::Incomplete
        })
    {
        return Some(session_error(report));
    }
    for outcome in exchanges.into_iter().flatten() {
        if let Err(error) = outcome.transport
            && !matches!(
                error,
                fr_transport::quic::Error::Expired
                    | fr_transport::quic::Error::Closed
                    | fr_transport::quic::Error::Backpressure
            )
        {
            return Some(ObserverError::Streaming(StreamingViewerError::Transport(
                error,
            )));
        }
    }
    revocation.map(lease_error).or_else(|| {
        exchanges
            .into_iter()
            .flatten()
            .find_map(|outcome| outcome.report)
            .map(session_error)
    })
}

/// Unused re-export guard: the event module's constants are the ABI.
pub use events::{kind as event_kind, state as event_state};

#[cfg(test)]
mod tests;
