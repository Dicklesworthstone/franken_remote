//! Same-session recovery: old media is fenced, but parent renewal never stops.
//! One bounded configuration record and the ORIGINAL native decoder/receiver
//! cross the attachment and acknowledgement handoffs. No controller is promoted:
//! a control grant stays suspended until the recovered view's evidence and a
//! new ticket resume it (plan 11.3, 12.3).
use super::{
    Error, Presentation, Presenter, ViewerSession, acquisition, decoder_startup, feedback,
    interactive::ViewingControl, now, recovery_control,
};
use crate::{
    media::PresentationReceipt, media_quic::NegotiatedMedia, session_startup::ControlledViewer,
};
use asupersync::cx::Cx;
use fr_client::input::ResultEvent;
use fr_media::delivery::ReceivePipeline;
use fr_transport::quic::{Disposition, Route, StreamRoute};
use fr_wire::{
    Kind,
    attachment::{self, MediaRole, Message},
    decoder::Binding,
    input::{InputDelivery, InputDirection},
    receiver_metrics,
};
use std::{cell::Cell, future::Future, pin::pin, time::Duration};

/// The parent a recovery keeps serving while old media is fenced: an
/// observation session (including an interactive viewer before its explicit
/// request), or a control grant whose suspended input keeps its renewals,
/// tickets and results serviced through its own drive.
enum Parent<'a> {
    Observe(&'a mut ViewerSession),
    Viewing(&'a mut ViewerSession, &'a mut ViewingControl),
    Control(&'a mut ControlledViewer, &'a mut dyn FnMut(ResultEvent)),
}
/// The original parent, optional applications and audio output stay together for
/// EVERY recovery network turn. Receiving packets alone cannot service local
/// file actions or native playback. Video recovery creates no replacement owner.
pub(super) struct Link<'a> {
    parent: Parent<'a>,
    clipboard: Option<&'a mut crate::native_clipboard::Application>,
    files: Option<&'a mut super::files::Lane>,
    audio: Option<&'a mut super::audio::ViewerAudio>,
    quality: Option<&'a mut super::quality::ViewerQuality>,
    refused: &'a Cell<Option<Error>>,
}
impl Link<'_> {
    fn session(&mut self) -> &mut ViewerSession {
        match &mut self.parent {
            Parent::Observe(session) | Parent::Viewing(session, _) => session,
            Parent::Control(viewer, _) => viewer.session_mut(),
        }
    }
    async fn drive(
        &mut self,
        wait: Duration,
        mut dispatch: impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
    ) -> Result<(), Error> {
        let Self {
            parent,
            clipboard,
            files,
            audio,
            quality,
            refused,
        } = self;
        if let Parent::Control(viewer, _) = parent {
            // Recovery keeps the original controller's attached backends
            // driving, so their application owners must keep driving too.
            // In particular, local file Pause/Cancel and clipboard retirement
            // cannot wait for another video configuration or decoded picture.
            // Match the ordinary turn: reconcile queued acknowledgements before
            // servicing these bounded owners, then use the SAME parent drive.
            applications(viewer, clipboard.as_deref_mut(), files.as_deref_mut()).await?;
        }
        let session = match parent {
            Parent::Observe(session) | Parent::Viewing(session, _) => &mut **session,
            Parent::Control(viewer, _) => viewer.session_mut(),
        };
        // Playback depends on the original observation, not the fenced video
        // receiver or a suspended input grant. Check before native service and
        // again at its bounded callbacks; a quiet network still gets a turn.
        session.check().map_err(Error::Session)?;
        let cx = session.cx.clone();
        let heard_until = session.deadline();
        let mut live =
            || cx.checkpoint().is_ok() && now(&cx).is_ok_and(|current| current < heard_until);
        if let Some(audio) = audio.as_deref_mut() {
            audio.service(
                &mut session.transport,
                &cx,
                now(&cx).map_err(Error::Session)?,
                &mut live,
            )?;
        }
        // Preserve exactly one audio owner across local progress and dispatch.
        // Its pending configuration/stop reply retains its original deadline.
        // Parent drive validates its renewed observation before dispatch. Do
        // not hold the pre-drive heard deadline over a newly accepted renewal.
        let mut routed = lanes(
            audio.as_deref_mut(),
            || cx.checkpoint().is_ok(),
            refused,
            &mut dispatch,
        );
        let routed = |route, bytes: &[u8]| {
            if super::quality::is_quality(bytes) {
                return quality
                    .as_deref_mut()
                    .ok_or(super::QualityFault::NotSelected)
                    .and_then(|quality| quality.receive(route, bytes))
                    .map_err(|error| {
                        if refused.get().is_none() {
                            refused.set(Some(Error::Quality(error)));
                        }
                    });
            }
            routed(route, bytes)
        };
        match parent {
            Parent::Observe(session) => session.drive(wait, routed).await.map_err(Error::Session),
            Parent::Viewing(session, viewing) => viewing.drive(session, wait, routed).await,
            Parent::Control(viewer, result) => viewer
                .drive(wait, &mut **result, routed)
                .await
                .map_err(Error::Control),
        }
    }
    fn close(&mut self) {
        match &mut self.parent {
            Parent::Observe(session) | Parent::Viewing(session, _) => session.close(),
            Parent::Control(viewer, _) => viewer.close(),
        }
    }
    /// The embedding retains its exact viewing or granted state during recovery.
    fn notify(
        &mut self,
        budget: &Budget,
        ui: &mut impl FnMut(acquisition::Dispatch<'_>, Option<Presentation>) -> Result<(), ()>,
    ) -> Result<(), Error> {
        budget.remaining()?;
        let state = match &mut self.parent {
            Parent::Observe(_) => acquisition::Dispatch::Existing(acquisition::State::Observing),
            Parent::Viewing(_, viewing) => acquisition::Dispatch::Viewing(viewing),
            Parent::Control(viewer, _) => {
                acquisition::Dispatch::Existing(acquisition::State::Controlled(viewer))
            }
        };
        ui(state, None).map_err(|()| Error::Application)?;
        budget.remaining()?;
        Ok(())
    }
}

/// Keep the exact application owners live before a recovery network turn.
/// Their handlers retain original consent, result and cleanup state; this is
/// neither another protocol pump nor a new native/control owner.
async fn applications(
    viewer: &mut ControlledViewer,
    clipboard: Option<&mut crate::native_clipboard::Application>,
    files: Option<&mut super::files::Lane>,
) -> Result<(), Error> {
    if clipboard.is_none() && files.is_none() {
        return Ok(());
    }
    viewer
        .reconcile_acknowledgements()
        .await
        .map_err(Error::Control)?;
    if let Some(clipboard) = clipboard {
        clipboard.viewer(viewer).map_err(Error::Clipboard)?;
    }
    if let Some(files) = files {
        files.viewer(viewer);
    }
    Ok(())
}

/// This guard exists before polling, including before the first native await.
/// Failure/cancellation closes the original parent BEFORE decoder cleanup.
struct Attempt<'a> {
    link: Link<'a>,
    presenter: &'a mut Presenter,
    receiver: &'a mut ReceivePipeline,
    completed: bool,
}
impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.link.close();
            self.receiver.close();
            self.presenter.abort();
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn resume<'a>(
    link: Link<'a>,
    previous: NegotiatedMedia,
    report: &'a mut recovery_control::Receiver,
    presenter: &'a mut Presenter,
    receiver: &'a mut ReceivePipeline,
    ui: &'a mut impl FnMut(acquisition::Dispatch<'_>, Option<Presentation>) -> Result<(), ()>,
    other: &'a mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
    refused: &'a Cell<Option<Error>>,
) -> impl Future<Output = Result<(NegotiatedMedia, PresentationReceipt), Error>> + 'a {
    let attempt = Attempt {
        link,
        presenter,
        receiver,
        completed: false,
    };
    async move {
        let mut attempt = attempt;
        let result = Box::pin(run(
            &mut attempt.link,
            previous,
            report,
            attempt.presenter,
            attempt.receiver,
            ui,
            other,
            refused,
        ))
        .await?;
        attempt.completed = true;
        Ok(result)
    }
}

struct Budget {
    cx: Cx,
    until: u64,
}
impl Budget {
    fn remaining(&self) -> Result<Duration, Error> {
        self.cx.checkpoint().map_err(|_| Error::Closed)?;
        self.until
            .checked_sub(now(&self.cx).map_err(Error::Session)?)
            .filter(|&n| n > 0)
            .map(Duration::from_micros)
            .ok_or(Error::Startup(decoder_startup::Error::Expired))
    }
    fn turn(&self) -> Result<Duration, Error> {
        Ok(self.remaining()?.min(Duration::from_millis(5)))
    }
    fn permitted(&self, heard_until: u64) -> bool {
        self.cx.checkpoint().is_ok()
            && now(&self.cx).is_ok_and(|n| n < self.until && n < heard_until)
    }
}

/// Old advisory queries are validated and retired, not answered using a new
/// receiver's counters. Their requester expires them to unknown. New-generation
/// queries stay queued for the new feedback owner after the handshake finishes.
pub(super) struct Dispatch<'a> {
    inbound: Route,
    old: Binding,
    next: Binding,
    metrics: bool,
    limits: fr_core::limits::ProtocolLimits,
    obsolete: [Route; 4],
    /// The new generation's media lanes and its configuration stream, which
    /// after the decoder configuration carries only cursor shapes: held for
    /// their owners once the recovery completes.
    active: Option<[Route; 4]>,
    /// Why a callback refused, so the drive's bare handler refusal is named.
    refused: &'a Cell<Option<Error>>,
}
impl Dispatch<'_> {
    pub(super) fn receive(
        &self,
        route: Route,
        bytes: &[u8],
        other: &mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
    ) -> Result<Disposition, ()> {
        if self.obsolete.contains(&route) {
            return Ok(Disposition::Consumed);
        }
        if feedback::is_feedback(bytes) {
            if !self.metrics || route != self.inbound {
                return self.refuse(Error::Feedback(feedback::Error::Binding));
            }
            let decode = |binding| {
                receiver_metrics::decode(
                    bytes,
                    binding,
                    &self.limits,
                    InputDirection::HostToViewer,
                    InputDelivery::Reliable,
                )
            };
            if matches!(
                decode(self.old),
                Ok(receiver_metrics::Message::Query { .. })
            ) {
                return Ok(Disposition::Consumed);
            }
            if matches!(
                decode(self.next),
                Ok(receiver_metrics::Message::Query { .. })
            ) {
                return Ok(Disposition::Blocked);
            }
            return self.refuse(Error::Feedback(feedback::Error::Binding));
        }
        if self.active.is_some_and(|routes| routes.contains(&route)) {
            return Ok(Disposition::Blocked);
        }
        // These are consumed by the original role-specific exchange, never an
        // embedding application's callback. Parent renewal/clock dispatch runs
        // before this callback, in ViewerSession::step or ControlledViewer::step.
        if route == self.inbound
            && bytes.get(6..8).is_some_and(|kind| {
                (0x0018..=0x001c).contains(&u16::from_be_bytes([kind[0], kind[1]]))
            })
        {
            return Ok(Disposition::Blocked);
        }
        other(route, bytes)
    }
    /// The first refusal of a drive ends it; keep that one.
    fn refuse(&self, error: Error) -> Result<Disposition, ()> {
        if self.refused.get().is_none() {
            self.refused.set(Some(error));
        }
        Err(())
    }
}
impl<'a> Dispatch<'a> {
    /// The exact old dispatch scope also applies while a native job drains,
    /// before the outer serving loop can move its media into the replacement.
    /// Peer resets may already have retired those routes; no new media or input
    /// evidence can be admitted through this map.
    pub(super) fn retiring(
        session: &ViewerSession,
        previous: &NegotiatedMedia,
        refused: &'a Cell<Option<Error>>,
    ) -> Result<Self, Error> {
        let mut old = previous.binding();
        old.parent = session.opened.binding;
        let mut next = old;
        next.recovery = next.recovery.next().ok_or(Error::Closed)?;
        Ok(Self {
            inbound: Route::Stream(session.routes.inbound),
            old,
            next,
            metrics: session.opened.selection.capabilities.iter().any(|c| {
                c.name == receiver_metrics::CAPABILITY && c.version == receiver_metrics::VERSION
            }),
            limits: session.opened.selection.limits,
            active: None,
            obsolete: previous
                .retiring_viewer_routes(&session.transport)
                .map_err(Error::Routes)?,
            refused,
        })
    }
}
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn run(
    link: &mut Link<'_>,
    previous: NegotiatedMedia,
    report: &mut recovery_control::Receiver,
    presenter: &mut Presenter,
    receiver: &mut ReceivePipeline,
    ui: &mut impl FnMut(acquisition::Dispatch<'_>, Option<Presentation>) -> Result<(), ()>,
    other: &mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
    refused: &Cell<Option<Error>>,
) -> Result<(NegotiatedMedia, PresentationReceipt), Error> {
    let session = link.session();
    session.check().map_err(Error::Session)?;
    if report.state() != recovery_control::State::Requested {
        return Err(Error::Closed);
    }
    let budget = Budget {
        cx: session.cx.clone(),
        until: report.next_deadline().ok_or(Error::Closed)?,
    };
    let mut dispatch = Dispatch::retiring(session, &previous, refused)?;
    // A locally queued request is not host receipt. Wait for the authenticated
    // NEXT configuration offer before sending resets for our old media streams.
    // The offer stays in its original bounded receive slot for Replacement.
    loop {
        let session = link.session();
        let heard = session.deadline();
        report
            .service(&budget.cx, &mut session.transport, receiver, || {
                budget.permitted(heard)
            })
            .map_err(Error::Recovery)?;
        if replacement_offered(session, &budget, &dispatch)? {
            break;
        }
        link.drive(budget.turn()?, |r, b| dispatch.receive(r, b, other))
            .await?;
        link.notify(&budget, ui)?;
    }
    let session = link.session();
    let heard = session.deadline();
    let mut replacement = previous
        .begin_replacement(
            &budget.cx,
            &mut session.transport,
            session.routes,
            session.opened.binding,
            budget.until,
            None,
            || budget.permitted(heard),
        )
        .map_err(Error::Replacement)?;
    loop {
        let session = link.session();
        let heard = session.deadline();
        if replacement
            .advance(&budget.cx, &mut session.transport, || {
                budget.permitted(heard)
            })
            .map_err(Error::Replacement)?
        {
            break;
        }
        link.drive(budget.turn()?, |r, b| {
            if replacement.owns_record(r, b) {
                Ok(Disposition::Blocked)
            } else {
                dispatch.receive(r, b, other)
            }
        })
        .await?;
        link.notify(&budget, ui)?;
    }
    let session = link.session();
    let media = replacement
        .finish(&budget.cx, &mut session.transport)
        .map_err(Error::Replacement)?;
    let configuration = media
        .viewer_configuration_route(&session.transport)
        .map_err(Error::Routes)?;
    let [(recovery, _), (video, _), (datagram, _)] = media
        .viewer_routes(&session.transport)
        .map_err(Error::Routes)?;
    dispatch.active = Some([recovery, video, datagram, Route::Stream(configuration)]);
    let config = configuration_record(link, &budget, configuration, &dispatch, ui, other).await?;
    let mut handshake = decoder_startup::ViewerRecovery::prepare(
        budget.cx.clone(),
        &link.session().transport,
        &media,
        &config,
        budget.until,
        report,
        presenter,
        receiver,
    )
    .map_err(Error::Startup)?;
    drop(config);
    // Do not poll the old requestor after replacement: its failed scope is
    // deliberately invalid. The borrowed handshake retains that same deadline.
    send_ack(link, &budget, &mut handshake, &dispatch, ui, other).await?;
    let receipt = loop {
        let session = link.session();
        let heard = session.deadline();
        let mut failure = None;
        media
            .receive_ready(
                &budget.cx,
                &mut session.transport,
                || budget.permitted(heard),
                |channel, bytes| {
                    handshake.receive_media(channel, bytes).map_err(|e| {
                        failure = Some(e);
                    })?;
                    Ok(Disposition::Consumed)
                },
            )
            .map_err(|e| failure.map_or(Error::Routes(e), Error::Startup))?;
        let decoded = during(
            link,
            &budget,
            handshake.present_first(),
            &dispatch,
            ui,
            other,
        )
        .await?;
        handshake
            .tick(&link.session().transport)
            .map_err(Error::Startup)?;
        if let Some(receipt) = decoded {
            break receipt;
        }
    };
    send_ack(link, &budget, &mut handshake, &dispatch, ui, other).await?;
    let session = link.session();
    handshake
        .finish(&session.transport, &media)
        .map_err(Error::Startup)?;
    session.check().map_err(Error::Session)?;
    budget.remaining()?;
    Ok((media, receipt))
}

fn replacement_offered(
    session: &mut ViewerSession,
    budget: &Budget,
    dispatch: &Dispatch<'_>,
) -> Result<bool, Error> {
    let offered = Cell::new(false);
    let mut failure = None;
    let heard = session.deadline();
    session
        .transport
        .receive_ready(
            &budget.cx,
            || budget.permitted(heard),
            |r| r == dispatch.inbound,
            |_, bytes| {
                if bytes.get(6..8) != Some(&(Kind::StreamBinding as u16).to_be_bytes()) {
                    return Ok(Disposition::Blocked);
                }
                let parsed = attachment::decode(
                    bytes,
                    dispatch.old.parent,
                    dispatch.old.parent.id,
                    &dispatch.limits,
                    InputDirection::HostToViewer,
                    InputDelivery::Reliable,
                );
                let valid = match parsed {
                    Ok(Message::Binding(d)) => {
                        let mut view = d.binding;
                        view.parent = dispatch.old.parent;
                        view == dispatch.next && d.role == MediaRole::Configuration
                    }
                    _ => false,
                };
                if !valid {
                    failure = Some(Error::Replacement(
                        crate::media_quic::replacement::Error::WrongBinding,
                    ));
                    return Err(());
                }
                offered.set(true);
                Ok(Disposition::Blocked)
            },
        )
        .map_err(|e| failure.unwrap_or(Error::Transport(e)))?;
    Ok(offered.get())
}

async fn configuration_record(
    link: &mut Link<'_>,
    budget: &Budget,
    route: StreamRoute,
    dispatch: &Dispatch<'_>,
    ui: &mut impl FnMut(acquisition::Dispatch<'_>, Option<Presentation>) -> Result<(), ()>,
    other: &mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(route.maximum)
        .map_err(|_| Error::Startup(decoder_startup::Error::Allocation))?;
    if bytes.capacity() > dispatch.limits.max_control_message_bytes() as usize {
        return Err(Error::Startup(decoder_startup::Error::Allocation));
    }
    loop {
        budget.remaining()?;
        let available = Cell::new(true);
        let session = link.session();
        let heard = session.deadline();
        session
            .transport
            .receive_ready(
                &budget.cx,
                || budget.permitted(heard),
                |r| available.get() && r == Route::Stream(route),
                |_, record| {
                    if record.len() > route.maximum {
                        return Err(());
                    }
                    bytes.extend_from_slice(record);
                    available.set(false);
                    Ok(Disposition::Consumed)
                },
            )
            .map_err(Error::Transport)?;
        if !bytes.is_empty() {
            return Ok(bytes);
        }
        link.drive(budget.turn()?, |r, b| {
            if r == Route::Stream(route) {
                Ok(Disposition::Blocked)
            } else {
                dispatch.receive(r, b, other)
            }
        })
        .await?;
        link.notify(budget, ui)?;
    }
}

async fn send_ack(
    link: &mut Link<'_>,
    budget: &Budget,
    handshake: &mut decoder_startup::ViewerRecovery<'_>,
    dispatch: &Dispatch<'_>,
    ui: &mut impl FnMut(acquisition::Dispatch<'_>, Option<Presentation>) -> Result<(), ()>,
    other: &mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
) -> Result<(), Error> {
    loop {
        budget.remaining()?;
        let session = link.session();
        session.check().map_err(Error::Session)?;
        let sent = handshake
            .transmit(&mut session.transport)
            .map_err(Error::Startup)?;
        link.drive(budget.turn()?, |r, b| dispatch.receive(r, b, other))
            .await?;
        handshake
            .tick(&link.session().transport)
            .map_err(Error::Startup)?;
        link.notify(budget, ui)?;
        if sent {
            return Ok(());
        }
    }
}

/// The same failure-safe join used by steady decoding and cursor redraws.
/// Recovery retains its original budget and the parent's independent stop handle;
/// neither native failure nor expiry abandons an already-polled network turn.
async fn during<T>(
    link: &mut Link<'_>,
    budget: &Budget,
    native: impl Future<Output = Result<T, decoder_startup::Error>>,
    dispatch: &Dispatch<'_>,
    ui: &mut impl FnMut(acquisition::Dispatch<'_>, Option<Presentation>) -> Result<(), ()>,
    other: &mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
) -> Result<T, Error> {
    let control = super::StreamingViewerControl {
        cx: budget.cx.clone(),
        observation: link.session().observation_lifetime.clone(),
        input: match &link.parent {
            Parent::Observe(_) | Parent::Viewing(_, _) => None,
            Parent::Control(viewer, _) => Some(viewer.control()),
        },
    };
    let mut native = pin!(native);
    loop {
        let wait = budget.turn().inspect_err(|_| control.stop())?;
        let result = super::native_turn::checked(
            native.as_mut(),
            link.drive(wait, |r, b| dispatch.receive(r, b, other)),
            &control,
            Error::Startup,
            || budget.remaining().map(|_| ()),
        )
        .await?;
        link.notify(budget, ui).inspect_err(|_| control.stop())?;
        if let Some(value) = result {
            return Ok(value);
        }
    }
}

/// Audio is not video: its lanes outlive the replaced media, so it keeps
/// playing through a recovery. A record no lane claims is named.
pub(super) fn lanes<'a>(
    mut audio: Option<&'a mut super::audio::ViewerAudio>,
    mut live: impl FnMut() -> bool + 'a,
    refused: &'a Cell<Option<Error>>,
    other: &'a mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
) -> impl FnMut(Route, &[u8]) -> Result<Disposition, ()> + 'a {
    move |route, bytes| {
        if let Some(audio) = audio.as_deref_mut().filter(|a| a.owns(route, bytes)) {
            audio.receive(route, bytes, &mut live);
            return Ok(Disposition::Consumed);
        }
        other(route, bytes).map_err(|()| {
            if refused.get().is_none() {
                refused.set(Some(super::unclaimed(bytes)));
            }
        })
    }
}

impl super::StreamingViewer {
    /// Resume this stream on its recovered generation, on the same session:
    /// an observer's, a pre-request interactive viewer's, or a control grant's
    /// (suspended until resumed by the recovered view's evidence and a new ticket).
    #[allow(clippy::too_many_lines)]
    pub(super) async fn resume_stream(
        &mut self,
        ui: &mut impl FnMut(acquisition::Dispatch<'_>, Option<Presentation>) -> Result<(), ()>,
        result: &mut impl FnMut(ResultEvent),
        other: &mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
    ) -> Result<Presentation, Error> {
        self.clear_snapshot();
        self.initial = None;
        self.repair.clear();
        if let Some(quality) = &mut self.quality {
            quality.begin_recovery().map_err(Error::Quality)?;
        }
        // Only lifetime counters cross epochs; old pending replies and source
        // evidence do not. Late old metrics are explicitly retired by Dispatch.
        let feedback_sent = self.feedback.take().map_or(0, |f| f.sent);
        let presentation = self.presentation.take();
        // Bind the old admitted prefix before recovery drains old feedback,
        // including recovery on the very first turn after control promotion.
        // Input's explicit generation transition discards this scope later.
        let report_cursor = presentation
            .as_ref()
            .map(super::ViewerPresentation::admitted_cursor);
        let presentation_sent = presentation.map_or(0, |p| p.sent);
        let refused = Cell::new(None);
        // A drive ends on its callback's first refusal: report that, not the
        // transport's bare Handler error.
        let named = |error| refused.take().unwrap_or(error);
        // The controller owns native capture, optional-lane cleanup and the
        // original action/receipt ledger. Keep it in the stream across every
        // await: recovery failure or abandonment must fence it, never replace
        // those retained owners with a Closed peer and a false NotStarted.
        let mut parts = ReplacementParts {
            presenter: &mut self.presenter,
            receiver: &mut self.receiver,
            recovery: &mut self.recovery,
            feedback: &mut self.feedback,
            presentation: &mut self.presentation,
            quality: &mut self.quality,
            statistics: &mut self.statistics,
        };
        if let super::Peer::Control(viewer) = &mut self.peer {
            // recovery::service already fenced this failed chain. Reassert
            // that idempotent fence before servicing optional owners too:
            // no unsent input may survive, and the first suspension deadline
            // stays binding even if another caller enters this continuation.
            viewer.enter_recovery().map_err(Error::Control)?;
            // A missing reference may enter recovery on the first controlled
            // turn. Install any unstarted optional expectation while its
            // ORIGINAL media binding is still present, before detaching it.
            // The same bounded owners service the resulting lanes below.
            applications(viewer, self.clipboard.as_mut(), self.files.as_mut()).await?;
            let previous = match viewer.take_media_for_recovery(report_cursor) {
                Ok(previous) => previous,
                Err(error) => {
                    viewer.close();
                    return Err(Error::Control(error));
                }
            };
            let (media, receipt) = resume(
                Link {
                    parent: Parent::Control(viewer, result),
                    clipboard: self.clipboard.as_mut(),
                    files: self.files.as_mut(),
                    audio: self.audio.as_mut(),
                    quality: parts.quality.as_mut(),
                    refused: &refused,
                },
                previous,
                parts.recovery.as_mut().ok_or(Error::Closed)?,
                parts.presenter,
                parts.receiver,
                ui,
                other,
                &refused,
            )
            .await
            .map_err(named)?;
            let presentation = parts.reinstall(
                viewer.session_mut(),
                &media,
                &receipt,
                feedback_sent,
                presentation_sent,
            )?;
            if let Err(error) = viewer.install_recovered_media(media, parts.receiver) {
                viewer.close();
                return Err(Error::Control(error));
            }
            // follow_recovery installed an EMPTY presentation tracker. The
            // handshake consumed the first recovered IDR outside serve's
            // normal decode loop, so move its actual completion into that
            // tracker BEFORE exposing the frame to a visibility callback.
            // This does not call visible(), renew a ticket, or reset either
            // the original display deadline or the source observation.
            let submitted = receipt.stage == crate::media::PresentationStage::SubmittedToCompositor;
            if let Err(error) = viewer.decoded(receipt.decoded, submitted) {
                viewer.close();
                return Err(Error::Control(error));
            }
            return Ok(presentation);
        }
        match std::mem::replace(&mut self.peer, super::Peer::Closed) {
            super::Peer::Observe { mut session, media } => {
                let (media, receipt) = resume(
                    Link {
                        parent: Parent::Observe(&mut session),
                        clipboard: None,
                        files: None,
                        audio: self.audio.as_mut(),
                        quality: parts.quality.as_mut(),
                        refused: &refused,
                    },
                    media,
                    parts.recovery.as_mut().ok_or(Error::Closed)?,
                    parts.presenter,
                    parts.receiver,
                    ui,
                    other,
                    &refused,
                )
                .await
                .map_err(named)?;
                let presentation = parts.reinstall(
                    &mut session,
                    &media,
                    &receipt,
                    feedback_sent,
                    presentation_sent,
                )?;
                self.peer = super::Peer::Observe { session, media };
                Ok(presentation)
            }
            super::Peer::Viewing {
                mut session,
                media,
                mut viewing,
            } => {
                viewing.begin_recovery(&session)?;
                let (media, receipt) = resume(
                    Link {
                        parent: Parent::Viewing(&mut session, &mut viewing),
                        clipboard: None,
                        files: None,
                        audio: self.audio.as_mut(),
                        quality: parts.quality.as_mut(),
                        refused: &refused,
                    },
                    media,
                    parts.recovery.as_mut().ok_or(Error::Closed)?,
                    parts.presenter,
                    parts.receiver,
                    ui,
                    other,
                    &refused,
                )
                .await
                .map_err(named)?;
                let presentation = parts.reinstall(
                    &mut session,
                    &media,
                    &receipt,
                    feedback_sent,
                    presentation_sent,
                )?;
                viewing.finish_recovery(&session, &media, parts.receiver, receipt)?;
                self.peer = super::Peer::Viewing {
                    session,
                    media,
                    viewing,
                };
                Ok(presentation)
            }
            other_peer => {
                self.peer = other_peer;
                Err(Error::Closed)
            }
        }
    }
}

/// Disjoint borrows of the stream's existing generation owners. Keeping the
/// peer separate lets a controlled recovery borrow its original controller in
/// place, including while rebuilding the recovered feedback and presentation.
struct ReplacementParts<'a> {
    presenter: &'a mut Presenter,
    receiver: &'a mut ReceivePipeline,
    recovery: &'a mut Option<Box<recovery_control::Receiver>>,
    feedback: &'a mut Option<feedback::ViewerFeedback>,
    presentation: &'a mut Option<super::ViewerPresentation>,
    quality: &'a mut Option<super::quality::ViewerQuality>,
    statistics: &'a mut super::Statistics,
}
impl ReplacementParts<'_> {
    /// New-generation report, feedback and presentation owners: only lifetime
    /// counters cross the recovery, never old evidence.
    fn reinstall(
        &mut self,
        session: &mut ViewerSession,
        media: &NegotiatedMedia,
        receipt: &PresentationReceipt,
        feedback_sent: u64,
        presentation_sent: u64,
    ) -> Result<Presentation, Error> {
        let mut report = media
            .recovery_receiver(
                &session.transport,
                session.routes,
                session.opened.binding,
                self.receiver,
            )
            .map_err(Error::Recovery)?;
        report
            .observe_decoded(&receipt.decoded)
            .map_err(Error::Recovery)?;
        let setup = feedback::Setup::selected(
            &session.opened.selection,
            session.opened.binding,
            media.binding(),
        )
        .map_err(Error::Feedback)?;
        *self.feedback = setup
            .map(|s| {
                feedback::ViewerFeedback::new(
                    &s,
                    Route::Stream(session.routes.inbound),
                    Route::Stream(session.routes.outbound),
                )
            })
            .transpose()
            .map_err(Error::Feedback)?;
        if let Some(feedback) = self.feedback.as_mut() {
            feedback.sent = feedback_sent;
        }
        *self.presentation = super::ViewerPresentation::attach(
            &session.opened.selection,
            session.opened.binding,
            media.binding(),
            &session.transport,
            session.routes.outbound,
            now(&session.cx).map_err(Error::Session)?,
        )
        .map_err(Error::PresentedState)?;
        if let Some(presentation) = self.presentation.as_mut() {
            presentation.sent = presentation_sent;
        }
        if let Some(quality) = self.quality.as_mut() {
            quality
                .rebind(
                    &session.opened.selection,
                    session.opened.binding,
                    media.binding(),
                    session.routes.inbound,
                )
                .map_err(Error::Quality)?;
            quality.set_lifetime(self.receiver.receiver_lifetime());
        }
        self.presenter
            .check_stream(&session.transport, media, self.receiver)
            .map_err(Error::Media)?;
        *self.recovery = Some(Box::new(report));
        self.statistics.presented(receipt.stage);
        self.statistics.recovered_streams = self.statistics.recovered_streams.saturating_add(1);
        Ok(Presentation {
            frame: receipt.frame,
            stage: receipt.stage,
        })
    }
}

#[cfg(test)]
mod audio_tests;

#[cfg(test)]
mod native_tests;
