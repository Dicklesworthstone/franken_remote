//! One native observer bootstrap, from approved startup to continuous receiving.
//! The selected display, connection and decoder are transferred, never recreated.
mod control_close;
mod inventory;
use super::{Viewer, ViewerSession, now, streaming};
use crate::input_quic::NegotiatedInput;
use crate::session_startup::native_control;
use crate::{
    display_selection::{DisplaySelection, SelectedDisplay},
    media::{PresentationReceipt, decoder_startup},
    media_quic::NegotiatedMedia,
    worker::{Deadline, Launch},
};
use asupersync::{cx::Cx, types::CancelKind};
use fr_client::startup::ApprovalNotice;
use fr_media::delivery::{BudgetUsage, ReceivePolicy};
use fr_media::freshness::ClockPolicy;
use fr_transport::quic::{self, Disposition, MediaChannel, Route};
use fr_wire::{
    Kind,
    attachment::{self, MediaRole, Message},
    display::{Catalog, Display},
    input::{InputDelivery, InputDirection},
};
use std::{
    future::{Future, poll_fn},
    pin::{Pin, pin},
    task::{Context, Poll},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidConfiguration,
    Expired,
    Application,
    Order,
    Allocation,
    Session(super::Error),
    Display(crate::display_selection::Error),
    Transport(quic::Error),
    Wire(fr_wire::WireError),
    Media(crate::media_quic::Error),
    Decoder(decoder_startup::Error),
    Streaming(streaming::Error),
    Input(crate::input_quic::Error),
    Clock(crate::media::clock::Error),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

/// One total budget includes unpolled time, approval, local choice, attachments,
/// configuration and first decode. Existing shorter stage deadlines still apply.
/// The default includes human consent before capture; approval notices and
/// replies never refresh it. Active observation/input lifetimes are separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub timeout: Duration,
    pub network_turn: Duration,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            network_turn: Duration::from_millis(5),
        }
    }
}
impl Policy {
    fn validate(self) -> Result<(), Error> {
        if self.timeout < Duration::from_millis(1)
            || self.timeout > Duration::from_secs(60)
            || self.network_turn < Duration::from_millis(1)
            || self.network_turn > Duration::from_millis(50)
        {
            return Err(Error::InvalidConfiguration);
        }
        Ok(())
    }
}
struct Budget {
    cx: Cx,
    until: u64,
    turn: Duration,
}
impl Budget {
    fn new(cx: Cx, policy: Policy) -> Result<Self, Error> {
        policy.validate()?;
        let us =
            u64::try_from(policy.timeout.as_micros()).map_err(|_| Error::InvalidConfiguration)?;
        let until = now(&cx)
            .map_err(Error::Session)?
            .checked_add(us)
            .ok_or(Error::Expired)?;
        Ok(Self {
            cx,
            until,
            turn: policy.network_turn,
        })
    }
    fn remaining(&self) -> Result<Duration, Error> {
        let result = now(&self.cx).map_err(Error::Session).and_then(|n| {
            self.until
                .checked_sub(n)
                .filter(|&n| n != 0)
                .map(Duration::from_micros)
                .ok_or(Error::Expired)
        });
        if result.is_err() {
            self.cx.cancel_fast(CancelKind::User);
        }
        result
    }
    fn wait(&self) -> Result<Duration, Error> {
        Ok(self.turn.min(self.remaining()?))
    }
    fn stage(&self) -> Result<Duration, Error> {
        Ok(Duration::from_secs(2).min(self.remaining()?))
    }
    /// The decoder startup stage (first picture): up to
    /// [`decoder_startup::MAX_STARTUP`], longer than an attachment stage.
    fn startup(&self) -> Result<Duration, Error> {
        Ok(decoder_startup::MAX_STARTUP.min(self.remaining()?))
    }
    fn live(&self) -> bool {
        self.remaining().is_ok()
    }
}

/// Original display proof stays owned for the complete viewing lifetime. The
/// first native completion is metadata, not visibility or an input grant.
/// No raw transport, decoder worker or mutable selection escapes this owner.
pub struct NativeObserver {
    selected: SelectedDisplay,
    display: Display,
    initial: streaming::Presentation,
    // Captured as soon as the actual first decoder receipt reaches this owner,
    // before the bootstrap's remaining network acknowledgements can wait.
    initial_received_at: Instant,
    // Keep the large receiver/transport owner out of nested bootstrap Poll results.
    // One stable allocation moves the same session; it does not clone its state.
    viewer: Box<streaming::StreamingViewer>,
    cx: Cx,
    input: Option<NegotiatedInput>,
    parent: fr_wire::negotiation::ControlBinding,
    view: fr_wire::decoder::Binding,
}
impl std::fmt::Debug for NativeObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NativeObserver([selected display and original decoder])")
    }
}
impl NativeObserver {
    /// Host playback audio: install the native client's local output once,
    /// before serving. Absence means the host did not select or attach playback,
    /// including an older host without the explicit control-audio extension.
    /// The output must isolate codec/device work from session/input servicing.
    pub fn configure_audio(
        &mut self,
        output: Box<dyn super::streaming::audio::AudioOutput>,
    ) -> Result<(), super::streaming::audio::Unavailable> {
        self.viewer.configure_audio(output)
    }
    /// Content-free packet counters; `None` when audio-down is absent.
    pub fn audio_statistics(&self) -> Option<super::streaming::audio::AudioStatistics> {
        self.viewer.audio_statistics()
    }
    /// Configure once before serving control. Factory/identifiers are local,
    /// independently permitted and never received from the peer. Clipboard starts
    /// automatically only after the ORIGINAL input grant and bilateral readiness;
    /// merely observing a desktop never opens or reads a clipboard.
    pub fn configure_clipboard(
        &mut self,
        config: crate::native_clipboard::Configuration,
    ) -> Result<crate::native_clipboard::Control, crate::clipboard_quic::Error> {
        if self.input.is_none() {
            return Err(crate::clipboard_quic::Error::NotNegotiated);
        }
        self.viewer.configure_clipboard(config)
    }
    /// Install one reverse folder job on this original control-capable observer.
    pub fn configure_folder_upload(
        &mut self,
        selection: &crate::native_files::UploadSelection,
    ) -> Result<crate::native_files::SendControl, crate::native_files::Absence> {
        if self.input.is_none() {
            return Err(crate::native_files::Absence::Unavailable);
        }
        self.viewer.configure_folder_upload(selection)
    }
    /// `fr connect --control --send`: hand this attempt's explicit selection
    /// to the controller's drop lane before serving. Only a control-capable
    /// observer can; typed absence when the host did not select the lane.
    pub fn configure_file_send(
        &mut self,
        request: crate::native_files::SendRequest,
    ) -> Result<crate::native_files::SendControl, crate::native_files::Absence> {
        if self.input.is_none() {
            return Err(crate::native_files::Absence::Unavailable);
        }
        self.viewer.configure_file_send(request)
    }
    /// Preserve one original upload lane for later explicit local selections.
    /// Each accepted selection has its own immutable result/cancel handle; no
    /// descriptor, permission or old result is carried across a reconnect.
    pub fn configure_file_send_with_intake(
        &mut self,
        request: crate::native_files::SendRequest,
    ) -> Result<
        (
            crate::native_files::SendControl,
            crate::native_files::SendIntake,
        ),
        crate::native_files::Absence,
    > {
        if self.input.is_none() {
            return Err(crate::native_files::Absence::Unavailable);
        }
        self.viewer.configure_file_send_with_intake(request)
    }
    /// Prepare the original negotiated upload for an explicit first selection
    /// made after connection. No source descriptor or disk worker exists yet.
    /// Read-only observers and unnegotiated or repeated configurations refuse.
    pub fn configure_file_drop(
        &mut self,
    ) -> Result<
        (
            crate::native_files::SendControl,
            crate::native_files::SendIntake,
        ),
        crate::native_files::Absence,
    > {
        if self.input.is_none() {
            return Err(crate::native_files::Absence::Unavailable);
        }
        self.viewer.configure_file_drop()
    }
    /// Register this attempt's explicitly selected client destination before
    /// native control service. The returned handle retains every actual terminal
    /// result and can cancel only this optional file operation.
    pub fn request_receive_files(
        &mut self,
        request: crate::native_files::ReceiveRequest,
    ) -> Result<crate::native_files::ReceiveControl, crate::native_files::Absence> {
        if self.input.is_none() {
            return Err(crate::native_files::Absence::Unavailable);
        }
        self.viewer.request_receive_files(request)
    }
    /// Nonblocking transfer of at most one retained terminal receipt to the UI
    /// handle, including after close. Call again after collecting a full UI slot.
    pub fn collect_clipboard(&mut self) -> Result<(), crate::clipboard_quic::Error> {
        self.viewer.collect_clipboard()
    }
    /// Stop only the optional clipboard owner and observe native cleanup. A
    /// timeout retains its thread handle and can be followed by another reap.
    /// Media/input cleanup remain separately observable operations.
    pub async fn reap_clipboard(
        &mut self,
        cleanup: &Cx,
        deadline: Deadline,
    ) -> Result<crate::native_clipboard::Cleanup, crate::clipboard_quic::Error> {
        self.viewer.reap_clipboard(cleanup, deadline).await
    }
    /// The original file publication receipt, including after closing this
    /// observer. Neither cleanup nor reconnection can undo the reported effect.
    pub fn file_result(&mut self) -> Option<super::super::FileSendReceipt> {
        self.viewer.file_result()
    }
    pub fn take_file_result(&mut self) -> Option<super::super::FileSendReceipt> {
        self.viewer.take_file_result()
    }
    /// Ordered, content-free batch results also survive native observer shutdown.
    pub fn file_batch_report(&mut self) -> Option<fr_files::sender::batch::Report> {
        self.viewer.file_batch_report()
    }
    pub fn take_file_batch_report(&mut self) -> Option<fr_files::sender::batch::Report> {
        self.viewer.take_file_batch_report()
    }
    /// Fence at call time and join the original file source under the existing
    /// closing budget. This observer must be retained until cleanup completes.
    pub fn reap_files<'a>(
        &'a mut self,
        cleanup: &'a Cx,
        deadline: Deadline,
    ) -> impl Future<Output = Result<(), super::super::FileSendError>> + 'a {
        self.viewer.reap_files(cleanup, deadline)
    }
    /// Retire and nonblockingly collect original file owners, including after
    /// the original bounded cleanup wait expired. No transfer is restarted.
    pub fn collect_files(&mut self) -> Option<Result<(), super::super::FileSendError>> {
        self.viewer.collect_files()
    }
    pub const fn display(&self) -> Display {
        self.display
    }
    pub const fn initial_presentation(&self) -> streaming::Presentation {
        self.initial
    }
    /// Original local receipt time, before the remaining bootstrap work. This
    /// is neither a host capture timestamp nor proof of physical visibility.
    pub const fn initial_presentation_received_at(&self) -> Instant {
        self.initial_received_at
    }
    /// Explicit one-shot export of the initial presented viewport. This is
    /// bounded local worker IPC beside the original network service, never a
    /// fresh capture, new connection, visibility proof or reusable input grant.
    /// Only an observation-only owner before serving may request it, once.
    pub fn snapshot_initial(
        &mut self,
    ) -> impl Future<
        Output = Result<Option<fr_media::worker::presentation_snapshot::Snapshot>, Error>,
    > + '_ {
        let snapshot = self.viewer.snapshot_initial(self.initial.frame);
        async move { snapshot.await.map_err(Error::Streaming) }
    }
    /// Opt in to bounded on-demand export on this same continuing viewer.
    /// Requests carry an exact presentation stamp; no pixels are copied until
    /// an authenticated local caller explicitly requests them.
    pub fn snapshot_handle(&mut self) -> Result<fr_client::robot::snapshot::Handle, Error> {
        self.viewer.snapshot_handle().map_err(Error::Streaming)
    }
    /// Request metadata uses this actual selected display, not caller-guessed
    /// channel IDs or generations. Capabilities remain a request, not permission.
    pub fn control_request(
        &self,
        sequence: u64,
        capabilities: fr_core::input_submission::Capabilities,
    ) -> Result<fr_wire::control::Request, Error> {
        now(&self.cx).map_err(Error::Session)?;
        Ok(fr_wire::control::Request {
            parent: self.parent,
            sequence,
            target: native_control::target(self.display, self.view, capabilities)
                .map_err(Error::Wire)?,
        })
    }
    /// The request both serving paths send: the wanted operations met with
    /// what negotiation allows. The host never clamps, so a host whose input
    /// executor cannot scroll by lines grants everything but the wheel.
    fn negotiated_request(
        &mut self,
        sequence: u64,
        wanted: fr_core::input_submission::Capabilities,
    ) -> Result<fr_wire::control::Request, Error> {
        let allowed = self.viewer.requestable().map_err(Error::Streaming)?;
        self.control_request(sequence, wanted.meet(allowed))
    }
    pub fn presentation_reports(&self) -> u64 {
        self.viewer.presentation_reports()
    }
    /// Observe native input cleanup on the original session, including after a
    /// stopped interactive service. Pending cleanup is never reported completed.
    pub fn input_capture_cleanup(&mut self) -> super::controlled::events::CaptureCleanup {
        self.viewer.input_capture_cleanup()
    }
    /// Fence the original session immediately and await native input cleanup
    /// under the SAME absolute budget as the other closing resources. A failure
    /// retains the owner; reconnection must not assume the producer disappeared.
    pub fn reap_input_capture<'a>(
        &'a mut self,
        cleanup: &'a Cx,
        deadline: Deadline,
    ) -> impl Future<
        Output = Result<
            super::controlled::events::CaptureCleanup,
            super::controlled::events::CaptureReapError,
        >,
    > + 'a {
        self.viewer.reap_input_capture(cleanup, deadline)
    }
    pub fn last_result(&mut self) -> Option<fr_client::input::ResultEvent> {
        self.viewer.last_result()
    }
    /// Continue the explicit control-capable bootstrap without exposing or
    /// replacing the connection, input attachment, selected display or decoder.
    /// Visibility and mapping still require independent local UI confirmation.
    /// The grant request is constructed NOW, including its fixed timeout.
    pub fn serve_requesting_control<'a>(
        &'a mut self,
        sequence: u64,
        capabilities: fr_core::input_submission::Capabilities,
        policy: fr_client::input::Policy,
        ui: impl FnMut(streaming::ControlState<'_>, Option<streaming::Presentation>) -> Result<(), ()>
        + 'a,
        result: impl FnMut(fr_client::input::ResultEvent) + 'a,
    ) -> impl Future<Output = Result<(), Error>> + 'a {
        let cx = self.cx.clone();
        let request = self.negotiated_request(sequence, capabilities);
        let future = request.and_then(|request| {
            self.input
                .take()
                .ok_or(Error::InvalidConfiguration)
                .map(|input| {
                    self.viewer.serve_requesting_control(
                        input,
                        request,
                        policy,
                        ui,
                        result,
                        |_, _| Err(()),
                    )
                })
        });
        Attempt {
            cx,
            complete: false,
            inner: Box::pin(async move { future?.await.map_err(Error::Streaming) }),
        }
    }
    /// Keep the actual native viewer read-only until the local UI explicitly asks
    /// for control. Decoding, repair, observation renewal, clock correlation and
    /// source-bound presentation reports continue on the same connection before
    /// that decision. `ViewingControl::request_control` starts the one existing
    /// request deadline at the decision point; this wrapper does not pre-reserve
    /// the host Seat, synthesize visibility, or silently upgrade Observe intent.
    pub fn serve_interactive_control<'a>(
        &'a mut self,
        sequence: u64,
        capabilities: fr_core::input_submission::Capabilities,
        policy: fr_client::input::Policy,
        ui: impl FnMut(
            streaming::InteractiveState<'_>,
            Option<streaming::Presentation>,
        ) -> Result<(), ()>
        + 'a,
        result: impl FnMut(fr_client::input::ResultEvent) + 'a,
    ) -> impl Future<Output = Result<(), Error>> + 'a {
        let cx = self.cx.clone();
        let request = self.negotiated_request(sequence, capabilities);
        let future = request.and_then(|request| {
            self.input
                .take()
                .ok_or(Error::InvalidConfiguration)
                .map(|input| {
                    self.viewer.serve_interactive_control(
                        input,
                        request,
                        policy,
                        ui,
                        result,
                        |_, _| Err(()),
                    )
                })
        });
        Attempt {
            cx,
            complete: false,
            inner: Box::pin(async move { future?.await.map_err(Error::Streaming) }),
        }
    }
    pub fn control(&self) -> streaming::StreamingViewerControl {
        self.viewer.control()
    }
    pub fn worker_id(&self) -> Option<u32> {
        self.viewer.worker_id()
    }
    pub fn statistics(&self) -> streaming::Statistics {
        self.viewer.statistics()
    }
    pub fn quality_handle(&self) -> Option<streaming::QualityHandle> {
        self.viewer.quality_handle()
    }
    pub fn budget_usage(&self) -> BudgetUsage {
        self.viewer.budget_usage()
    }
    pub fn close(&mut self) {
        self.viewer.close();
        self.selected.invalidate();
    }
    /// The callback is bounded/nonblocking; a native compositor submission must
    /// not be relabelled visible. This API cannot acquire or synthesize control.
    pub fn serve<'a>(
        &'a mut self,
        mut ui: impl FnMut(Option<streaming::Presentation>) -> Result<(), ()> + 'a,
    ) -> impl Future<Output = Result<(), streaming::Error>> + 'a {
        self.viewer.serve(
            move |input, frame| {
                if input.is_some() {
                    return Err(());
                }
                ui(frame)
            },
            |_| {},
            |_, _| Err(()),
        )
    }
    /// The originally negotiated role, not an input grant or current readiness.
    /// Native shells may opt into orderly close only for this observation path.
    pub fn is_observation_only(&self) -> bool {
        self.viewer.observation_only()
    }
    /// Retire the original presentation/decoder scope and exchange a close
    /// request without borrowing raw transport. Retain this observer to reap its
    /// decoder afterward; the host report does not confirm local native cleanup.
    pub fn disconnect(
        &mut self,
        reason: fr_wire::closure::Reason,
    ) -> impl Future<Output = Result<fr_transport::quic::CloseOutcome, streaming::Error>> + '_ {
        self.selected.invalidate();
        self.viewer.disconnect(reason)
    }
    /// Continue the ordinary observation loop until the local UI chooses an
    /// orderly close. Emergency stop and callback failures retain their existing
    /// immediate cancellation behavior, including for control-capable sessions.
    pub fn serve_until<'a>(
        &'a mut self,
        ui: impl FnMut(
            Option<streaming::Presentation>,
        ) -> Result<std::ops::ControlFlow<fr_wire::closure::Reason>, ()>
        + 'a,
    ) -> impl Future<Output = Result<fr_transport::quic::CloseOutcome, streaming::Error>> + 'a {
        self.viewer.serve_until(ui)
    }
    /// Separate request acknowledgement, optional report and transport outcome.
    /// Local cleanup and missing input/effect receipts are never inferred here.
    pub fn disconnect_outcome(&self) -> Option<fr_transport::quic::CloseOutcome> {
        self.viewer.disconnect_outcome()
    }
    pub async fn reap_media(
        &mut self,
        cleanup: &Cx,
        deadline: Deadline,
    ) -> Result<asupersync::process::ExitStatus, crate::media::Error> {
        self.close();
        self.viewer.reap_media(cleanup, deadline).await
    }
}
impl Drop for NativeObserver {
    fn drop(&mut self) {
        self.close();
    }
}

impl Viewer {
    /// Complete the existing negotiation (including optional host-side consent),
    /// require an explicit local full-display choice, attach the three media
    /// roles, validate HEVC, configure the real worker and decode its first IDR.
    /// `choose` returns None while local UI is pending; it is called again between
    /// bounded network turns. `approval` is a notification, NEVER an approval RPC.
    /// Both callbacks must be nonblocking. Dropping an unpolled attempt is terminal.
    pub fn observe<'a>(
        self,
        launch: Launch,
        policy: Policy,
        choose: impl FnMut(&Catalog) -> Result<Option<u128>, ()> + 'a,
        approval: impl FnMut(ApprovalNotice) -> Result<(), ()> + 'a,
    ) -> impl Future<Output = Result<NativeObserver, Error>> + 'a {
        self.observe_native(
            move |_, _| async move { Ok(launch) },
            policy,
            None,
            choose,
            approval,
        )
    }
    /// Prepare control after the SAME approved startup, display selection and
    /// first native decode. Positive capability selection is required; this
    /// does not upgrade observation intent or send a control request yet.
    pub fn observe_for_control<'a>(
        self,
        launch: Launch,
        policy: Policy,
        clock: ClockPolicy,
        choose: impl FnMut(&Catalog) -> Result<Option<u128>, ()> + 'a,
        approval: impl FnMut(ApprovalNotice) -> Result<(), ()> + 'a,
    ) -> impl Future<Output = Result<NativeObserver, Error>> + 'a {
        self.observe_native(
            move |_, _| async move { Ok(launch) },
            policy,
            Some(clock),
            choose,
            approval,
        )
    }
    /// Create the local renderer only AFTER approved, explicit display selection.
    /// The one-use factory receives the exact selected geometry and the ORIGINAL
    /// terminal stop. Its future runs alongside renewal/control under the same
    /// call-time bootstrap deadline. Polling the factory must not block. Keep the
    /// native window owner outside the
    /// future through streaming and decoder cleanup. This does not grant input
    /// or turn a map/submission receipt into visibility evidence. Some(clock)
    /// requires the existing positive control-capability/intent negotiation.
    pub fn observe_with_renderer<'a, F>(
        self,
        renderer: impl FnOnce(Display, streaming::StreamingViewerControl) -> F + 'a,
        policy: Policy,
        clock: Option<ClockPolicy>,
        choose: impl FnMut(&Catalog) -> Result<Option<u128>, ()> + 'a,
        approval: impl FnMut(ApprovalNotice) -> Result<(), ()> + 'a,
    ) -> impl Future<Output = Result<NativeObserver, Error>> + 'a
    where
        F: Future<Output = Result<Launch, ()>> + 'a,
    {
        self.observe_native(renderer, policy, clock, choose, approval)
    }
    fn observe_native<'a, F: Future<Output = Result<Launch, ()>> + 'a>(
        self,
        launch: impl FnOnce(Display, streaming::StreamingViewerControl) -> F + 'a,
        policy: Policy,
        clock: Option<ClockPolicy>,
        mut choose: impl FnMut(&Catalog) -> Result<Option<u128>, ()> + 'a,
        mut approval: impl FnMut(ApprovalNotice) -> Result<(), ()> + 'a,
    ) -> impl Future<Output = Result<NativeObserver, Error>> + 'a {
        let cx = self.cx.clone();
        let budget = Budget::new(cx.clone(), policy);
        Attempt {
            cx,
            complete: false,
            inner: Box::pin(async move {
                let budget = budget?;
                Box::pin(bootstrap(
                    Box::pin(approved(self, &budget, &mut approval)).await?,
                    launch,
                    &budget,
                    &mut choose,
                    clock,
                ))
                .await
            }),
        }
    }
}
impl ViewerSession {
    /// The same path for applications that already completed shared startup.
    /// This never changes the negotiated intent or requests an input lease.
    pub fn observe<'a>(
        self,
        launch: Launch,
        policy: Policy,
        choose: impl FnMut(&Catalog) -> Result<Option<u128>, ()> + 'a,
    ) -> impl Future<Output = Result<NativeObserver, Error>> + 'a {
        self.observe_native(move |_, _| async move { Ok(launch) }, policy, None, choose)
    }
    /// The same explicit path for an already approved session. The existing
    /// session must not already own a clock: there is exactly one estimator.
    pub fn observe_for_control<'a>(
        self,
        launch: Launch,
        policy: Policy,
        clock: ClockPolicy,
        choose: impl FnMut(&Catalog) -> Result<Option<u128>, ()> + 'a,
    ) -> impl Future<Output = Result<NativeObserver, Error>> + 'a {
        self.observe_native(
            move |_, _| async move { Ok(launch) },
            policy,
            Some(clock),
            choose,
        )
    }
    /// Deferred local renderer for this already-approved ORIGINAL session.
    /// Selection, factory waiting and first decode share one existing deadline;
    /// this is the same path as `Viewer::observe_with_renderer`, not a reconnect.
    pub fn observe_with_renderer<'a, F>(
        self,
        renderer: impl FnOnce(Display, streaming::StreamingViewerControl) -> F + 'a,
        policy: Policy,
        clock: Option<ClockPolicy>,
        choose: impl FnMut(&Catalog) -> Result<Option<u128>, ()> + 'a,
    ) -> impl Future<Output = Result<NativeObserver, Error>> + 'a
    where
        F: Future<Output = Result<Launch, ()>> + 'a,
    {
        self.observe_native(renderer, policy, clock, choose)
    }
    fn observe_native<'a, F: Future<Output = Result<Launch, ()>> + 'a>(
        self,
        launch: impl FnOnce(Display, streaming::StreamingViewerControl) -> F + 'a,
        policy: Policy,
        clock: Option<ClockPolicy>,
        mut choose: impl FnMut(&Catalog) -> Result<Option<u128>, ()> + 'a,
    ) -> impl Future<Output = Result<NativeObserver, Error>> + 'a {
        let cx = self.cx.clone();
        let budget = Budget::new(cx.clone(), policy);
        Attempt {
            cx,
            complete: false,
            inner: Box::pin(async move {
                Box::pin(bootstrap(self, launch, &budget?, &mut choose, clock)).await
            }),
        }
    }
}
// The guard lives OUTSIDE the async body: fence before dropping native work,
// including unpolled abandonment or unwinding from a local UI callback.
struct Attempt<F> {
    cx: Cx,
    complete: bool,
    inner: Pin<Box<F>>,
}
impl<T, F: Future<Output = Result<T, Error>>> Future for Attempt<F> {
    type Output = F::Output;
    fn poll(self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let result = this.inner.as_mut().poll(task);
        if let Poll::Ready(value) = &result {
            this.complete = value.is_ok();
            if !this.complete {
                this.cx.cancel_fast(CancelKind::User);
            }
        }
        result
    }
}
impl<F> Drop for Attempt<F> {
    fn drop(&mut self) {
        if !self.complete {
            self.cx.cancel_fast(CancelKind::User);
        }
    }
}
#[allow(clippy::unnecessary_wraps)]
fn retain(_: Route, _: &[u8]) -> Result<Disposition, ()> {
    Ok(Disposition::Blocked)
}

// The same negotiation/approval driver serves both metadata inspection and
// decoder startup. Neither path supplies its own authority or approval decision.
async fn approved(
    mut viewer: Viewer,
    budget: &Budget,
    approval: &mut impl FnMut(ApprovalNotice) -> Result<(), ()>,
) -> Result<ViewerSession, Error> {
    let mut notified = None;
    while !viewer.is_complete() {
        viewer.drive(budget.wait()?).await.map_err(Error::Session)?;
        if let Some(notice) = viewer.approval()
            && notified != Some(notice)
        {
            // Fence even when an embedding UI catches a callback panic while
            // retaining the failed startup future instead of dropping it.
            struct Notify<'a>(&'a Cx, bool);
            impl Drop for Notify<'_> {
                fn drop(&mut self) {
                    if !self.1 {
                        self.0.cancel_fast(CancelKind::User);
                    }
                }
            }
            let mut notification = Notify(&budget.cx, false);
            approval(notice).map_err(|()| Error::Application)?;
            notification.1 = true;
            notified = Some(notice);
            budget.remaining()?;
        }
    }
    budget.remaining()?;
    viewer.finish().map_err(Error::Session)
}

async fn choose_display(
    session: &mut ViewerSession,
    budget: &Budget,
    choose: &mut impl FnMut(&Catalog) -> Result<Option<u128>, ()>,
) -> Result<SelectedDisplay, Error> {
    let mut selection: DisplaySelection = session
        .select_display(budget.remaining()?)
        .map_err(Error::Display)?;
    let mut chosen = false;
    loop {
        budget.remaining()?;
        let clock_ready = session.clock_correlation().map_err(Error::Clock)?.is_some();
        let picked = {
            let (q, _) = session.io().map_err(Error::Session)?;
            // Drain the bounded catalog even if it precedes the first clock
            // reply. Withhold SelectDisplay until the clock is measured, so
            // the host cannot enqueue media bindings ahead of that reply.
            selection.dispatch(q).map_err(Error::Display)?;
            if clock_ready
                && !chosen
                && let Some(catalog) = selection.catalog(q).map_err(Error::Display)?
            {
                choose(catalog).map_err(|()| Error::Application)?
            } else {
                None
            }
        };
        if let Some(handle) = picked {
            budget.remaining()?;
            // The application callback cannot extend the original observation.
            let (q, _) = session.io().map_err(Error::Session)?;
            selection.choose(q, handle).map_err(Error::Display)?;
            chosen = true;
        }
        let (q, _) = session.io().map_err(Error::Session)?;
        selection.transmit(q).map_err(Error::Display)?;
        if selection.is_complete() {
            return selection.finish(q).map_err(Error::Display);
        }
        session
            .drive(budget.wait()?, retain)
            .await
            .map_err(Error::Session)?;
    }
}

/// One bounded owned record. A second ready record remains in the transport's
/// existing bounded queue; it cannot overwrite the record being acted upon.
struct RecordSlot {
    bytes: Vec<u8>,
    len: usize,
    route: Route,
    kind: Kind,
}
impl RecordSlot {
    fn new(maximum: usize, route: Route, kind: Kind) -> Result<Self, Error> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(maximum)
            .map_err(|_| Error::Allocation)?;
        bytes.resize(maximum, 0);
        Ok(Self {
            bytes,
            len: 0,
            route,
            kind,
        })
    }
    fn receive(&mut self, route: Route, bytes: &[u8]) -> Result<Disposition, ()> {
        if route != self.route || bytes.get(6..8) != Some(&(self.kind as u16).to_be_bytes()) {
            return Ok(Disposition::Blocked);
        }
        if self.len != 0 {
            return Ok(Disposition::Blocked);
        }
        if bytes.len() > self.bytes.len() {
            return Err(());
        }
        self.bytes[..bytes.len()].copy_from_slice(bytes);
        self.len = bytes.len();
        Ok(Disposition::Consumed)
    }
}
async fn receive_record(
    session: &mut ViewerSession,
    budget: &Budget,
    slot: &mut RecordSlot,
) -> Result<(), Error> {
    while slot.len == 0 {
        session
            .drive(budget.wait()?, |r, b| slot.receive(r, b))
            .await
            .map_err(Error::Session)?;
    }
    budget.remaining()?;
    Ok(())
}
fn role_index(role: MediaRole, controlled: bool, audio: bool) -> Result<usize, Error> {
    match role {
        MediaRole::Configuration => Ok(0),
        MediaRole::Recovery => Ok(1),
        MediaRole::Video => Ok(2),
        MediaRole::Input if controlled => Ok(3),
        // Audio has its own slot in BOTH modes, after explicit capability
        // selection. No unselected audio or input role is accepted here.
        MediaRole::AudioDown if audio => Ok(4),
        MediaRole::Input
        | MediaRole::Clipboard
        | MediaRole::Files
        | MediaRole::FilesDownload
        | MediaRole::AudioUp
        | MediaRole::AudioDown => Err(Error::Order),
    }
}
async fn attach_media(
    session: &mut ViewerSession,
    budget: &Budget,
    selected: &SelectedDisplay,
    controlled: bool,
) -> Result<(NegotiatedMedia, Route, Option<NegotiatedInput>), Error> {
    let mut channels: [Option<MediaChannel>; 5] = std::array::from_fn(|_| None);
    let mut slot = RecordSlot::new(
        attachment::BINDING_RECORD_BYTES,
        Route::Stream(session.routes.inbound),
        Kind::StreamBinding,
    )?;
    let audio = native_control::audio_selected(&session.opened.selection);
    for _ in 0..3 + usize::from(controlled) + usize::from(audio) {
        receive_record(session, budget, &mut slot).await?;
        let Message::Binding(descriptor) = attachment::decode(
            &slot.bytes[..slot.len],
            session.opened.binding,
            session.opened.binding.id,
            &session.opened.selection.limits,
            InputDirection::HostToViewer,
            InputDelivery::Reliable,
        )
        .map_err(Error::Wire)?
        else {
            return Err(Error::Order);
        };
        let index = role_index(descriptor.role, controlled, audio)?;
        if channels[index].is_some() {
            return Err(Error::Order);
        }
        selected
            .check_binding(session.io().map_err(Error::Session)?.0, descriptor.binding)
            .map_err(Error::Display)?;
        let mut channel = session
            .accept_media_channel(&slot.bytes[..slot.len], budget.stage()?)
            .map_err(Error::Session)?;
        slot.bytes.fill(0);
        slot.len = 0;
        loop {
            let (q, _) = session.io().map_err(Error::Session)?;
            channel
                .dispatch(q, &budget.cx, || budget.live())
                .map_err(Error::Transport)?;
            channel
                .transmit(q, &budget.cx, || budget.live())
                .map_err(Error::Transport)?;
            if channel
                .finish(q, &budget.cx, || budget.live())
                .map_err(Error::Transport)?
                .is_some()
            {
                break;
            }
            session
                .drive(budget.wait()?, retain)
                .await
                .map_err(Error::Session)?;
        }
        channels[index] = Some(channel);
    }
    let [
        Some(configuration),
        Some(recovery),
        Some(video),
        input,
        audio_channel,
    ] = channels
    else {
        return Err(Error::Order);
    };
    let selection = session.opened.selection.clone();
    let (q, _) = session.io().map_err(Error::Session)?;
    let route = Route::Stream(
        configuration
            .completed_on(q)
            .map_err(Error::Transport)?
            .inbound,
    );
    let mut media = NegotiatedMedia::new(q, &selection, &configuration, &recovery, &video)
        .map_err(Error::Media)?;
    if let Some(channel) = audio_channel {
        media.attach_audio(q, &channel).map_err(Error::Media)?;
    }
    let input = input
        .map(|input| {
            NegotiatedInput::new(q, &selection, &configuration, input).map_err(Error::Input)
        })
        .transpose()?;
    if controlled != input.is_some() {
        return Err(Error::Order);
    }
    Ok((media, route, input))
}

/// A successful native result is held until the already-polled network turn
/// finishes. No select/race drops a healthy QUIC drive when the codec completes.
fn during<T>(
    session: &mut ViewerSession,
    budget: &Budget,
    native: impl Future<Output = Result<T, decoder_startup::Error>>,
) -> impl Future<Output = Result<T, Error>> {
    // Return the canonical future directly: another async wrapper would retain
    // a second large decoder future in composed startup stack frames.
    during_application(session, budget, async move {
        native.await.map_err(Error::Decoder)
    })
}

// One canonical network/native join. Success never drops an already-polled
// network turn. Failure/cancellation fences before releasing foreign work.
async fn during_application<T>(
    session: &mut ViewerSession,
    budget: &Budget,
    native: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    let mut native = pin!(native);
    loop {
        let mut result = None;
        let mut network = pin!(session.drive(budget.wait()?, retain));
        poll_fn(|task| {
            budget.remaining()?;
            if result.is_none()
                && let Poll::Ready(value) = native.as_mut().poll(task)
            {
                result = Some(value);
            }
            if let Some(Err(error)) = result.as_ref() {
                budget.cx.cancel_fast(CancelKind::User);
                return Poll::Ready(Err(*error));
            }
            match network.as_mut().poll(task) {
                Poll::Ready(Err(error)) => {
                    budget.cx.cancel_fast(CancelKind::User);
                    Poll::Ready(Err(Error::Session(error)))
                }
                Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
                Poll::Pending => Poll::Pending,
            }
        })
        .await?;
        if let Some(value) = result {
            budget.remaining()?;
            return value;
        }
    }
}
async fn bootstrap<F: Future<Output = Result<Launch, ()>>>(
    mut session: ViewerSession,
    launch: impl FnOnce(Display, streaming::StreamingViewerControl) -> F,
    budget: &Budget,
    choose: &mut impl FnMut(&Catalog) -> Result<Option<u128>, ()>,
    clock: Option<ClockPolicy>,
) -> Result<NativeObserver, Error> {
    budget.remaining()?;
    if !native_control::profile(&session.opened.selection, clock.is_some()) {
        return Err(Error::InvalidConfiguration);
    }
    // `Some` still requests the control-capable bootstrap. View-only sessions
    // also measure the original host observation deadline before any renderer
    // factory, native decode, or media admission can use the grant.
    session
        .enable_clock_sync(clock.unwrap_or_default())
        .map_err(Error::Clock)?;
    let selected = choose_display(&mut session, budget, choose).await?;
    let display = selected
        .display(session.io().map_err(Error::Session)?.0)
        .map_err(Error::Display)?;
    let stop = session.control();
    let launch = during_application(&mut session, budget, async move {
        launch(display, stop).await.map_err(|()| Error::Application)
    })
    .await?;
    // Native setup must never outlive the original selection/authority budget.
    selected
        .check(session.io().map_err(Error::Session)?.0)
        .map_err(Error::Display)?;
    let (media, route, input) =
        attach_media(&mut session, budget, &selected, clock.is_some()).await?;
    let mut config = RecordSlot::new(
        session.opened.selection.limits.max_control_message_bytes() as usize,
        route,
        Kind::DecoderConfiguration,
    )?;
    receive_record(&mut session, budget, &mut config).await?;
    let (q, _) = session.io().map_err(Error::Session)?;
    let setup = selected
        .decoder_setup(q, &media, budget.startup()?)
        .map_err(Error::Display)?;
    let receive = media
        .receiver_config(q, ReceivePolicy::default())
        .map_err(Error::Media)?;
    let prepared = decoder_startup::Viewer::prepare(
        budget.cx.clone(),
        q,
        &setup,
        &config.bytes[..config.len],
        receive,
    )
    .map_err(Error::Decoder)?;
    drop(config);
    let mut decoder = Box::pin(during(&mut session, budget, prepared.configure(launch))).await?;
    decoder
        .check_transport(session.io().map_err(Error::Session)?.0)
        .map_err(Error::Decoder)?;
    send_decoder(&mut session, budget, &mut decoder).await?;
    let (initial, initial_received_at): (PresentationReceipt, Instant) = loop {
        let mut failure = None;
        media
            .receive_ready(
                &budget.cx,
                session.io().map_err(Error::Session)?.0,
                || budget.live(),
                |channel, bytes| {
                    decoder.receive_media(channel, bytes).map_err(|e| {
                        failure = Some(e);
                    })?;
                    Ok(Disposition::Consumed)
                },
            )
            .map_err(|e| failure.map_or(Error::Media(e), Error::Decoder))?;
        let completion = Box::pin(during(&mut session, budget, decoder.present_first()))
            .await?
            .map(|receipt| (receipt, Instant::now()));
        decoder
            .check_transport(session.io().map_err(Error::Session)?.0)
            .map_err(Error::Decoder)?;
        if let Some(completion) = completion {
            break completion;
        }
    };
    send_decoder(&mut session, budget, &mut decoder).await?;
    selected
        .check(session.io().map_err(Error::Session)?.0)
        .map_err(Error::Display)?;
    budget.remaining()?;
    let parent = session.opened.binding;
    let view = media.binding();
    let presentation = streaming::Presentation {
        frame: initial.frame,
        stage: initial.stage,
    };
    let viewer = session
        .into_streaming_presented(media, decoder, initial)
        .map_err(Error::Streaming)?;
    Ok(NativeObserver {
        selected,
        display,
        initial: presentation,
        initial_received_at,
        viewer: Box::new(viewer),
        cx: budget.cx.clone(),
        input,
        parent,
        view,
    })
}
async fn send_decoder(
    session: &mut ViewerSession,
    budget: &Budget,
    decoder: &mut decoder_startup::Viewer,
) -> Result<(), Error> {
    loop {
        budget.remaining()?;
        let queued = decoder
            .transmit(session.io().map_err(Error::Session)?.0)
            .map_err(Error::Decoder)?;
        session
            .drive(budget.wait()?, retain)
            .await
            .map_err(Error::Session)?;
        decoder
            .check_transport(session.io().map_err(Error::Session)?.0)
            .map_err(Error::Decoder)?;
        if queued {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod consent_budget;
#[cfg(test)]
mod tests;
