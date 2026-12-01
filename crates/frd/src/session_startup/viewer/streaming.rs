//! Continuous native receiving without lending the connection to a codec.
//! One owned picture stays charged while QUIC, repairs and control keep moving.
mod acquisition;
pub(crate) mod audio;
mod continuation;
mod cursor;
mod disconnect;
pub(in crate::session_startup) mod files;
mod interactive;
mod live_snapshot;
mod native_turn;
mod quality;
mod recovery;
mod repair;
mod repair_send;
mod snapshot;
use super::{
    ViewerSession,
    controlled::{ControlledViewer, ViewerControl},
    now,
};
use crate::{
    media::presented::{self as presented, ViewSample, ViewerPresentation},
    media::receiver_feedback::{self as feedback, Setup, ViewerFeedback},
    media::{self, PresentationStage, Presenter, decoder_startup},
    media_quic::{NegotiatedMedia, recovery as recovery_control},
    worker::Deadline,
};
pub use acquisition::{PendingControl, State as ControlState};
use asupersync::{cx::Cx, types::CancelKind};
use fr_client::input::ResultEvent;
use fr_media::{
    access_unit::FrameId,
    delivery::{BudgetUsage, DeliveryError, ReceivePipeline},
};
use fr_transport::quic::{self, Disposition, Route};
pub use interactive::{InteractiveCloseOutcome, InteractiveState, ViewingControl};
pub use quality::{Fault as QualityFault, Handle as QualityHandle};
use repair::Repair;
use std::{
    future::{Future, poll_fn},
    pin::{Pin, pin},
    task::{Context, Poll},
    time::Duration,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Session(super::Error),
    Clipboard(crate::clipboard_quic::Error),
    Control(super::controlled::Error),
    Startup(decoder_startup::Error),
    Media(media::Error),
    Routes(crate::media_quic::Error),
    Delivery(DeliveryError),
    Recovery(recovery_control::Error),
    Replacement(crate::media_quic::replacement::Error),
    Transport(quic::Error),
    Feedback(feedback::Error),
    Quality(QualityFault),
    PresentedState(presented::Error),
    Freshness(fr_media::freshness::Error),
    /// A malformed or hostile remote cursor record (typed, no pixels).
    Cursor(cursor::Fault),
    Wire(fr_wire::WireError),
    /// An authenticated host record that no lane of this session claims, by
    /// its FRD0 kind: a protocol fault, named instead of a bare transport
    /// handler refusal.
    UnclaimedRecord(u16),
    Application,
    RequestAlreadyStarted,
    Closed,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

/// A native completion, never a promise of visibility or scanout. The platform
/// may call `ControlledViewer::visible` only after its own qualified evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Presentation {
    pub frame: FrameId,
    pub stage: PresentationStage,
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Statistics {
    pub decoded: u64,
    pub compositor_submissions: u64,
    pub repair_requests: u64,
    pub network_turns: u64,
    /// Completed recovery handshakes, not visibility or renewed control grants.
    pub recovered_streams: u64,
    /// Presented source-age upper bounds at admitted reports (age of information).
    pub presented_age: crate::media::presented::AgeHistogram,
    /// Fully validated host advisory records; not delivered frames or evidence
    /// of transport quality. Includes obsolete records retired during recovery.
    pub host_quality_decisions_received: u64,
    /// Last host report for the most recently installed media view, retained
    /// after closure as historical diagnostics. Recovery clears this snapshot;
    /// no report means unknown. Neither bitrate field measures delivered bytes.
    pub last_host_quality_decision: Option<fr_wire::quality_decision::Decision>,
    /// The current decoder's picture size once a picture was decoded: the
    /// display's native pixels or a scaled picture (`scaled-picture`).
    pub picture: Option<(u32, u32)>,
}
impl Statistics {
    fn presented(&mut self, stage: PresentationStage) {
        self.decoded = self.decoded.saturating_add(1);
        if stage == PresentationStage::SubmittedToCompositor {
            self.compositor_submissions = self.compositor_submissions.saturating_add(1);
        }
    }
}
/// A native final consumer's projection of the original observation. It may
/// shorten or stop that lifetime, never renew it or create replacement authority.
pub trait NativeObservationFence: Send + Sync {
    /// Sample the native clock BEFORE calling `original`, then project only the
    /// returned remaining duration. The callback borrows the original lifetime
    /// for this call only; it must not be stored. Preserve an earlier projection
    /// for an unchanged deadline, reject clock failure/rollback, and never revive
    /// an expired projection. Return false to terminally stop the original.
    fn publish(&self, original: &dyn Fn() -> Option<(u64, u64)>) -> bool;
    /// Nonblocking terminal stop. Must not acquire native/session locks or
    /// reenter the session: this also runs synchronously from Cx cancellation.
    fn stop(&self);
}

/// Independently usable terminal stop; it cannot replace observation or acquire
/// input. A native decoder never owns or blocks this handle.
#[derive(Clone)]
pub struct StreamingViewerControl {
    cx: Cx,
    observation: std::sync::Arc<super::observation::ObservationLifetime>,
    input: Option<ViewerControl>,
}
impl StreamingViewerControl {
    pub(super) fn observing(
        cx: Cx,
        observation: std::sync::Arc<super::observation::ObservationLifetime>,
    ) -> Self {
        Self {
            cx,
            observation,
            input: None,
        }
    }
    /// Terminal cancellation of the ORIGINAL session, including a handle retained
    /// before decoder startup or input promotion. This never grants authority.
    pub fn is_stopped(&self) -> bool {
        self.observation_bounds().is_none()
    }

    /// Sample the original observation clock and its confirmed exclusive bound.
    /// This is only a conservative projection input for a native final consumer;
    /// it cannot extend, replace or renew the original observation.
    pub fn observation_bounds(&self) -> Option<(u64, u64)> {
        if self.cx.is_cancel_requested()
            || self.input.as_ref().is_some_and(ViewerControl::is_stopped)
        {
            self.observation.stop();
            return None;
        }
        self.observation.bounds().ok()
    }

    /// Bind one native projection and terminal stop to this original lifetime.
    /// Every confirmed bound update is propagated in a conservative order;
    /// direct original-Cx cancellation also invokes its nonblocking stop.
    /// A second binding is refused and cannot replace the original projection.
    pub fn bind_observation_fence(
        &self,
        fence: std::sync::Arc<dyn NativeObservationFence>,
    ) -> bool {
        self.observation.bind_fence(fence)
    }
    pub fn stop(&self) {
        if let Some(input) = &self.input {
            input.stop();
        }
        self.observation.stop();
        self.cx.cancel_fast(CancelKind::User);
    }
}

#[allow(clippy::large_enum_variant)]
enum Peer {
    Observe {
        session: ViewerSession,
        media: NegotiatedMedia,
    },
    Control(Box<ControlledViewer>),
    Viewing {
        session: ViewerSession,
        media: NegotiatedMedia,
        viewing: Box<ViewingControl>,
    },
    Acquiring {
        session: ViewerSession,
        media: NegotiatedMedia,
        request: Box<PendingControl>,
    },
    Closed,
}
impl Peer {
    async fn reconcile_acknowledgements(&mut self) -> Result<(), Error> {
        match self {
            Self::Control(viewer) => viewer
                .reconcile_acknowledgements()
                .await
                .map_err(Error::Control),
            Self::Acquiring {
                session, request, ..
            } => request.reconcile_acknowledgements(session).await,
            Self::Observe { session, .. } | Self::Viewing { session, .. } => session
                .reconcile_acknowledgements(|| true)
                .await
                .map_err(Error::Session),
            Self::Closed => Err(Error::Closed),
        }
    }
    fn prepare_decode(&mut self, receiver: &ReceivePipeline) -> Result<bool, Error> {
        match self {
            Self::Acquiring {
                session, request, ..
            } => request.prepare(session, receiver),
            Self::Viewing {
                session, viewing, ..
            } => viewing.prepare(session, receiver),
            Self::Closed => Err(Error::Closed),
            _ => Ok(true),
        }
    }
    fn presented_sample(&mut self, receiver: &ReceivePipeline) -> Result<ViewSample, Error> {
        match self {
            Self::Acquiring {
                session, request, ..
            } => {
                request.prepare(session, receiver)?;
                request.presented_sample()
            }
            Self::Viewing {
                session, viewing, ..
            } => {
                viewing.prepare(session, receiver)?;
                viewing.sample()
            }
            Self::Control(viewer) => viewer.presented_sample().map_err(Error::Control),
            Self::Observe { .. } => Ok(ViewSample::Pending),
            Self::Closed => Err(Error::Closed),
        }
    }
    fn decoded(&mut self, receipt: media::PresentationReceipt) -> Result<(), Error> {
        match self {
            Self::Control(viewer) => viewer
                .decoded(
                    receipt.decoded,
                    receipt.stage == PresentationStage::SubmittedToCompositor,
                )
                .map_err(Error::Control),
            Self::Acquiring { request, .. } => request.decoded(receipt),
            Self::Viewing { viewing, .. } => viewing.decoded(receipt),
            Self::Observe { .. } => Ok(()),
            Self::Closed => Err(Error::Closed),
        }
    }
    fn parts(&mut self) -> Result<(&mut ViewerSession, &NegotiatedMedia), Error> {
        match self {
            Self::Observe { session, media }
            | Self::Acquiring { session, media, .. }
            | Self::Viewing { session, media, .. } => {
                session.check().map_err(Error::Session)?;
                media.check(&session.transport).map_err(Error::Routes)?;
                Ok((session, media))
            }
            Self::Control(v) => v.streaming_parts().map_err(Error::Control),
            Self::Closed => Err(Error::Closed),
        }
    }
    /// A real failed receiver may retain its native job while the host retires
    /// the old routes. Keep only that original dispatch scope; ordinary `parts()`
    /// still requires live media outside this explicit recovery transition.
    fn retiring_parts(&mut self) -> Result<(&mut ViewerSession, &NegotiatedMedia), Error> {
        match self {
            Self::Observe { session, media } | Self::Viewing { session, media, .. } => {
                session.check().map_err(Error::Session)?;
                media
                    .retiring_viewer_routes(&session.transport)
                    .map_err(Error::Routes)?;
                Ok((session, media))
            }
            Self::Control(v) => v.streaming_parts().map_err(Error::Control),
            Self::Acquiring { .. } | Self::Closed => Err(Error::Closed),
        }
    }
    /// Parent-only service during a failed observation. Retired media cannot
    /// suppress original renewal, clocks or advisory reply cleanup.
    fn parent(&mut self) -> Result<&mut ViewerSession, Error> {
        match self {
            Self::Observe { session, .. } | Self::Viewing { session, .. } => {
                session.check().map_err(Error::Session)?;
                Ok(session)
            }
            Self::Control(v) => {
                let session = v.session_mut();
                session.check().map_err(Error::Session)?;
                Ok(session)
            }
            _ => self.parts().map(|(session, _)| session),
        }
    }
    fn controlled(&mut self) -> Option<&mut ControlledViewer> {
        match self {
            Self::Control(v) => Some(v.as_mut()),
            Self::Observe { .. } | Self::Acquiring { .. } | Self::Viewing { .. } | Self::Closed => {
                None
            }
        }
    }
    fn close(&mut self) {
        match self {
            Self::Control(v) => v.close(),
            Self::Observe { session, .. }
            | Self::Acquiring { session, .. }
            | Self::Viewing { session, .. } => session.close(),
            Self::Closed => {}
        }
    }
    async fn drive(
        &mut self,
        wait: Duration,
        result: &mut impl FnMut(ResultEvent),
        other: impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
    ) -> Result<(), Error> {
        match self {
            Self::Observe { session, .. } => {
                session.drive(wait, other).await.map_err(Error::Session)
            }
            Self::Control(v) => v.drive(wait, result, other).await.map_err(Error::Control),
            Self::Viewing {
                session, viewing, ..
            } => viewing.drive(session, wait, other).await,
            Self::Acquiring {
                session,
                media,
                request,
            } => request.drive(session, media, wait, other).await,
            Self::Closed => Err(Error::Closed),
        }
    }
}

/// One actual startup's persistent decoder, receiver and original QUIC session.
/// Encoded memory remains charged across native awaits. No decoder thread, task
/// or additional queue is spawned, and UI callbacks remain bounded/nonblocking.
pub struct StreamingViewer {
    clipboard: Option<crate::native_clipboard::Application>,
    /// `--send`: this attempt's explicit selection for the drop lane.
    files: Option<files::Lane>,
    peer: Peer,
    presenter: Presenter,
    receiver: ReceivePipeline,
    repair: Repair,
    recovery: Option<Box<recovery_control::Receiver>>,
    feedback: Option<ViewerFeedback>,
    quality: Option<quality::ViewerQuality>,
    presentation: Option<ViewerPresentation>,
    /// Present only when the host selected `remote-cursor`.
    cursor: Option<cursor::ViewerCursor>,
    /// Present only when this observer selected audio-down and it attached.
    audio: Option<audio::ViewerAudio>,
    control: StreamingViewerControl,
    statistics: Statistics,
    served: bool,
    initial_snapshot_requested: bool,
    snapshot_stamp: Option<fr_media::worker::presentation_snapshot::Stamp>,
    snapshots: Option<(
        fr_client::robot::snapshot::Channel,
        fr_client::robot::snapshot::Handle,
    )>,
    initial: Option<media::PresentationReceipt>,
    disconnect_outcome: Option<quic::CloseOutcome>,
}
impl ViewerSession {
    /// Retain the actual first native completion for a subsequent control request.
    /// No decode, visibility, mapping or grant is synthesized by this handoff.
    /// The token keeps its receiver identity and original presentation deadline.
    pub fn into_streaming_presented(
        self,
        media: NegotiatedMedia,
        startup: decoder_startup::Viewer,
        initial: media::PresentationReceipt,
    ) -> Result<StreamingViewer, Error> {
        let mut viewer = self.into_streaming(media, startup)?;
        if let Some(recovery) = &mut viewer.recovery {
            recovery
                .observe_decoded(&initial.decoded)
                .map_err(Error::Recovery)?;
        }
        viewer.note_snapshot(initial.frame, initial.stage)?;
        viewer.initial = Some(initial);
        Ok(viewer)
    }
    pub fn into_streaming(
        self,
        media: NegotiatedMedia,
        startup: decoder_startup::Viewer,
    ) -> Result<StreamingViewer, Error> {
        let (presenter, receiver) = startup
            .finish_stream(&self.transport, &media)
            .map_err(Error::Startup)?;
        StreamingViewer::new(
            Peer::Observe {
                session: self,
                media,
            },
            presenter,
            receiver,
        )
    }
}
impl ControlledViewer {
    /// Input must already be granted and joined to THIS startup's receiver.
    /// There is no synthetic initial decoded/visible frame or implicit grant.
    pub fn into_streaming(
        self,
        presenter: Presenter,
        receiver: ReceivePipeline,
    ) -> Result<StreamingViewer, Error> {
        StreamingViewer::new(Peer::Control(Box::new(self)), presenter, receiver)
    }
}
impl StreamingViewer {
    #[cfg(test)]
    pub(in crate::session_startup) fn from_test_parts(
        session: ViewerSession,
        media: NegotiatedMedia,
        presenter: Presenter,
        receiver: ReceivePipeline,
        initial: media::PresentationReceipt,
    ) -> Self {
        let mut viewer = Self::new(Peer::Observe { session, media }, presenter, receiver).unwrap();
        if let Some(recovery) = &mut viewer.recovery {
            recovery.observe_decoded(&initial.decoded).unwrap();
        }
        viewer.note_snapshot(initial.frame, initial.stage).unwrap();
        viewer.initial = Some(initial);
        viewer
    }

    fn new(
        mut peer: Peer,
        mut presenter: Presenter,
        mut receiver: ReceivePipeline,
    ) -> Result<Self, Error> {
        let (session, media) = match peer.parts() {
            Ok(parts) => parts,
            Err(error) => {
                peer.close();
                receiver.close();
                presenter.abort();
                return Err(error);
            }
        };
        let cx = session.cx.clone();
        let observation = session.observation_lifetime.clone();
        if let Err(error) = presenter.check_stream(&session.transport, media, &receiver) {
            peer.close();
            receiver.close();
            presenter.abort();
            return Err(Error::Media(error));
        }
        if let Some(v) = peer.controlled()
            && let Err(error) = v.check_stream_receiver(&receiver)
        {
            peer.close();
            receiver.close();
            presenter.abort();
            return Err(Error::Control(error));
        }
        let setup = (|| {
            let (session, media) = peer.parts()?;
            let setup = Setup::selected(
                &session.opened.selection,
                session.opened.binding,
                media.binding(),
            )
            .map_err(Error::Feedback)?;
            let feedback = setup
                .map(|s| {
                    ViewerFeedback::new(
                        &s,
                        Route::Stream(session.routes.inbound),
                        Route::Stream(session.routes.outbound),
                    )
                })
                .transpose()
                .map_err(Error::Feedback)?;
            let presentation = ViewerPresentation::attach(
                &session.opened.selection,
                session.opened.binding,
                media.binding(),
                &session.transport,
                session.routes.outbound,
                now(&cx).map_err(Error::Session)?,
            )
            .map_err(Error::PresentedState)?;
            let recovery = recovery::attach(session, media, &receiver)?;
            let cursor = cursor::ViewerCursor::attach(media, &session.transport)?;
            let audio = audio::ViewerAudio::attach(media, &session.transport)?;
            let mut quality = quality::ViewerQuality::attach(
                &session.opened.selection,
                session.opened.binding,
                media.binding(),
                session.routes.inbound,
            )
            .map_err(Error::Quality)?;
            if let Some(quality) = &mut quality {
                quality.set_lifetime(receiver.receiver_lifetime());
            }
            Ok((feedback, presentation, recovery, cursor, audio, quality))
        })();
        let (feedback, presentation, recovery, cursor, audio, quality) = match setup {
            Ok(owners) => owners,
            Err(error) => {
                peer.close();
                receiver.close();
                presenter.abort();
                return Err(error);
            }
        };
        let input = peer.controlled().map(|v| v.control());
        Ok(Self {
            clipboard: None,
            files: None,
            peer,
            presenter,
            receiver,
            repair: Repair::default(),
            recovery: recovery.map(Box::new),
            feedback,
            quality,
            presentation,
            cursor,
            audio,
            control: StreamingViewerControl {
                cx,
                observation,
                input,
            },
            statistics: Statistics::default(),
            served: false,
            initial_snapshot_requested: false,
            snapshot_stamp: None,
            snapshots: None,
            initial: None,
            disconnect_outcome: None,
        })
    }
    /// Install the native client's local output for an ATTACHED audio-down
    /// lane, once, before serving. `Err(())`: audio was not selected/attached
    /// (typed absence) or an output is already installed.
    pub(crate) fn configure_audio(
        &mut self,
        output: Box<dyn audio::AudioOutput>,
    ) -> Result<(), audio::Unavailable> {
        if self.served {
            return Err(audio::Unavailable::AlreadyConfigured);
        }
        self.audio
            .as_mut()
            .ok_or(audio::Unavailable::NotSelected)?
            .configure(output)
    }
    /// What this session's negotiated selection lets a controller ask for;
    /// the host never clamps a request, so the controller meets it first.
    pub(crate) fn requestable(&mut self) -> Result<fr_core::input_submission::Capabilities, Error> {
        let (session, _) = self.peer.parts()?;
        session.check().map_err(Error::Session)?;
        Ok(fr_wire::control::requestable(
            &session.opened.selection.capabilities,
        ))
    }
    pub(crate) fn audio_statistics(&self) -> Option<audio::AudioStatistics> {
        self.audio.as_ref().map(audio::ViewerAudio::statistics)
    }
    pub(crate) fn configure_clipboard(
        &mut self,
        config: crate::native_clipboard::Configuration,
    ) -> Result<crate::native_clipboard::Control, crate::clipboard_quic::Error> {
        use crate::clipboard_quic::Error as E;
        if self.served || self.clipboard.is_some() {
            return Err(E::AlreadyAttached);
        }
        let (session, _) = self.peer.parts().map_err(|_| E::Closed)?;
        session.check().map_err(|_| E::Closed)?;
        crate::session_startup::clipboard::selected(&session.opened.selection)?;
        let app = crate::native_clipboard::Application::new(config);
        let control = app.control();
        self.clipboard = Some(app);
        Ok(control)
    }
    /// Consume one explicit source only when the reverse job was negotiated.
    /// The original controller must still accept the host's matching job ID.
    pub(crate) fn configure_folder_upload(
        &mut self,
        selection: &crate::native_files::UploadSelection,
    ) -> Result<crate::native_files::SendControl, crate::native_files::Absence> {
        use crate::native_files::Absence;
        if self.served
            || self
                .files
                .as_ref()
                .is_some_and(|lane| lane.has_send() || lane.has_receive_job())
        {
            return Err(Absence::Unavailable);
        }
        let (session, _) = self.peer.parts().map_err(|_| Absence::Unavailable)?;
        session.check().map_err(|_| Absence::Unavailable)?;
        super::super::native_control::files_lane(&session.opened.selection)?;
        let mode = selection.sync_job_mode().ok_or(Absence::Unavailable)?;
        if !mode.upload_selected(&session.opened.selection) {
            return Err(Absence::NotNegotiated);
        }
        if self.files.as_ref().is_some_and(files::Lane::has_receive)
            && !fr_wire::files::duplex_selected(&session.opened.selection)
        {
            return Err(Absence::NotNegotiated);
        }
        let source = selection.take()?;
        let control = crate::native_files::SendControl::new();
        self.files
            .get_or_insert_with(files::Lane::default)
            .add_folder_upload(source, control.clone())?;
        Ok(control)
    }
    /// Hand ONE attempt's explicit selection to the controller's drop lane,
    /// once, before service. Typed absence unless this session selected the
    /// lane (host `--files`). Nothing opens or reads now: the
    /// expectation is set on the first controlled turn and the batch starts
    /// only on the established lane.
    pub(crate) fn configure_file_send(
        &mut self,
        request: crate::native_files::SendRequest,
    ) -> Result<crate::native_files::SendControl, crate::native_files::Absence> {
        self.configure_file_source(Some(request))
    }
    fn configure_file_source(
        &mut self,
        request: Option<crate::native_files::SendRequest>,
    ) -> Result<crate::native_files::SendControl, crate::native_files::Absence> {
        use crate::native_files::Absence;
        if self.served || self.files.as_ref().is_some_and(files::Lane::has_send) {
            return Err(Absence::Unavailable);
        }
        let (session, _) = self.peer.parts().map_err(|_| Absence::Unavailable)?;
        session.check().map_err(|_| Absence::Unavailable)?;
        super::super::native_control::files_lane(&session.opened.selection)?;
        if self.files.as_ref().is_some_and(files::Lane::has_receive)
            && !fr_wire::files::duplex_selected(&session.opened.selection)
        {
            return Err(Absence::NotNegotiated);
        }
        let control = crate::native_files::SendControl::new();
        let lane = self.files.get_or_insert_with(files::Lane::default);
        match request {
            Some(request) => lane.add_send(request, control.clone())?,
            None => lane.add_deferred_send(control.clone())?,
        }
        Ok(control)
    }
    pub(crate) fn configure_file_send_with_intake(
        &mut self,
        request: crate::native_files::SendRequest,
    ) -> Result<
        (
            crate::native_files::SendControl,
            crate::native_files::SendIntake,
        ),
        crate::native_files::Absence,
    > {
        let policy = request.policy;
        let control = self.configure_file_send(request)?;
        self.attach_file_intake(control, policy)
    }
    /// Explicitly enable an upload lane without selecting a source. Only a
    /// later local selection can start the original, authorized ATP sender.
    pub(crate) fn configure_file_drop(
        &mut self,
    ) -> Result<
        (
            crate::native_files::SendControl,
            crate::native_files::SendIntake,
        ),
        crate::native_files::Absence,
    > {
        let policy = fr_files::sender::Policy::default();
        let control = self.configure_file_source(None)?;
        self.attach_file_intake(control, policy)
    }
    fn attach_file_intake(
        &mut self,
        control: crate::native_files::SendControl,
        policy: fr_files::sender::Policy,
    ) -> Result<
        (
            crate::native_files::SendControl,
            crate::native_files::SendIntake,
        ),
        crate::native_files::Absence,
    > {
        let (session, _) = self
            .peer
            .parts()
            .map_err(|_| crate::native_files::Absence::Unavailable)?;
        let intake = crate::native_files::SendIntake::new(session.cx.clone(), policy);
        self.files
            .as_mut()
            .expect("configured original upload")
            .set_intake(intake.clone());
        Ok((control, intake))
    }
    /// Register one explicitly approved local destination before serving.
    /// The host can address only this pinned directory, on this original
    /// controller, after the direction-specific Files attachment completes.
    pub(crate) fn request_receive_files(
        &mut self,
        request: crate::native_files::ReceiveRequest,
    ) -> Result<crate::native_files::ReceiveControl, crate::native_files::Absence> {
        use crate::native_files::Absence;
        if self.served
            || self.files.as_ref().is_some_and(|lane| {
                lane.has_receive() || (request.sync_job_id().is_some() && lane.has_folder_upload())
            })
        {
            return Err(Absence::Unavailable);
        }
        let (session, _) = self.peer.parts().map_err(|_| Absence::Unavailable)?;
        session.check().map_err(|_| Absence::Unavailable)?;
        super::super::native_control::file_download_lane(&session.opened.selection)?;
        if request
            .sync_job
            .is_some_and(|(_, mode)| !mode.download_selected(&session.opened.selection))
        {
            return Err(Absence::NotNegotiated);
        }
        if self.files.as_ref().is_some_and(files::Lane::has_send)
            && !fr_wire::files::duplex_selected(&session.opened.selection)
        {
            return Err(Absence::NotNegotiated);
        }
        let control = crate::native_files::ReceiveControl::new();
        self.files
            .get_or_insert_with(files::Lane::default)
            .add_receive(request, control.clone())?;
        Ok(control)
    }
    pub(crate) async fn reap_clipboard(
        &mut self,
        cx: &Cx,
        deadline: Deadline,
    ) -> Result<crate::native_clipboard::Cleanup, crate::clipboard_quic::Error> {
        let Some(app) = &mut self.clipboard else {
            return Ok(crate::native_clipboard::Cleanup::NotStarted);
        };
        let result = app.reap(cx, deadline).await;
        if let Some(viewer) = self.peer.controlled() {
            app.collect_received(viewer)?;
        }
        result
    }
    pub(crate) fn collect_clipboard(&mut self) -> Result<(), crate::clipboard_quic::Error> {
        if let Some(app) = &mut self.clipboard
            && let Some(viewer) = self.peer.controlled()
        {
            app.collect_received(viewer)?;
        }
        Ok(())
    }
    pub fn control(&self) -> StreamingViewerControl {
        self.control.clone()
    }
    /// Actual original file results remain readable after service/connection
    /// closure. Reading a receipt never retries an uncertain publication.
    pub fn file_result(&mut self) -> Option<fr_files::sender::Receipt> {
        self.peer
            .controlled()
            .and_then(|viewer| viewer.file_result())
    }
    pub fn take_file_result(&mut self) -> Option<fr_files::sender::Receipt> {
        self.peer
            .controlled()
            .and_then(ControlledViewer::take_file_result)
    }
    /// Preserve every started file's receipt when a batch outlives the serving
    /// future. Reading or collecting these results never requires fresh authority.
    pub fn file_batch_report(&mut self) -> Option<fr_files::sender::batch::Report> {
        self.peer
            .controlled()
            .and_then(|viewer| viewer.file_batch_report())
    }
    pub fn take_file_batch_report(&mut self) -> Option<fr_files::sender::batch::Report> {
        self.peer
            .controlled()
            .and_then(ControlledViewer::take_file_batch_report)
    }
    /// Fence the parent at CALL time, then collect the original file source.
    /// Success proves either that no source remains or that its thread was
    /// joined. Expired/cancelled/abandoned waits keep its owner and receipt here.
    pub fn reap_files<'a>(
        &'a mut self,
        cleanup: &'a Cx,
        deadline: Deadline,
    ) -> impl Future<Output = Result<(), fr_files::sender::Error>> + 'a {
        self.close();
        async move {
            let Some(viewer) = self.peer.controlled() else {
                if let Some(lane) = &mut self.files {
                    lane.without_control();
                }
                return Ok(());
            };
            let result = viewer.reap_files(cleanup, deadline).await;
            // The final ordered receipts, now that the source was joined.
            if let Some(lane) = &self.files {
                lane.observe(viewer);
            }
            result
        }
    }
    /// Fence before a nonblocking collection of the original disk owners.
    /// Useful after a bounded reap expired: only already-finished workers are
    /// joined, with their original receipts retained. This grants no authority
    /// or new deadline, and cannot turn the earlier timeout into success.
    pub fn collect_files(&mut self) -> Option<Result<(), fr_files::sender::Error>> {
        self.close();
        let Some(viewer) = self.peer.controlled() else {
            if let Some(lane) = &mut self.files {
                lane.without_control();
            }
            return Some(Ok(()));
        };
        let result = viewer.try_finish_file_cleanup();
        if let Some(lane) = &self.files {
            lane.observe(viewer);
        }
        result
    }
    pub fn worker_id(&self) -> Option<u32> {
        self.presenter.worker_id()
    }
    pub fn statistics(&self) -> Statistics {
        Statistics {
            presented_age: self
                .presentation
                .as_ref()
                .map(|p| p.ages)
                .unwrap_or_default(),
            host_quality_decisions_received: self.quality.as_ref().map_or(0, |q| q.received),
            last_host_quality_decision: self
                .quality
                .as_ref()
                .and_then(quality::ViewerQuality::last),
            picture: (self.statistics.decoded > 0).then(|| self.presenter.picture()),
            ..self.statistics
        }
    }
    /// The host's latest reported operating point for this still-running media
    /// view. This is advisory, not measured FPS, current freshness or permission
    /// to submit input. Absent negotiation, recovery and closure return None.
    pub fn current_quality_decision(&self) -> Option<fr_wire::quality_decision::Decision> {
        if self.control.is_stopped()
            || self.receiver.state() != fr_media::delivery::ReceiveState::Streaming
        {
            return None;
        }
        self.quality
            .as_ref()
            .and_then(quality::ViewerQuality::current)
    }
    /// A detached read-only status view, fenced by the original session and
    /// receiver lifetime. It performs no I/O and cannot keep the viewer alive.
    pub fn quality_handle(&self) -> Option<QualityHandle> {
        self.quality
            .as_ref()
            .map(|quality| quality.handle(self.control()))
    }
    /// Actually admitted advisory reports; these are not display acknowledgements.
    pub fn receiver_feedback_reports(&self) -> u64 {
        self.feedback.as_ref().map_or(0, |f| f.sent)
    }
    /// Reports admitted to the original transport; not proof of host receipt or scanout.
    pub fn presentation_reports(&self) -> u64 {
        self.presentation.as_ref().map_or(0, |p| p.sent)
    }
    /// A request admitted to transport is not a healed decoder or a new grant.
    /// The original failure deadline remains active until session replacement.
    pub fn recovery_state(&self) -> Option<recovery_control::State> {
        self.recovery
            .as_deref()
            .map(recovery_control::Receiver::state)
    }
    pub fn budget_usage(&self) -> BudgetUsage {
        self.receiver.budget_usage()
    }
    pub fn close(&mut self) {
        // Fence before codec cancellation or memory retirement.
        self.control.stop();
        if let Some(files) = &self.files {
            files.close_intake();
        }
        self.peer.close();
        self.close_media();
    }
    /// Reaping is a separate observed OS result, not implied by cancellation.
    pub async fn reap_media(
        &mut self,
        cleanup: &Cx,
        deadline: Deadline,
    ) -> Result<asupersync::process::ExitStatus, media::Error> {
        self.close();
        self.presenter.reap(cleanup, deadline).await
    }
    /// Reap the same native input producer after service exits, without exposing
    /// a second mutable control owner or waiting on a native thread.
    pub fn input_capture_cleanup(&mut self) -> super::controlled::events::CaptureCleanup {
        self.peer.controlled().map_or(
            super::controlled::events::CaptureCleanup::NotStarted,
            super::controlled::ControlledViewer::input_capture_cleanup,
        )
    }
    /// Fence at call time and retain the original native input owner until its
    /// nonblocking cleanup observation completes or the absolute budget expires.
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
        self.close();
        async move {
            match self.peer.controlled() {
                Some(viewer) => viewer.reap_input_capture(cleanup, deadline).await,
                None => Ok(super::controlled::events::CaptureCleanup::NotStarted),
            }
        }
    }
    /// Retain authentic input results after closure without replaying effects.
    pub fn last_result(&mut self) -> Option<ResultEvent> {
        self.peer.controlled().and_then(|v| v.last_result())
    }
    /// Run until stop, expiry or failure. Between bounded network turns `ui`
    /// receives optional native completion metadata and the existing input owner.
    /// It can submit actions or confirm independently observed visibility. It
    /// MUST NOT wait for platform IO. `other` handles non-media application lanes.
    /// Even dropping an unpolled future is a terminal cancellation, and fences
    /// authority before any in-flight foreign operation is abandoned.
    pub fn serve<'a>(
        &'a mut self,
        mut ui: impl FnMut(Option<&mut ControlledViewer>, Option<Presentation>) -> Result<(), ()> + 'a,
        mut result: impl FnMut(ResultEvent) + 'a,
        mut other: impl FnMut(Route, &[u8]) -> Result<Disposition, ()> + 'a,
    ) -> impl Future<Output = Result<(), Error>> + 'a {
        let fence = self.control.clone();
        let operation = Operation { viewer: self };
        Guarded {
            fence,
            inner: Box::pin(async move {
                let operation = operation;
                operation
                    .viewer
                    .serve_inner(
                        &mut |state, event| ui(state.controlled(), event),
                        &mut result,
                        &mut other,
                    )
                    .await
            }),
        }
    }
    /// The serving loop's future is about 16 KiB; box it once here so every
    /// caller awaits a pointer-sized future.
    async fn serve_inner(
        &mut self,
        ui: &mut impl FnMut(acquisition::Dispatch<'_>, Option<Presentation>) -> Result<(), ()>,
        result: &mut impl FnMut(ResultEvent),
        other: &mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
    ) -> Result<(), Error> {
        Box::pin(self.serve_loop(ui, result, other)).await
    }
    #[allow(clippy::too_many_lines)]
    async fn serve_loop(
        &mut self,
        ui: &mut impl FnMut(acquisition::Dispatch<'_>, Option<Presentation>) -> Result<(), ()>,
        result: &mut impl FnMut(ResultEvent),
        other: &mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
    ) -> Result<(), Error> {
        if self.served {
            return Err(Error::Closed);
        }
        self.served = true;
        if matches!(self.peer, Peer::Acquiring { .. } | Peer::Viewing { .. }) {
            let (session, _) = self.peer.parts()?;
            crate::native_clipboard::Application::decline_unconfigured(
                &mut self.clipboard,
                crate::session_startup::clipboard::selected(&session.opened.selection).is_ok(),
            );
        }
        let cx = &self.control.cx.clone();
        // Initial view preparation also queries the clock owner, whose
        // synchronous maintenance must see any ACK already in this socket.
        self.peer.reconcile_acknowledgements().await?;
        acquisition::notify(&mut self.peer, &self.receiver, &mut self.control, None, ui)?;
        loop {
            self.peer.reconcile_acknowledgements().await?;
            // Tick before selecting native work. A lost reference may expire
            // during silence, with no packet or decoder completion to wake it.
            let recovering = recovery::service(
                &mut self.peer,
                self.recovery.as_deref_mut(),
                &mut self.receiver,
                &mut self.repair,
                cx,
            )?;
            if recovering {
                self.clear_snapshot();
                if let Some(quality) = &mut self.quality {
                    quality.begin_recovery().map_err(Error::Quality)?;
                }
            }
            if recovering
                && recovery::enabled(&self.peer, self.recovery.as_deref())
                && self.recovery_state() == Some(recovery_control::State::Requested)
            {
                let event = self.resume_stream(ui, result, other).await?;
                self.note_snapshot(event.frame, event.stage)?;
                acquisition::notify(
                    &mut self.peer,
                    &self.receiver,
                    &mut self.control,
                    Some(event),
                    ui,
                )?;
                continue;
            }
            if !recovering {
                // Between decode jobs only: the presenter is not borrowed.
                self.apply_cursor(cx, result, other).await?;
                // Network service during a redraw may have fenced this chain.
                // Re-enter recovery before preparing another decode or view.
                if self.receiver.state() == fr_media::delivery::ReceiveState::NeedsRecovery {
                    continue;
                }
            }
            if !recovering {
                self.service_snapshot(cx, ui, result, other).await?;
                if self.receiver.state() == fr_media::delivery::ReceiveState::NeedsRecovery {
                    continue;
                }
            }
            let ready = !recovering && self.peer.prepare_decode(&self.receiver)?;
            let job = if ready {
                let admitted = recovery::admit(
                    &mut self.peer,
                    self.recovery.as_deref_mut(),
                    &mut self.receiver,
                    &mut self.repair,
                    cx,
                    |receiver| self.presenter.take_next(cx, receiver),
                );
                live_snapshot::retire_stale(
                    &self.receiver,
                    self.snapshots.as_ref().map(|(channel, _)| channel),
                );
                admitted?.flatten()
            } else {
                None
            };
            let Some(job) = job else {
                network(
                    &mut self.peer,
                    self.clipboard.as_mut(),
                    self.files.as_mut(),
                    &mut self.receiver,
                    self.snapshots.as_ref().map(|(channel, _)| channel),
                    &mut self.repair,
                    self.recovery.as_deref_mut(),
                    &mut self.statistics,
                    self.feedback.as_mut(),
                    self.quality.as_mut(),
                    self.presentation.as_mut(),
                    self.cursor.as_mut(),
                    self.audio.as_mut(),
                    cx,
                    result,
                    other,
                )
                .await?;
                acquisition::notify(&mut self.peer, &self.receiver, &mut self.control, None, ui)?;
                continue;
            };
            if let Some(f) = &mut self.feedback {
                f.begin(now(cx).map_err(Error::Session)?)
                    .map_err(Error::Feedback)?;
            }
            let job = {
                let drain_observation = recovery::enabled(&self.peer, self.recovery.as_deref());
                let mut decoding =
                    pin!(self.presenter.decode_stream_job(cx, job, drain_observation));
                loop {
                    let decoded = {
                        let turn = network(
                            &mut self.peer,
                            self.clipboard.as_mut(),
                            self.files.as_mut(),
                            &mut self.receiver,
                            self.snapshots.as_ref().map(|(channel, _)| channel),
                            &mut self.repair,
                            self.recovery.as_deref_mut(),
                            &mut self.statistics,
                            self.feedback.as_mut(),
                            self.quality.as_mut(),
                            self.presentation.as_mut(),
                            self.cursor.as_mut(),
                            self.audio.as_mut(),
                            cx,
                            result,
                            other,
                        );
                        native_turn::drive(decoding.as_mut(), turn, &self.control).await?
                    };
                    if let Some(job) = decoded {
                        break job;
                    }
                    acquisition::notify(
                        &mut self.peer,
                        &self.receiver,
                        &mut self.control,
                        None,
                        ui,
                    )?;
                }
            };
            let receipt = recovery::admit(
                &mut self.peer,
                self.recovery.as_deref_mut(),
                &mut self.receiver,
                &mut self.repair,
                cx,
                |receiver| job.complete(cx, receiver),
            );
            live_snapshot::retire_stale(
                &self.receiver,
                self.snapshots.as_ref().map(|(channel, _)| channel),
            );
            let receipt = receipt?;
            if let Some(f) = &mut self.feedback {
                f.complete(now(cx).map_err(Error::Session)?)
                    .map_err(Error::Feedback)?;
            }
            let Some(receipt) = receipt else {
                // Native borrowing ended, but this generation was fenced during
                // its network turn. No presentation, first-frame witness or input
                // authority may be manufactured from the obsolete completion.
                continue;
            };
            let stage = receipt.stage;
            let event = Presentation {
                frame: receipt.frame,
                stage,
            };
            if let Some(recovery) = &mut self.recovery {
                recovery
                    .observe_decoded(&receipt.decoded)
                    .map_err(Error::Recovery)?;
            }
            self.peer.decoded(receipt)?;
            self.statistics.presented(stage);
            self.note_snapshot(event.frame, stage)?;
            // Completion releases the original decode reservation only after native borrowing.
            acquisition::notify(
                &mut self.peer,
                &self.receiver,
                &mut self.control,
                Some(event),
                ui,
            )?;
        }
    }
}
impl Drop for StreamingViewer {
    fn drop(&mut self) {
        self.close();
    }
}
struct Operation<'a> {
    viewer: &'a mut StreamingViewer,
}
impl Drop for Operation<'_> {
    fn drop(&mut self) {
        self.viewer.close();
    }
}
struct Guarded<F> {
    fence: StreamingViewerControl,
    inner: Pin<Box<F>>,
}
impl<F: Future> Future for Guarded<F> {
    type Output = F::Output;
    fn poll(self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match this.inner.as_mut().poll(task) {
            Poll::Ready(v) => {
                this.fence.stop();
                Poll::Ready(v)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}
impl<F> Drop for Guarded<F> {
    fn drop(&mut self) {
        self.fence.stop();
    }
}

/// A host record no lane of this session claimed, named by its FRD0 kind.
fn unclaimed(bytes: &[u8]) -> Error {
    Error::UnclaimedRecord(
        bytes
            .get(6..8)
            .map_or(0, |k| u16::from_be_bytes([k[0], k[1]])),
    )
}
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn network(
    peer: &mut Peer,
    clipboard: Option<&mut crate::native_clipboard::Application>,
    files: Option<&mut files::Lane>,
    receiver: &mut ReceivePipeline,
    snapshot_channel: Option<&fr_client::robot::snapshot::Channel>,
    repair: &mut Repair,
    mut recovery: Option<&mut recovery_control::Receiver>,
    statistics: &mut Statistics,
    mut feedback: Option<&mut ViewerFeedback>,
    mut quality: Option<&mut quality::ViewerQuality>,
    mut presentation: Option<&mut ViewerPresentation>,
    mut cursor: Option<&mut cursor::ViewerCursor>,
    mut audio: Option<&mut audio::ViewerAudio>,
    cx: &Cx,
    result: &mut impl FnMut(ResultEvent),
    other: &mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
) -> Result<(), Error> {
    peer.reconcile_acknowledgements().await?;
    if let Some(app) = clipboard
        && let Some(viewer) = peer.controlled()
    {
        app.viewer(viewer).map_err(Error::Clipboard)?;
    }
    // Before this controller's drive: see `files` for why the order matters.
    if let Some(lane) = files
        && let Some(viewer) = peer.controlled()
    {
        lane.viewer(viewer);
    }
    let prepared = recovery::prepare(peer, recovery.as_deref_mut(), receiver, repair, cx);
    live_snapshot::retire_stale(receiver, snapshot_channel);
    prepared?;
    if repair_send::transmit(peer, receiver, repair, cx)? {
        statistics.repair_requests = statistics.repair_requests.saturating_add(1);
    }
    // The prepared repair may have expired during admission. Tick the ORIGINAL
    // receiver and suspend a control grant before any further network/native
    // work; negotiated recovery keeps the connection and original budget.
    let recovering = recovery::service(peer, recovery.as_deref_mut(), receiver, repair, cx);
    live_snapshot::retire_stale(receiver, snapshot_channel);
    let recovering = recovering?;
    if recovering && let Some(quality) = &mut quality {
        quality.begin_recovery().map_err(Error::Quality)?;
    }
    // Promotion retains the original reporter's admitted prefix. Bind it
    // before feedback can arrive; preparation/backpressure advances nothing.
    if let Some(viewer) = peer
        .controlled()
        .filter(|viewer| viewer.readiness_feedback())
    {
        let reporter = presentation
            .as_deref_mut()
            .ok_or(Error::PresentedState(presented::Error::Binding))?;
        viewer
            .bind_readiness_reporter(reporter.admitted_cursor())
            .map_err(Error::Control)?;
    }
    let (session, media) = if recovering {
        peer.retiring_parts()?
    } else {
        peer.parts()?
    };
    let refused = std::cell::Cell::new(None);
    let retiring = recovering
        .then(|| continuation::Dispatch::retiring(session, media, &refused))
        .transpose()?;
    let routes = (!recovering)
        .then(|| {
            media
                .viewer_routes(&session.transport)
                .map_err(Error::Routes)
        })
        .transpose()?;
    if !recovering && let Some(cursor) = cursor.as_deref_mut() {
        cursor.refresh(media, &session.transport)?;
    }
    if let Some(audio) = audio.as_deref_mut() {
        // Bounded local output progress and its one acknowledgement/stop.
        let current = now(cx).map_err(Error::Session)?;
        audio.service(&mut session.transport, cx, current, &mut || {
            cx.checkpoint().is_ok()
        })?;
    }
    let allow_recovery = recovery::enabled(peer, recovery.as_deref());
    let mut failure = None;
    let driven = peer
        .drive(Duration::from_millis(5), result, |route, bytes| {
            if quality::is_quality(bytes) {
                let quality = quality.as_mut().ok_or_else(|| {
                    failure = Some(Error::Quality(QualityFault::NotSelected));
                })?;
                quality.receive(route, bytes).map_err(|error| {
                    failure = Some(Error::Quality(error));
                })
            } else if let Some(audio) = audio.as_deref_mut().filter(|a| a.owns(route, bytes)) {
                // Audio is never media progress, decode or freshness evidence;
                // its datagrams are always consumed (dropped when not active).
                audio.receive(route, bytes, &mut || cx.checkpoint().is_ok());
                Ok(Disposition::Consumed)
            } else if let Some(retiring) = &retiring {
                // A request can be sent and answered by resets inside THIS
                // drive, before the outer loop can enter resume_stream. Drain
                // only exact old routes and queries; hold next queries and
                // attachment offers for their replacement owners.
                retiring.receive(route, bytes, &mut |route, bytes| {
                    other(route, bytes).map_err(|()| {
                        failure = Some(unclaimed(bytes));
                    })
                })
            } else if feedback::is_feedback(bytes) {
                let current = now(cx).map_err(|e| {
                    failure = Some(Error::Session(e));
                })?;
                let f = feedback.as_mut().ok_or_else(|| {
                    failure = Some(Error::Feedback(feedback::Error::Binding));
                })?;
                f.receive(route, bytes, receiver, current).map_err(|e| {
                    failure = Some(Error::Feedback(e));
                })?;
                Ok(Disposition::Consumed)
            } else if let Some(cursor) = cursor.as_deref_mut().filter(|c| c.owns(route, bytes)) {
                // Before the media pipeline: cursor records are never progress,
                // fragments or freshness evidence.
                cursor.receive(route, bytes).map_err(|e| {
                    failure = Some(Error::Cursor(e));
                })?;
                Ok(Disposition::Consumed)
            } else if let Some((_, channel)) = routes
                .as_ref()
                .and_then(|routes| routes.iter().find(|(r, _)| *r == route))
            {
                let current = now(cx).map_err(|e| {
                    failure = Some(Error::Session(e));
                })?;
                let outcome = recovery::receive(receiver, *channel, bytes, current, allow_recovery);
                live_snapshot::retire_stale(receiver, snapshot_channel);
                outcome.map_err(|error| {
                    failure = Some(Error::Delivery(error));
                })?;
                Ok(Disposition::Consumed)
            } else {
                other(route, bytes).map_err(|()| {
                    failure = Some(unclaimed(bytes));
                })
            }
        })
        .await;
    if let Some(error) = failure.or(refused.take()) {
        return Err(error);
    }
    driven?;
    let recovering = recovery::service(peer, recovery, receiver, repair, cx);
    live_snapshot::retire_stale(receiver, snapshot_channel);
    let recovering = recovering?;
    if recovering && let Some(quality) = &mut quality {
        quality.begin_recovery().map_err(Error::Quality)?;
    }
    // Source evidence is serviced independently of codec progress and before
    // advisory telemetry. No report can be derived from decode completion alone.
    if let Some(presentation) = presentation {
        let sample = if recovering {
            // A failure report cannot turn old pixels into a fresh view.
            ViewSample::Pending
        } else {
            peer.presented_sample(receiver)?
        };
        if peer
            .controlled()
            .is_some_and(|viewer| viewer.needs_loss_report())
        {
            presentation
                .force_unavailable(now(cx).map_err(Error::Session)?)
                .map_err(Error::PresentedState)?;
        }
        let session = peer.parent()?;
        let receipt = presentation
            .service_reported(
                &mut session.transport,
                cx,
                sample,
                now(cx).map_err(Error::Session)?,
            )
            .map_err(Error::PresentedState)?;
        if let Some(receipt) = receipt
            && let Some(viewer) = peer
                .controlled()
                .filter(|viewer| viewer.readiness_feedback())
        {
            viewer.report_admitted(receipt).map_err(Error::Control)?;
        }
    }
    // The session's renewal, repair and input services get their turn first.
    // The old responder may retain one previously prepared reply while native
    // work drains. It cannot answer for the failed chain or the replacement;
    // resume_stream drops it only after that borrowed work has drained.
    if !recovering && let Some(feedback) = feedback {
        let session = peer.parent()?;
        feedback
            .service(&mut session.transport, cx, now(cx).map_err(Error::Session)?)
            .map_err(Error::Feedback)?;
    }
    statistics.network_turns = statistics.network_turns.saturating_add(1);
    Ok(())
}

#[cfg(test)]
mod tests;
