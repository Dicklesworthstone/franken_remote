//! The running native viewer owns input identities, freshness and network sends.
//! Decode/present work stays off this task; qualified callbacks arrive between turns.
mod clipboard;
mod disconnect;
pub mod events;
mod files;
pub mod local_cursor;
pub mod microphone;
pub mod request;
mod viewport;
use super::{ViewerSession, now};
use crate::{
    input_quic::{self, NegotiatedInput},
    media::clock::{self, ClockSync},
    media_quic::NegotiatedMedia,
};
use asupersync::{cx::Cx, types::CancelKind};
use fr_client::input::{
    self, Action, ClientInstant, Encoded, ResultEvent, StopReason, Unsent,
    held::EncodedHeldState,
    presentation::{self, PresentedInput},
};
use fr_core::{held_state::HeldState, input::DesktopPoint};
use fr_media::{
    delivery::DecodedFrame,
    freshness::ViewEvidence,
    presented::{AdmittedCursor, QueuedReport},
};
use fr_transport::quic::{self, Disposition, Route};
use fr_wire::{Kind, input::MAX_INPUT_RECORD_BYTES, negotiation::Role};
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Clipboard(crate::clipboard_quic::Error),
    Microphone(microphone::Error),
    Files(fr_files::sender::Error),
    Session(super::Error),
    Input(input_quic::Error),
    View(presentation::Error),
    Viewport(fr_client::input::viewport::Error),
    Clock(clock::Error),
    Media(crate::media_quic::Error),
    WrongBinding,
    ClockNotReady,
    Backpressure,
    Expired,
    /// The one input record the transport had not admitted reached its send
    /// deadline, set by this bound. It was never sent and is not sent late.
    Unsent(fr_client::input::presentation::SendLimit),
    Closed,
    Capture(events::Error),
    ControlRequest(fr_client::control_grant::Error),
    ControlNotNegotiated,
    /// The exact authenticated host report, not an inferred cleanup result.
    LeaseRevoked(fr_wire::lease_revoked::Revoked),
}
impl From<super::Error> for Error {
    fn from(e: super::Error) -> Self {
        Self::Session(e)
    }
}
impl From<presentation::Error> for Error {
    fn from(e: presentation::Error) -> Self {
        Self::View(e)
    }
}
/// An independently usable lifecycle fence. It cannot resume or acquire control.
/// The platform calls stop on focus loss, hiding, suspend or local disconnect.
#[derive(Clone)]
pub struct ViewerControl {
    cx: Cx,
    observation: Arc<super::observation::ObservationLifetime>,
    stopped: Arc<AtomicBool>,
    // Irreversible local input admission fence. Unlike emergency stop, this
    // leaves the original bounded network turn available for orderly close.
    input_fenced: Arc<AtomicBool>,
}
impl ViewerControl {
    /// Permanently refuse new and queued input while the original owner
    /// completes its existing orderly close. This lock-free fence neither
    /// cancels that close's I/O nor grants a replacement any input authority.
    pub fn fence_for_close(&self) {
        self.input_fenced.store(true, Ordering::Release);
    }
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.cx.cancel_fast(CancelKind::User);
    }
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
            || self.cx.is_cancel_requested()
            || self.observation.check().is_err()
    }
    fn input_fenced(&self) -> bool {
        self.input_fenced.load(Ordering::Acquire)
    }
}
struct Pending {
    bytes: [u8; MAX_INPUT_RECORD_BYTES],
    len: usize,
    until: u64,
    limit: fr_client::input::presentation::SendLimit,
    /// The sequence this never-admitted record consumed, returned if a stale
    /// view suspends input before the transport admits it.
    unsent: Unsent,
}
/// Consumes one existing explicit grant and its exact media/input/clock owners.
/// One fixed-size pending record holds an action, pointer OR held-state snapshot.
/// Subsequent UI events are backpressured BEFORE consuming another identity.
pub struct ControlledViewer {
    // These owners contain fixed protocol buffers and replay ledgers. Keep
    // them at stable addresses across promotion/async results instead of copying
    // their full inline storage through every nested Poll/Result on the stack.
    session: Box<ViewerSession>,
    input: Box<PresentedInput>,
    viewport: fr_client::input::viewport::Viewport,
    channels: NegotiatedInput,
    /// Retained while a native job drains after reference loss, then handed to
    /// recovery (plan 12.3). Input's recovery state fences the old live routes
    /// before the peer can retire them; renewals keep their original owner.
    media: Option<NegotiatedMedia>,
    clock: ClockSync,
    clock_at: u64,
    pending: Option<Pending>,
    control: ViewerControl,
    last_result: Option<ResultEvent>,
    disconnect_outcome: Option<fr_transport::ControlCloseOutcome>,
    events: Option<events::Receiver>,
    native_capture: Option<Box<dyn events::NativeCapture>>,
    clipboard: Option<crate::clipboard_quic::Bridge>,
    clipboard_setup: crate::session_startup::clipboard::Setup,
    files: Box<files::Slots>,
    microphone: Box<microphone::Slot>,
    /// The platform owner of the local pointer image (remote cursor, §11.4).
    local_cursor: Option<Box<dyn local_cursor::LocalCursor>>,
    /// Positions this viewer encoded for the host, to tell lag from divergence.
    pointer_history: Box<fr_client::cursor::owner::PointerHistory>,
}
impl std::fmt::Debug for ControlledViewer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlledViewer")
            .field("closed", &self.is_closed())
            .field("pending_send", &self.pending.is_some())
            .finish_non_exhaustive()
    }
}
impl ViewerSession {
    /// Transfer the SAME session-owned exchange, including pending probe bytes
    /// and its original correlation, rather than constructing another estimator.
    /// Presentation, negotiated input and the initial control ticket remain
    /// independent prerequisites. A missing/unmeasured clock refuses control.
    pub fn into_controlled_synchronized(
        mut self,
        channels: NegotiatedInput,
        media: NegotiatedMedia,
        input: PresentedInput,
    ) -> Result<ControlledViewer, Error> {
        let clock = self.clock.take().ok_or(Error::ClockNotReady)?;
        self.into_controlled(channels, media, input, clock)
    }

    /// `ClockSync` must already have measured THIS session. `PresentedInput` must
    /// come from the actual decoder receiver, with a mapped, qualified visible
    /// frame and network-bounded initial ticket. No prerequisite is fabricated.
    pub fn into_controlled(
        mut self,
        channels: NegotiatedInput,
        media: NegotiatedMedia,
        mut input: PresentedInput,
        mut clock: ClockSync,
    ) -> Result<ControlledViewer, Error> {
        self.check()?;
        let binding = self.opened.binding;
        let limits = self.opened.selection.limits;
        let (parent, configuration) = channels
            .viewer_scope(&self.transport)
            .map_err(Error::Input)?;
        let b = media.binding();
        let v = input.input_view();
        if self.clock.is_some()
            || self.opened.selection.role != Role::RequestControl
            || parent != binding
            || configuration != b
            || input.binding().channel != channels.channel_binding()
            || input.binding().session != binding.remote_session
            || input.host_boot() != binding.host_boot
            || input.protocol_limits() != limits
            || channels.limits() != limits
            || *media.limits().protocol() != limits
            || input.media_bindings() != media.bindings()
            || v.geometry != b.geometry
            || v.viewport != b.viewport
            || v.configuration != b.configuration
            || v.recovery != b.recovery
            || input.ticket_deadline().is_none()
            || !clock.matches_viewer(&self.transport, binding, limits)
        {
            return Err(Error::WrongBinding);
        }
        self.retain_clock(&clock).map_err(Error::Clock)?;
        self.check()?;
        media.check(&self.transport).map_err(Error::Media)?;
        let sample = clock
            .correlation(&mut self.transport)
            .map_err(Error::Clock)?
            .ok_or(Error::ClockNotReady)?;
        let t = ClientInstant(now(&self.cx)?);
        if input.clock_correlation() != sample {
            input.synchronize(sample, t)?;
        }
        input.view_deadline(t)?;
        input.enable_control_renewal(binding.id, t)?;
        if channels.ticket_profile() == fr_wire::input_ticket::Profile::Readiness {
            input.expect_readiness_feedback(t)?;
        }
        // Negotiated reference recovery: a lost reference suspends this grant
        // until the recovered generation instead of ending it (plan 12.3).
        if self.opened.selection.capabilities.iter().any(|c| {
            c.name == fr_wire::recovery_request::CAPABILITY
                && c.version == fr_wire::recovery_request::VERSION
        }) {
            input.expect_reference_recovery();
        }
        let control = ViewerControl {
            cx: self.cx.clone(),
            observation: self.observation_lifetime.clone(),
            stopped: Arc::new(AtomicBool::new(false)),
            input_fenced: Arc::new(AtomicBool::new(false)),
        };
        let viewport = input.viewport();
        Ok(ControlledViewer {
            session: Box::new(self),
            input: Box::new(input),
            viewport,
            channels,
            media: Some(media),
            clock,
            clock_at: sample.received_at_us(),
            pending: None,
            control,
            last_result: None,
            disconnect_outcome: None,
            events: None,
            native_capture: None,
            clipboard: None,
            clipboard_setup: crate::session_startup::clipboard::Setup::default(),
            files: Box::default(),
            microphone: Box::default(),
            local_cursor: None,
            pointer_history: Box::default(),
        })
    }
}
impl ControlledViewer {
    pub(super) fn readiness_feedback(&self) -> bool {
        self.channels.ticket_profile() == fr_wire::input_ticket::Profile::Readiness
    }
    /// Bind before reading any readiness ticket, including the first turn
    /// after promotion. The reporter stays on the original control stream.
    pub(super) fn bind_readiness_reporter(&mut self, cursor: AdmittedCursor) -> Result<(), Error> {
        let at = self.check()?;
        let expected = self.media.as_ref().ok_or(Error::Closed)?.binding();
        self.bind_report_cursor(cursor, expected, at)
    }
    fn bind_report_cursor(
        &mut self,
        cursor: AdmittedCursor,
        mut expected: fr_wire::decoder::Binding,
        at: ClientInstant,
    ) -> Result<(), Error> {
        // PresentedState belongs to the original control stream; the media
        // attachment supplies its exact configuration and recovery dimensions.
        expected.parent = self.session.opened.binding;
        if cursor.binding() != expected {
            return Err(Error::WrongBinding);
        }
        self.input.bind_readiness_reporter(cursor, at)?;
        Ok(())
    }
    pub(super) fn needs_loss_report(&self) -> bool {
        self.input.needs_loss_report()
    }
    pub(super) fn report_admitted(&mut self, receipt: QueuedReport) -> Result<(), Error> {
        let at = self.check()?;
        self.input.report_admitted(receipt, at)?;
        self.abandon_if_suspended(at)?;
        Ok(())
    }
    pub(super) fn presented_sample(
        &mut self,
    ) -> Result<crate::media::presented::ViewSample, Error> {
        let at = self.check()?;
        let sample = match self.input.presented_sample(at) {
            Ok(sample) => Ok(sample),
            Err(presentation::Error::Media(error)) => Err(error),
            Err(error) => return Err(Error::View(error)),
        };
        crate::media::presented::ViewSample::from_view(sample, at.0)
            .map_err(|e| Error::View(presentation::Error::Media(e)))
    }
    pub(super) fn streaming_parts(
        &mut self,
    ) -> Result<(&mut ViewerSession, &NegotiatedMedia), Error> {
        self.check()?;
        Ok((&mut self.session, self.media.as_ref().ok_or(Error::Closed)?))
    }
    /// The parent session a reference recovery keeps serving through this
    /// grant's own drive (renewals, tickets, results, clock).
    pub(super) fn session_mut(&mut self) -> &mut ViewerSession {
        // Recovery/playback loans still consume the original native drain
        // witnesses before another transport operation checks retained guards.
        if let Err(error) = self.microphone.maintain(&mut self.session.transport) {
            self.microphone.failure.get_or_insert(error);
            self.close();
        }
        &mut self.session
    }
    /// A reference loss was found: suspend this grant's input now and stop
    /// consulting the fenced view until the recovered generation is installed.
    pub(super) fn enter_recovery(&mut self) -> Result<(), Error> {
        self.session.check()?;
        if !self
            .session
            .opened
            .selection
            .capabilities
            .iter()
            .any(|cap| {
                cap.name == fr_wire::recovery_request::CAPABILITY
                    && cap.version == fr_wire::recovery_request::VERSION
            })
        {
            return Err(Error::ControlNotNegotiated);
        }
        let t = ClientInstant(now(&self.session.cx)?);
        self.input.suspend_for_recovery(t)?;
        self.abandon_if_suspended(t)?;
        self.channels
            .begin_recovery(&self.session.transport)
            .map_err(Error::Input)?;
        Ok(())
    }
    /// Hand this stream's media to its reference recovery, suspending the
    /// grant's input first: the lost reference means the view cannot advance
    /// (plan 12.3). Renewals continue; no input is sent until resumed.
    pub(super) fn take_media_for_recovery(
        &mut self,
        reports: Option<AdmittedCursor>,
    ) -> Result<NegotiatedMedia, Error> {
        self.enter_recovery()?;
        // Recovery may already have retired the old media routes. Detach that
        // failed owner BEFORE checking the live parent and input owners; their
        // identity, cancellation and original deadlines remain mandatory.
        let media = self.media.take().ok_or(Error::Closed)?;
        media
            .retiring_viewer_routes(&self.session.transport)
            .map_err(Error::Media)?;
        let at = self.check()?;
        if self.readiness_feedback() {
            // A recovery may start immediately after promotion, before the
            // first ordinary network turn bound the reporter. Its exact old
            // admitted prefix still gates feedback drained during recovery.
            // Validate after detaching retired media, which cannot keep its
            // original routes live merely to bind this local proof.
            self.bind_report_cursor(reports.ok_or(Error::WrongBinding)?, media.binding(), at)?;
        }
        Ok(media)
    }
    /// Install the recovered media and move this suspended grant to the
    /// recovered receiver's generation. Input resumes only on its fresh
    /// evidence and a ticket naming it.
    pub(super) fn install_recovered_media(
        &mut self,
        media: NegotiatedMedia,
        receiver: &fr_media::delivery::ReceivePipeline,
    ) -> Result<(), Error> {
        if self.media.is_some() {
            return Err(Error::Closed);
        }
        self.check()?;
        media.check(&self.session.transport).map_err(Error::Media)?;
        if *media.limits().protocol() != self.channels.limits() {
            return Err(Error::WrongBinding);
        }
        // Reject a foreign, expired or non-successor media owner BEFORE the
        // presentation tracker consumes its old generation.
        self.channels
            .check_recovery(&self.session.transport, &media)
            .map_err(Error::Input)?;
        let t = ClientInstant(now(&self.session.cx)?);
        self.input.follow_recovery(receiver, t)?;
        let b = media.binding();
        let v = self.input.input_view();
        if v.recovery != b.recovery
            || v.configuration != b.configuration
            || v.geometry != b.geometry
            || v.viewport != b.viewport
            || self.input.media_bindings() != media.bindings()
        {
            return Err(Error::WrongBinding);
        }
        // The recovery replaced the configuration channel the input lane was
        // validated against; the lane follows it and the recovered generation.
        self.channels
            .follow_recovery(&self.session.transport, &media)
            .map_err(Error::Input)?;
        self.media = Some(media);
        Ok(())
    }
    pub(super) fn check_stream_receiver(
        &self,
        receiver: &fr_media::delivery::ReceivePipeline,
    ) -> Result<(), Error> {
        self.input.check_receiver(receiver).map_err(Error::View)
    }
    /// The host's exact grant (it never clamps a request): what this viewer
    /// asked for after negotiation, e.g. without line scrolling on a host
    /// whose input executor cannot scroll by lines.
    pub fn granted_capabilities(&self) -> fr_core::input_submission::Capabilities {
        self.input.capabilities()
    }
    /// The original grant's display bounds, in signed host desktop pixels.
    /// Coordinate metadata only: this does not grant input or refresh a view.
    /// Every action still passes the ordinary authority, ticket and age checks.
    pub const fn granted_input_bounds(&self) -> fr_core::input::InputBounds {
        self.viewport.bounds()
    }
    /// Content-free evidence from this original input owner. A local automation
    /// precondition cannot substitute a decoder receipt or renew old source age.
    /// The ordinary action path still rechecks authority and tickets at encoding
    /// and transport submission; this sample itself grants nothing.
    pub fn input_observation(
        &mut self,
    ) -> Result<(fr_core::input::InputView, fr_wire::presented::Sample), Error> {
        let at = self.check()?;
        self.input.send_limit(at)?;
        let sample = self.input.presented_sample(at)?;
        Ok((self.input.input_view(), sample))
    }
    /// Current input view and the original owner's absolute send deadline.
    /// Native composition uses this only to bound local availability. It cannot
    /// renew a ticket or replace the ordinary encoding/submission checks.
    pub fn input_capture_context(
        &mut self,
    ) -> Result<(fr_core::input::InputView, ClientInstant), Error> {
        let at = self.check()?;
        let (until, _) = self.input.send_limit(at)?;
        Ok((self.input.input_view(), until))
    }
    /// Immutable receipt identity, excluding the bearer input ticket.
    pub fn input_result_binding(&self) -> fr_wire::input_result::ResultBinding {
        self.input.binding()
    }
    /// Stale-view suspensions of this grant's input so far and their total
    /// duration in microseconds, the current one included (plan 21: time
    /// spent with input suspended by stale view). Counts only, no content.
    pub fn suspension_totals(&self) -> (u32, u64) {
        let at = now(&self.session.cx).unwrap_or(0);
        self.input.suspension_totals(ClientInstant(at))
    }
    /// Captured local events dropped as obsolete because they aged past
    /// their dispatch bound (fr-1r40). Counts only, no content.
    pub fn input_dropped_aged(&self) -> u64 {
        self.events.as_ref().map_or(0, events::Receiver::dropped)
    }
    /// Captured local events dropped because a stale view suspended input
    /// (plan 11.3), with a refused press's later release or repeat. Counts
    /// only, no content.
    pub fn input_dropped_suspended(&self) -> u64 {
        self.events.as_ref().map_or(0, events::Receiver::suspended)
    }
    pub fn control(&self) -> ViewerControl {
        self.control.clone()
    }
    pub fn is_closed(&self) -> bool {
        self.control.is_stopped() || self.session.is_closed()
    }
    pub fn pending_send(&self) -> bool {
        self.pending.is_some()
    }
    pub fn pending_actions(&self) -> usize {
        self.input.pending_actions()
    }
    pub fn last_result(&self) -> Option<ResultEvent> {
        self.last_result
    }
    pub fn close(&mut self) {
        self.fence_input();
        self.session.close();
    }
    fn check_inner(&mut self) -> Result<ClientInstant, Error> {
        if self.is_closed() {
            // Preserve ordinary closed-input refusal while retaining an
            // observation deadline failure sampled by an independent native
            // handle before the session task could run again.
            return match self.session.check() {
                Err(error @ (super::Error::Expired | super::Error::Clock)) => {
                    Err(Error::Session(error))
                }
                _ => Err(Error::Closed),
            };
        }
        self.session.check()?;
        self.microphone
            .maintain(&mut self.session.transport)
            .map_err(Error::Microphone)?;
        self.files.check_pending().map_err(Error::Files)?;
        self.channels
            .viewer_routes(&self.session.transport)
            .map_err(Error::Input)?;
        if let Some(media) = &self.media {
            if self.channels.recovering() {
                media
                    .retiring_viewer_routes(&self.session.transport)
                    .map_err(Error::Media)?;
            } else {
                media.check(&self.session.transport).map_err(Error::Media)?;
            }
        }
        let t = ClientInstant(now(&self.session.cx)?);
        self.input.maintenance_deadline(t)?;
        let ready = self.input.tick(t)?;
        self.publish_text_context(ready, t)?;
        self.abandon_if_suspended(t)?;
        if self.control.input_fenced() {
            // Retire captured payloads and never-admitted bytes, retaining the
            // original action ledger for terminal receipts/unknown effects.
            self.events = None;
            self.pending = None;
        }
        if let Some(events) = &mut self.events {
            let input = &self.input;
            events
                .expire(t, &|held| match held {
                    events::Held::Key(key) => input.holds_key(key),
                    events::Held::Button(button) => input.holds_button(button),
                })
                .map_err(Error::Capture)?;
        }
        if let Some(pending) = self.pending.as_ref().filter(|p| t.0 >= p.until) {
            if pending.unsent != Unsent::Pointer {
                return Err(Error::Unsent(pending.limit));
            }
            // A pointer position is replaceable state: it is dropped, never
            // sent late. The host already tolerates missing pointer datagrams,
            // and every button and scroll action carries its own position.
            // Keys, buttons, text, scrolls and held-state snapshots still end
            // control: dropping one could leave a press without its release.
            self.pending = None;
        }
        Ok(t)
    }
    /// A stale view suspended input (plan 11.3): the one record the transport
    /// never admitted is returned to the input owner, never sent late and never
    /// expired as a failure. The host never saw it.
    fn abandon_if_suspended(&mut self, at: ClientInstant) -> Result<(), Error> {
        if self.input.suspended_since().is_some() {
            self.publish_text_context(false, at)?;
            if let Some(pending) = self.pending.take() {
                self.input
                    .abandon_unsent(pending.unsent)
                    .map_err(Error::View)?;
            }
        }
        Ok(())
    }
    fn check(&mut self) -> Result<ClientInstant, Error> {
        let result = self.check_inner();
        if result.is_err() {
            self.close();
        }
        result
    }
    fn slot(&mut self) -> Result<ClientInstant, Error> {
        let t = self.check()?;
        if self.control.input_fenced() {
            return Err(Error::Closed);
        }
        if self.pending.is_some() {
            return Err(Error::Backpressure);
        }
        self.input.view_deadline(t)?;
        Ok(t)
    }
    /// Queue the exact original bytes; failure before encoding consumes no ID.
    /// Backpressure after encoding is internal, never an instruction to retry
    /// the same action by generating fresh credentials or sequence positions.
    pub fn action(&mut self, action: Action<'_>) -> Result<Encoded, Error> {
        let t = self.slot()?;
        if self.input.pointer_mode_pending() {
            return Err(Error::Backpressure);
        }
        let (until, limit) = self.input.send_limit(t)?;
        let mut p = Pending {
            bytes: [0; MAX_INPUT_RECORD_BYTES],
            len: 0,
            until: until.0,
            limit,
            unsent: Unsent::Pointer,
        };
        let result = self.input.action(action, &mut p.bytes, t)?;
        p.len = result.bytes;
        p.unsent = Unsent::Action(result.sequence);
        self.pending = Some(p);
        self.note_action(&action, t);
        Ok(result)
    }
    pub fn pointer(&mut self, position: DesktopPoint) -> Result<Encoded, Error> {
        let t = self.slot()?;
        if self.input.pointer_mode_pending() {
            return Err(Error::Backpressure);
        }
        let (until, limit) = self.input.send_limit(t)?;
        let mut p = Pending {
            bytes: [0; MAX_INPUT_RECORD_BYTES],
            len: 0,
            until: until.0,
            limit,
            unsent: Unsent::Pointer,
        };
        let result = self.input.pointer(position, &mut p.bytes, t)?;
        p.len = result.bytes;
        self.pending = Some(p);
        self.note_pointer(position, t);
        Ok(result)
    }
    /// Actual platform snapshots only. One pending slot preserves their ordering
    /// relative to key/button transitions; an expired ticket does not bar releases.
    pub fn reconcile_held(
        &mut self,
        observed: HeldState,
    ) -> Result<Option<EncodedHeldState>, Error> {
        let t = self.slot()?;
        let until = self.input.view_deadline(t)?.0;
        let mut p = Pending {
            bytes: [0; MAX_INPUT_RECORD_BYTES],
            len: 0,
            until,
            // Held-state snapshots are bounded by the view alone.
            limit: fr_client::input::presentation::SendLimit::View,
            unsent: Unsent::Pointer,
        };
        let Some(result) = self.input.reconcile_held(observed, &mut p.bytes, t)? else {
            return Ok(None);
        };
        p.len = result.bytes;
        p.unsent = Unsent::Held(result.sequence);
        self.pending = Some(p);
        Ok(Some(result))
    }
    /// A completion token from the actual receiver/decoder is not visibility.
    pub fn decoded(&mut self, frame: DecodedFrame, submitted: bool) -> Result<(), Error> {
        let t = self.check()?;
        let result = self.input.decoded(frame, submitted, t).map_err(Error::View);
        if self.input.stopped().is_some() {
            self.close();
        }
        result
    }
    /// Only the qualified platform presentation path may confirm this frame.
    pub fn visible(&mut self, frame: u64) -> Result<ViewEvidence, Error> {
        let t = self.check()?;
        let result = self.input.visible(frame, t).map_err(Error::View);
        if self.input.stopped().is_some() {
            self.close();
        }
        result
    }
    /// Results already retained from this original authenticated feedback stream
    /// remain interpretable after closure. No network, retry or rollback occurs.
    pub fn retained_result(
        &mut self,
        bytes: &[u8],
        at: ClientInstant,
    ) -> Result<ResultEvent, Error> {
        if !self.is_closed() {
            return Err(Error::WrongBinding);
        }
        let result = self.input.result(bytes, at)?;
        self.last_result = Some(result);
        Ok(result)
    }
    fn send(&mut self) -> Result<(), Error> {
        let t = self.check_inner()?;
        let cx = &self.session.cx;
        let q = &mut self.session.transport;
        if let Some(until) = self.input.control_response_deadline() {
            // Copy only one bounded response: the final transport callback must
            // be able to recheck the mutable view owner immediately before send.
            let mut bytes = [0; fr_wire::authority::OBSERVATION_RESPONSE_BYTES + 16];
            if let Some(response) = self.input.pending_control_response(t)? {
                bytes.copy_from_slice(response);
                let view = std::cell::Cell::new(None);
                match q.send(
                    cx,
                    Route::Stream(self.session.routes.outbound),
                    &bytes,
                    until.0,
                    || maintenance_gate(&mut self.input, &self.control, cx, &view),
                ) {
                    Ok(()) => self.input.control_response_sent(ClientInstant(now(cx)?))?,
                    Err(quic::Error::Backpressure) => {}
                    Err(e) => return Err(gated(e, view.take())),
                }
            }
        }
        if self.control.input_fenced() {
            self.pending = None;
            return Ok(());
        }
        if let Some(p) = &self.pending {
            let view = std::cell::Cell::new(None);
            let admission = {
                // Both checks are synchronous and run in this serialized owner.
                // Keep the final input check inside transport admission, after
                // allocation, without turning a per-record refusal into a
                // connection-authority refusal.
                let input = std::cell::RefCell::new(self.input.as_mut());
                self.channels.send_prepared(
                    cx,
                    q,
                    &p.bytes[..p.len],
                    p.until,
                    || maintenance_gate(&mut input.borrow_mut(), &self.control, cx, &view),
                    || {
                        // The native close can race this final, per-record
                        // admission after its encoding/allocation. Refuse only
                        // this never-admitted input; keep terminal I/O alive.
                        if self.control.input_fenced() {
                            return Err(Error::Closed);
                        }
                        let t = ClientInstant(now(cx)?);
                        input
                            .borrow_mut()
                            .view_deadline(t)
                            .map(|_| ())
                            .map_err(Error::View)
                    },
                )
            };
            match admission {
                Ok(quic::SendAdmission::Accepted) => self.pending = None,
                Ok(quic::SendAdmission::Refused(Error::Closed))
                    if self.control.input_fenced() && !self.control.is_stopped() =>
                {
                    self.pending = None;
                }
                Ok(quic::SendAdmission::Refused(error)) => {
                    if self.input.suspended_since().is_some() && self.input.stopped().is_none() {
                        self.abandon_if_suspended(t)?;
                    } else if !matches!(
                        error,
                        Error::View(presentation::Error::Input(input::Error::NoPresentedView))
                    ) || self.input.stopped().is_some()
                    {
                        return Err(error);
                    }
                    // A visibility gap keeps exactly this one unsent record,
                    // with its original bytes, sequence and exclusive deadline.
                }
                Err(input_quic::Error::Transport(quic::Error::Backpressure)) => {}
                // Its deadline passed between the check and this send, and
                // admission refused it before taking any of it: drop a pointer
                // position exactly as the check above would have.
                Err(input_quic::Error::Transport(quic::Error::Expired))
                    if p.unsent == Unsent::Pointer && !q.is_closed() =>
                {
                    self.pending = None;
                }
                // Suspended between the check and this send: admission refused
                // it (all or nothing), so it was never admitted either.
                Err(_) if self.input.suspended_since().is_some() && !self.control.is_stopped() => {
                    self.abandon_if_suspended(t)?;
                }
                Err(e) => {
                    return Err(match (e, view.take()) {
                        (input_quic::Error::Transport(quic::Error::Unauthorized), Some(view)) => {
                            Error::View(view)
                        }
                        (e, _) => Error::Input(e),
                    });
                }
            }
        }
        Ok(())
    }
    #[allow(clippy::too_many_lines)]
    fn step(
        &mut self,
        result: &mut impl FnMut(ResultEvent),
        other: &mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
    ) -> Result<(), Error> {
        self.service_microphone()?;
        // Complete or retire only a proven final Files exchange before a
        // generic receive can frame its early payload/reset under handshake rules.
        self.files
            .prepare_pending_receive(&mut self.session.transport, || {
                maintenance_gate(
                    &mut self.input,
                    &self.control,
                    &self.session.cx,
                    &std::cell::Cell::new(None),
                )
            })
            .map_err(Error::Files)?;
        self.service_clipboard()?;
        self.check_inner()?;
        self.clock
            .receive(&mut self.session.transport, |_, _| Ok(Disposition::Blocked))
            .map_err(Error::Clock)?;
        self.clock
            .service(&mut self.session.transport)
            .map_err(Error::Clock)?;
        let sample = self
            .clock
            .correlation(&mut self.session.transport)
            .map_err(Error::Clock)?
            .ok_or(Error::ClockNotReady)?;
        if sample.received_at_us() != self.clock_at {
            self.input
                .synchronize(sample, ClientInstant(now(&self.session.cx)?))?;
            self.clock_at = sample.received_at_us();
        }
        let t = ClientInstant(now(&self.session.cx)?);
        let ready = self.input.tick(t)?;
        self.publish_text_context(ready, t)?;
        if ready || self.input.suspended_since().is_some() {
            // A compositor gap holds local events without encoding them. A
            // genuine suspension still consumes/refuses them as before, so
            // input captured on a stale view is never replayed on recovery.
            self.dispatch_captured()?;
        }
        self.send()?;
        let (_, feedback, _) = self
            .channels
            .viewer_routes(&self.session.transport)
            .map_err(Error::Input)?;
        // The original native job may still retain media after recovery has
        // begun. Its old progress is obsolete even before take_media_for_recovery
        // moves the owner; it must never refresh this grant's input evidence.
        let progress = self
            .media
            .as_ref()
            .filter(|_| !self.channels.recovering())
            .map(|media| {
                media
                    .progress_route(&self.session.transport)
                    .map(|route| (route, media.limits()))
            })
            .transpose()
            .map_err(Error::Media)?;
        let inbound = self.session.routes.inbound;
        let control_binding = fr_wire::authority::Binding {
            channel: inbound.binding,
            session: self.session.opened.binding.remote_session,
        };
        let cx = self.session.cx.clone();
        let files = &self.files;
        let clipboard = &self.clipboard;
        let clipboard_setup = &self.clipboard_setup;
        let microphone = &self.microphone;
        let ticket_profile = self.channels.ticket_profile();
        let input = &mut self.input;
        let clock = &mut self.clock;
        let last_result = &mut self.last_result;
        let mut failure = None;
        let receive = self.session.step(&mut |route, bytes| {
            // The first clock-only pass may stop at another record on this
            // ordered stream. Keep the SAME clock owner in the combined pass:
            // the session transferred it here when this grant was installed.
            match clock.dispatch_record(route, bytes) {
                Ok(Some(disposition)) => return Ok(disposition),
                Ok(None) => {}
                Err(error) => {
                    failure = Some(Error::Clock(error));
                    return Err(());
                }
            }
            if files.owns(route, bytes)
                || clipboard.as_ref().is_some_and(|c| c.owns_inbound(route))
                || clipboard_setup.owns(route, bytes)
                || microphone.owns(route, bytes)
            {
                return Ok(Disposition::Blocked);
            }
            let kind = bytes.get(6..8);
            if route == Route::Stream(inbound)
                && kind == Some(&(Kind::LeaseRevoked as u16).to_be_bytes())
            {
                // Fence immediately, before another record/captured action or
                // renewal send. Operation's existing teardown stops native
                // capture and drops unsent bytes without erasing input receipts.
                failure = Some(match input.accept_lease_revoked(bytes, control_binding) {
                    Ok(revoked) => Error::LeaseRevoked(revoked),
                    Err(error) => Error::View(error),
                });
                return Err(());
            }
            let t = ClientInstant(now(&cx).map_err(|e| {
                failure = Some(Error::Session(e));
            })?);
            let event = if route == Route::Stream(inbound)
                && kind == Some(&(Kind::Challenge as u16).to_be_bytes())
            {
                match input.accept_control_challenge(bytes, t) {
                    Ok(()) => return Ok(Disposition::Consumed),
                    Err(presentation::Error::Input(input::Error::Control(
                        fr_client::authority::Error::Backpressure,
                    ))) => return Ok(Disposition::Blocked),
                    Err(e) => Err(e),
                }
            } else if route == Route::Stream(feedback) {
                if kind == Some(&(Kind::InputTicket as u16).to_be_bytes()) {
                    let accepted = match ticket_profile {
                        fr_wire::input_ticket::Profile::Legacy => {
                            input.accept_ticket(bytes, sample, t)
                        }
                        fr_wire::input_ticket::Profile::Authority => {
                            input.accept_authority_ticket(bytes, sample, t)
                        }
                        fr_wire::input_ticket::Profile::Readiness => {
                            input.accept_readiness_ticket(bytes, sample, t)
                        }
                    };
                    match accepted {
                        Ok(()) | Err(presentation::Error::Input(input::Error::TicketExpired)) => {
                            return Ok(Disposition::Consumed);
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    match input.result(bytes, t) {
                        Ok(event) => {
                            *last_result = Some(event);
                            result(event);
                            return Ok(Disposition::Consumed);
                        }
                        Err(e) => Err(e),
                    }
                }
            } else {
                let disposition = other(route, bytes)?;
                if let Some((progress, limits)) = progress
                    && disposition == Disposition::Consumed
                    && route == Route::Stream(progress)
                    && kind == Some(&(Kind::Progress as u16).to_be_bytes())
                {
                    match input.progress(bytes, &limits, t) {
                        Ok(())
                        | Err(presentation::Error::Media(fr_media::freshness::Error::Obsolete)) => {
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    return Ok(disposition);
                }
            };
            event.map(|()| Disposition::Consumed).map_err(|e| {
                failure = Some(Error::View(e));
            })
        });
        if let Some(e) = failure {
            return Err(e);
        }
        receive?;
        self.service_microphone()?;
        self.service_clipboard()?;
        self.send()?;
        // One bounded bulk turn follows input, clock and authority servicing.
        self.service_files()?;
        self.check_inner().map(|_| ())
    }
    /// Run during idle as well as packet/UI activity. Observation responses,
    /// measured clock refresh, control replies, input and receipts share the
    /// original connection. `other` must admit media to bounded existing owners,
    /// never block on a codec. Progress becomes input evidence ONLY if that
    /// receiver accepted the exact progress record (Consumed, not Blocked).
    pub fn drive<'a>(
        &'a mut self,
        wait: Duration,
        mut result: impl FnMut(ResultEvent) + 'a,
        mut other: impl FnMut(Route, &[u8]) -> Result<Disposition, ()> + 'a,
    ) -> impl Future<Output = Result<(), Error>> + 'a {
        let operation = Operation {
            viewer: self,
            complete: false,
        };
        async move {
            let mut operation = operation;
            if wait > Duration::from_millis(100) {
                return Err(Error::Session(super::Error::InvalidConfiguration));
            }
            operation.viewer.reconcile_acknowledgements().await?;
            // Check the file setup horizon without sampling the input clock.
            // Clipboard permission/service advances that same input clock, so
            // tick's timestamp must be obtained AFTER clipboard servicing.
            operation
                .viewer
                .files
                .check_pending()
                .map_err(Error::Files)?;
            operation.viewer.service_microphone()?;
            operation.viewer.service_clipboard()?;
            operation.viewer.check_inner()?;
            // The source-age bound follows this path's measured round trip.
            let rtt = operation.viewer.session.transport.smoothed_rtt_us();
            operation
                .viewer
                .input
                .follow_path_rtt(rtt)
                .map_err(Error::View)?;
            // Visibility gates INPUT admission, not the connection carrying
            // renewal, revocation, receipts, clock and media. Keep servicing
            // those while a compositor candidate awaits its callback. The
            // pending input slot and captured events are fenced in `step`/`send`.
            operation.viewer.step(&mut result, &mut other)?;
            let viewer = &mut *operation.viewer;
            let cx = &viewer.session.cx;
            let t = ClientInstant(now(cx)?);
            let mut until = input_deadline(&mut viewer.input, t)?
                .0
                .min(viewer.session.deadline());
            if let Some(p) = &viewer.pending {
                until = until.min(p.until);
            }
            if let Some(d) = viewer.input.control_response_deadline() {
                until = until.min(d.0);
            }
            if let Some(d) = viewer.session.responder.response_deadline() {
                until = until.min(d.0);
            }
            if let Some(deadline) = viewer.files.deadline_us() {
                until = until.min(deadline);
            }
            if let Some(deadline) = viewer.clipboard_setup.deadline_us() {
                until = until.min(deadline);
            }
            if let Some(deadline) = viewer.microphone.deadline_us() {
                until = until.min(deadline);
            }
            let current = now(cx)?;
            let remaining = match until.checked_sub(current) {
                Some(remaining) => remaining,
                // A view that lapsed since `until` was taken is a suspension
                // with a later bound now; only a deadline that really passed
                // ends the session. Otherwise finish this turn without waiting.
                None => match expired(viewer, current) {
                    Some(error) => return Err(error),
                    None => 0,
                },
            };
            let cx = &viewer.session.cx;
            let view = std::cell::Cell::new(None);
            viewer
                .session
                .transport
                .drive_local(cx, wait.min(Duration::from_micros(remaining)), || {
                    viewer.microphone.permits_io()
                        && viewer.files.permits_io()
                        && viewer
                            .clipboard
                            .as_ref()
                            .is_none_or(crate::clipboard_quic::Bridge::permits_io)
                        && viewer.clipboard_setup.permits_io()
                        && maintenance_gate(&mut viewer.input, &viewer.control, cx, &view)
                })
                .await
                .map_err(|e| gated(e, view.take()))?;
            viewer.step(&mut result, &mut other)?;
            operation.complete = true;
            Ok(())
        }
    }

    /// Read only already-queued ACK evidence before synchronous optional-owner
    /// and input maintenance. The original control/view gate is mandatory and
    /// no input, clipboard, file, or microphone payload is sent by this turn.
    pub(super) async fn reconcile_acknowledgements(&mut self) -> Result<(), Error> {
        if self.is_closed() {
            return Err(Error::Closed);
        }
        let view = std::cell::Cell::new(None);
        let cx = self.session.cx.clone();
        let result = self
            .session
            .reconcile_acknowledgements(|| {
                self.microphone.permits_io()
                    && self.files.permits_io()
                    && self
                        .clipboard
                        .as_ref()
                        .is_none_or(crate::clipboard_quic::Bridge::permits_io)
                    && self.clipboard_setup.permits_io()
                    && maintenance_gate(&mut self.input, &self.control, &cx, &view)
            })
            .await;
        match result {
            Err(super::Error::Transport(error)) => Err(gated(error, view.take())),
            result => result.map_err(Error::Session),
        }
    }
}
fn permitted(input: &mut PresentedInput, control: &ViewerControl, cx: &Cx) -> bool {
    gate(input, control, cx, &std::cell::Cell::new(None))
}
/// The view gate records WHY it refused, so a stale view that the transport
/// meets first is not reported as a bare authorization failure.
fn gate(
    input: &mut PresentedInput,
    control: &ViewerControl,
    cx: &Cx,
    view: &std::cell::Cell<Option<presentation::Error>>,
) -> bool {
    if control.is_stopped() {
        return false;
    }
    let Ok(t) = now(cx) else {
        return false;
    };
    match input.view_deadline(ClientInstant(t)) {
        Ok(_) => true,
        // Suspended by a stale view (plan 11.3): the session's own I/O (media,
        // presented reports, renewals) continues. No input record is sent:
        // new ones are refused and the unsent one is abandoned, never admitted.
        Err(_) if input.suspended_since().is_some() && input.stopped().is_none() => true,
        Err(error) => {
            view.set(Some(error));
            false
        }
    }
}
/// Session maintenance uses the original view's deadline during a compositor
/// gap, or the fixed suspension deadline after a genuine source lapse. Neither
/// proves the candidate visible, creates a ticket, or permits input submission.
fn maintenance_gate(
    input: &mut PresentedInput,
    control: &ViewerControl,
    cx: &Cx,
    view: &std::cell::Cell<Option<presentation::Error>>,
) -> bool {
    if control.is_stopped() {
        return false;
    }
    let Ok(t) = now(cx) else {
        return false;
    };
    match input.maintenance_deadline(ClientInstant(t)) {
        Ok(_) => true,
        Err(error) => {
            view.set(Some(error));
            false
        }
    }
}
/// The previous view deadline remains binding during a compositor gap. A
/// genuine stale view instead uses its existing bounded suspension lifetime.
fn input_deadline(input: &mut PresentedInput, t: ClientInstant) -> Result<ClientInstant, Error> {
    input.maintenance_deadline(t).map_err(Error::View)
}
/// Which local deadline has passed at `current`, if any: the view (its owner
/// reports why), the session's host-silence bound, else a pending record or
/// response. The view bound is the maintenance deadline `drive` uses: a
/// suspension within its limit has not expired, and a view that lapsed after
/// `drive` took its bound has become one. Naming the view from
/// `view_deadline`, which refuses while suspended, turned a record expiry
/// during a suspension into an unnamed `ViewSuspended` end
/// (`native_session_failed` at 40 ms RTT, 5% loss).
fn expired(viewer: &mut ControlledViewer, current: u64) -> Option<Error> {
    if let Err(view) = viewer.input.maintenance_deadline(ClientInstant(current)) {
        return Some(Error::View(view));
    }
    if current >= viewer.session.deadline() {
        return Some(Error::Session(super::Error::Expired));
    }
    let passed = |deadline: Option<u64>| deadline.is_some_and(|at| current >= at);
    if passed(viewer.pending.as_ref().map(|p| p.until))
        || passed(viewer.input.control_response_deadline().map(|at| at.0))
        || passed(viewer.session.responder.response_deadline().map(|at| at.0))
    {
        return Some(Error::Expired);
    }
    // The setup horizon may pass after the turn's initial pending check but
    // before its wait is bounded. Let the original file owner retain and name
    // that cause before Operation's teardown cancels unfinished attachments.
    if passed(viewer.files.deadline_us())
        && let Err(error) = viewer.files.check_pending()
    {
        return Some(Error::Files(error));
    }
    (passed(viewer.clipboard_setup.deadline_us()) || passed(viewer.microphone.deadline_us()))
        .then_some(Error::Expired)
}
/// Only this viewer's own view-gate refusal is relabelled. The transport checks
/// its identity/lifetime gate first, so an identity refusal leaves `view` empty.
fn gated(error: quic::Error, view: Option<presentation::Error>) -> Error {
    match (error, view) {
        (quic::Error::Unauthorized, Some(view)) => Error::View(view),
        (error, _) => Error::Session(error.into()),
    }
}
impl Drop for ControlledViewer {
    fn drop(&mut self) {
        self.close();
    }
}
struct Operation<'a> {
    viewer: &'a mut ControlledViewer,
    complete: bool,
}
impl Drop for Operation<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.viewer.close();
        }
    }
}

#[cfg(test)]
pub(super) mod tests;

#[test]
fn inline_viewer_owners_fit_composed_native_service_stacks() {
    // A full native suite on ordinary test-thread stacks exposed aborts while
    // moving the inline session/input owners through nested async completions.
    assert!(std::mem::size_of::<ControlledViewer>() <= 16 * 1024);
    assert!(std::mem::size_of::<super::streaming::StreamingViewer>() <= 20 * 1024);
}
