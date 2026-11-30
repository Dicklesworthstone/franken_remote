//! Production native viewer startup and persistent observation control. The
//! caller supplies a TLS-established QUIC connection and a session-local Cx.
//! No windows, decoder, input grant, peer identity or alternative transport are
//! invented here. Application dispatch is synchronous and bounded by `QuicRecords`.
mod closure;
pub(super) mod controlled;
mod observation;
pub(super) mod observer;
pub(super) mod streaming;
use super::{Error, now};
use crate::media::clock::{self, ClockRead, ClockSync};
use asupersync::{cx::Cx, net::quic_native::NativeQuicUdpConnection, types::CancelKind};
use fr_client::{
    authority::{ObservationResponder, observation::ConfirmedObservation},
    input::ClientInstant,
    startup::{ApprovalNotice, Opened, Startup},
};
use fr_media::freshness::{ClockCorrelation, ClockPolicy};
use fr_transport::quic::{
    self, ConnectionBinding, ControlRoutes, Disposition, Policy, QuicRecords, Route,
};
use fr_wire::{
    Kind,
    authority::{self, Message, Scope},
    input::{InputDelivery, InputDirection},
    negotiation::{self, Offer},
};
use observation::ObservationLifetime;
use std::{cell::Cell, fmt, future::Future, sync::Arc, time::Duration};

// Local responsiveness bound only; it can narrow, never renew the separately
// confirmed host observation deadline.
const SILENCE_US: u64 = 3_000_000;

/// Drives the existing shared Startup over the SAME native control pair. One
/// exact record survives backpressure. Drop, cancellation and uncertainty close
/// this session rather than restarting a partly sent negotiation.
pub struct Viewer {
    cx: Cx,
    startup: Option<Startup>,
    transport: Option<QuicRecords>,
    routes: ControlRoutes,
    observation_lifetime: Arc<ObservationLifetime>,
    detached: bool,
}
impl fmt::Debug for Viewer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViewerStartup")
            .field("startup", &self.startup)
            .finish_non_exhaustive()
    }
}
impl Viewer {
    /// Retain the ORIGINAL session's terminal stop before native window/decoder
    /// startup. The same context survives observation and input promotion; this
    /// handle cannot acquire authority, replace a grant, or resume a session.
    pub fn control(&self) -> streaming::StreamingViewerControl {
        streaming::StreamingViewerControl::observing(
            self.cx.clone(),
            self.observation_lifetime.clone(),
        )
    }

    /// Preserve the connector's independent destination lifetime across startup
    /// and every subsequent handoff of the original transport owner.
    pub(crate) fn retain_connection_check(
        &mut self,
        check: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<(), Error> {
        self.transport
            .as_mut()
            .ok_or(Error::Closed)?
            .retain_lifetime_check(&self.cx, check)
            .map_err(Error::from)
    }

    /// The connector retains the consumer and services destination renewal
    /// while this original viewer's terminal packet is attempted. Cancellation
    /// of a shared connection/application context still suppresses the packet.
    pub(crate) fn arm_client_abort(
        &mut self,
        cleanup: &Cx,
        registration: quic::ClientAbortRegistration,
    ) -> Result<(), Error> {
        let control = self.control();
        let transport = self.transport.as_mut().ok_or(Error::Closed)?;
        transport
            .arm_client_abort(cleanup, &transport.binding(), registration, move || {
                control.stop();
            })
            .map_err(Error::from)
    }

    /// TLS/hostname/ALPN verification has already completed in Asupersync. The
    /// chosen endpoint must come from the caller's qualified tailnet connection
    /// path. This does not accept a plaintext socket or enable skip-verification.
    /// `cx` MUST be dedicated to this viewer, not a process-wide context.
    pub fn new(
        cx: Cx,
        native: NativeQuicUdpConnection,
        offer: Offer,
        policy: Policy,
        timeout: Duration,
    ) -> Result<Self, Error> {
        if native.connection().role() != asupersync::net::quic_native::StreamRole::Client {
            return Err(Error::Order);
        }
        let timeout =
            u64::try_from(timeout.as_micros()).map_err(|_| Error::InvalidConfiguration)?;
        let current = now(&cx)?;
        let startup = Startup::new(offer, current, timeout).map_err(Error::ClientStartup)?;
        let observation_lifetime = Arc::new(ObservationLifetime::new(
            cx.clone(),
            startup.deadline_us(),
            current,
        ));
        let (transport, routes) = QuicRecords::bootstrap(native, &cx, policy)?;
        Ok(Self {
            cx,
            startup: Some(startup),
            transport: Some(transport),
            routes,
            observation_lifetime,
            detached: false,
        })
    }
    pub fn approval(&self) -> Option<ApprovalNotice> {
        self.startup.as_ref().and_then(Startup::approval)
    }
    pub fn is_complete(&self) -> bool {
        self.startup.as_ref().is_some_and(Startup::is_complete)
    }
    fn step(&mut self) -> Result<(), Error> {
        let current = now(&self.cx)?;
        let startup = self.startup.as_mut().ok_or(Error::Closed)?;
        let transport = self.transport.as_mut().ok_or(Error::Closed)?;
        startup.tick(current).map_err(Error::ClientStartup)?;
        if startup.is_inspected() || startup.is_listed() {
            return Ok(());
        }
        if transport.receive_ended(self.routes.inbound)? {
            return Err(Error::Closed);
        }
        if startup.is_complete() {
            return Ok(());
        }
        if let Some((binding, maximum)) = startup
            .binding_to_install(current)
            .map_err(Error::ClientStartup)?
        {
            match transport.bind_control(&self.cx, self.routes, binding.id, maximum, || {
                self.cx.checkpoint().is_ok()
            }) {
                Ok(routes) => {
                    self.routes = routes;
                    startup
                        .bound(binding.id, now(&self.cx)?)
                        .map_err(Error::ClientStartup)?;
                }
                Err(quic::Error::Backpressure) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
        let until = startup.deadline_us();
        if let Some(bytes) = startup
            .pending(now(&self.cx)?)
            .map_err(Error::ClientStartup)?
        {
            match transport.send(
                &self.cx,
                Route::Stream(self.routes.outbound),
                bytes,
                until,
                || now(&self.cx).is_ok_and(|n| n < until),
            ) {
                Ok(()) => startup.sent(now(&self.cx)?).map_err(Error::ClientStartup)?,
                Err(quic::Error::Backpressure) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
        if startup.is_complete() {
            return Ok(());
        }
        let consumed = Cell::new(false);
        let mut bytes = [0; negotiation::MAX_RECORD];
        let mut len = 0;
        transport.receive_ready(
            &self.cx,
            || now(&self.cx).is_ok_and(|n| n < until),
            |_| !consumed.get(),
            |route, record| {
                if route != Route::Stream(self.routes.inbound) || record.len() > bytes.len() {
                    return Err(());
                }
                bytes[..record.len()].copy_from_slice(record);
                len = record.len();
                consumed.set(true);
                Ok(Disposition::Consumed)
            },
        )?;
        if consumed.get() {
            startup
                .receive(&bytes[..len], now(&self.cx)?)
                .map_err(Error::ClientStartup)?;
        }
        // Directory listing records are already bounded and ordered by the
        // startup owner; take every ready one now (at most the record bound).
        for _ in 0..fr_wire::directory::MAX_RECORDS {
            if !startup.is_listing() {
                break;
            }
            let consumed = Cell::new(false);
            let mut len = 0;
            transport.receive_ready(
                &self.cx,
                || now(&self.cx).is_ok_and(|n| n < until),
                |_| !consumed.get(),
                |route, record| {
                    if route != Route::Stream(self.routes.inbound) || record.len() > bytes.len() {
                        return Err(());
                    }
                    bytes[..record.len()].copy_from_slice(record);
                    len = record.len();
                    consumed.set(true);
                    Ok(Disposition::Consumed)
                },
            )?;
            if !consumed.get() {
                break;
            }
            startup
                .receive(&bytes[..len], now(&self.cx)?)
                .map_err(Error::ClientStartup)?;
        }
        startup.tick(now(&self.cx)?).map_err(Error::ClientStartup)
    }
    pub fn tick(&mut self) -> Result<(), Error> {
        let result = self.step();
        if result.is_err() {
            self.close();
        }
        result
    }
    /// Guard is installed at CALL time: even dropping an unpolled drive is an
    /// explicit session cancellation, not permission to replay pending startup.
    pub fn drive(&mut self, wait: Duration) -> impl Future<Output = Result<(), Error>> + '_ {
        let guard = StartupDrive {
            viewer: self,
            complete: false,
        };
        async move {
            let mut guard = guard;
            guard.viewer.tick()?;
            if wait > Duration::from_millis(100) {
                return Err(Error::InvalidConfiguration);
            }
            // Even after local completion, BindingAccepted may still be a
            // retained write. Continue pumping the same connection until the
            // caller transfers it to ViewerSession.
            {
                let until = guard
                    .viewer
                    .startup
                    .as_ref()
                    .ok_or(Error::Closed)?
                    .deadline_us();
                let Some(remaining) = until.checked_sub(now(&guard.viewer.cx)?) else {
                    // It passed after the opening `tick`: name it the same way.
                    guard.viewer.tick()?;
                    return Err(Error::Expired);
                };
                let cx = &guard.viewer.cx;
                // `tick`, before and after every drive, reports the deadline
                // typed (`ApprovalUnanswered` while local approval is pending).
                // The transport's gate closes the connection on a refusal, and
                // a late wake can reach it before `tick` does: a 10 ms grace
                // past the deadline still lost on a loaded CI runner. A gate
                // refusal at this client's own deadline IS that deadline, so
                // `tick` names it instead of the bare Unauthorized.
                let refused = Cell::new(false);
                let result = guard
                    .viewer
                    .transport
                    .as_mut()
                    .ok_or(Error::Closed)?
                    .drive_local(cx, wait.min(Duration::from_micros(remaining)), || {
                        let open = now(cx).is_ok_and(|n| n < until);
                        refused.set(!open);
                        open
                    })
                    .await;
                if result.is_err() && refused.get() {
                    guard.viewer.tick()?;
                }
                result?;
                guard.viewer.tick()?;
            }
            guard.complete = true;
            Ok(())
        }
    }
    /// State the largest picture this viewer can show 1:1 (its screen's pixel
    /// width and height) before startup sends its offer, which must already
    /// carry `scaled-picture`. A host that scales then sends pictures that fit
    /// inside; other hosts keep native pictures.
    pub fn state_picture(&mut self, within: (u32, u32)) -> Result<(), Error> {
        let at = now(&self.cx)?;
        self.startup
            .as_mut()
            .ok_or(Error::Closed)?
            .state_picture(within, at)
            .map_err(Error::ClientStartup)
    }
    /// Inspect only the mutually advertised capability intersection and limits.
    /// The original offer must contain the required inspection marker. This
    /// consumes the owner at CALL time, including when its future is unpolled;
    /// it never selects a session, notifies approval, or creates native workers.
    /// Success requires the exact bootstrap `Closed` acknowledgement under the
    /// original startup deadline. Display/approval/hardware readiness is unknown.
    pub fn inspect_capabilities(mut self) -> impl Future<Output = Result<Offer, Error>> {
        let prepared = now(&self.cx).and_then(|at| {
            self.startup
                .as_mut()
                .ok_or(Error::Closed)?
                .begin_inspection(at)
                .map_err(Error::ClientStartup)
        });
        async move {
            prepared?;
            loop {
                // Even if the initial tick receives Closed, drive the same
                // bounded connection once to flush its transport acknowledgement.
                self.drive(Duration::from_millis(10)).await?;
                if self.startup.as_ref().is_some_and(Startup::is_inspected) {
                    let result = self
                        .startup
                        .take()
                        .ok_or(Error::Closed)?
                        .finish_inspection(now(&self.cx)?)
                        .map_err(Error::ClientStartup)?;
                    self.close();
                    return Ok(result);
                }
            }
        }
    }
    /// Ask the host for its tailnet directory (`frd run --directory`): the
    /// original offer must carry the required directory marker
    /// (`fr_client::native::directory_offer`). Consumes the owner at CALL
    /// time, even unpolled. Never selects a session, notifies approval, or
    /// creates native workers. Success is the host's complete listing; a
    /// refusal arrives typed (`DirectoryDisabled`, `DirectoryUnavailable`, or
    /// `RequiredCapability` from a host without the directory).
    pub fn fetch_directory(
        mut self,
    ) -> impl Future<Output = Result<fr_wire::directory::Listing, Error>> {
        let prepared = now(&self.cx).and_then(|at| {
            self.startup
                .as_mut()
                .ok_or(Error::Closed)?
                .begin_directory(at)
                .map_err(Error::ClientStartup)
        });
        async move {
            prepared?;
            loop {
                self.drive(Duration::from_millis(10)).await?;
                if self.startup.as_ref().is_some_and(Startup::is_listed) {
                    let listing = self
                        .startup
                        .take()
                        .ok_or(Error::Closed)?
                        .finish_directory(now(&self.cx)?)
                        .map_err(Error::ClientStartup)?;
                    self.close();
                    return Ok(listing);
                }
            }
        }
    }
    /// Transfer the SAME connection and its retained sends into steady-state
    /// control. `BindingAccepted` has entered transport ownership; it is not a
    /// host acknowledgement, decoded frame, visible desktop or input grant.
    pub fn finish(mut self) -> Result<ViewerSession, Error> {
        self.tick()?;
        if !self.is_complete() {
            return Err(Error::Order);
        }
        let startup = self.startup.take().ok_or(Error::Closed)?;
        let startup_until = startup.deadline_us();
        let opened = startup
            .finish(now(&self.cx)?)
            .map_err(Error::ClientStartup)?;
        let transport = self.transport.take().ok_or(Error::Closed)?;
        let session = ViewerSession::new(
            self.cx.clone(),
            transport,
            self.routes,
            opened,
            startup_until,
            self.observation_lifetime.clone(),
        )?;
        self.detached = true;
        Ok(session)
    }
    pub fn close(&mut self) {
        if self.detached {
            return;
        }
        self.observation_lifetime.stop();
        if let Some(startup) = &mut self.startup {
            startup.close();
        }
        if let Some(transport) = &mut self.transport {
            transport.close();
        }
        self.cx.cancel_fast(CancelKind::User);
    }
}
impl Drop for Viewer {
    fn drop(&mut self) {
        self.close();
    }
}
struct StartupDrive<'a> {
    viewer: &'a mut Viewer,
    complete: bool,
}
impl Drop for StartupDrive<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.viewer.close();
        }
    }
}

/// The live native viewer control loop. Valid observation challenges are handled
/// here; all other records remain with the caller's bounded application handler.
/// There is no implicit media, input, clock or capability acknowledgement.
pub struct ViewerSession {
    cx: Cx,
    transport: QuicRecords,
    connection: ConnectionBinding,
    routes: ControlRoutes,
    opened: Opened,
    responder: ObservationResponder,
    response_nonce: Option<u128>,
    observation: ConfirmedObservation,
    observation_lifetime: Arc<ObservationLifetime>,
    startup_until: u64,
    clock: Option<ClockSync>,
    clock_read: Option<ClockRead>,
    last: u64,
    heard_until: u64,
    closed: bool,
    remote_closed: Option<fr_wire::closure::Closed>,
    failure: Option<Error>,
}
impl ViewerSession {
    /// Retain the ORIGINAL session's terminal stop before native window/decoder
    /// startup. The same context survives observation and input promotion; this
    /// handle cannot acquire authority, replace a grant, or resume a session.
    pub fn control(&self) -> streaming::StreamingViewerControl {
        streaming::StreamingViewerControl::observing(
            self.cx.clone(),
            self.observation_lifetime.clone(),
        )
    }

    /// Begin the one negotiated exchange on this original connection. Subsequent
    /// tick/drive and streaming turns service it, including idle periods. The
    /// policy is local and validated by the existing estimator; it is never
    /// inferred from a heartbeat or a peer-supplied offset.
    pub fn enable_clock_sync(&mut self, policy: ClockPolicy) -> Result<(), clock::Error> {
        self.check().map_err(clock::Error::Startup)?;
        if self.clock.is_some() {
            return Err(clock::Error::Configuration);
        }
        let clock = ClockSync::viewer(
            self.cx.clone(),
            &mut self.transport,
            self.routes,
            self.opened.binding,
            &self.opened.selection,
            policy,
        )?;
        self.retain_clock(&clock)?;
        self.clock = Some(clock);
        Ok(())
    }
    /// Preserve read access while the one original exchange moves into a
    /// control request or controlled viewer. This creates no new clock owner.
    fn retain_clock(&mut self, clock: &ClockSync) -> Result<(), clock::Error> {
        let read = clock.reader(
            &self.transport,
            self.opened.binding,
            self.opened.selection.limits,
        )?;
        if self
            .clock_read
            .as_ref()
            .is_some_and(|old| !old.same_source(&read))
        {
            return Err(clock::Error::ForeignConnection);
        }
        self.clock_read = Some(read);
        Ok(())
    }
    /// The actual bounded measurement, or None before a reply/after expiry.
    /// Reading it does not issue a probe, renew permission or reset its lifetime.
    pub fn clock_correlation(&mut self) -> Result<Option<ClockCorrelation>, clock::Error> {
        self.check().map_err(clock::Error::Startup)?;
        match &self.clock_read {
            Some(clock) => clock.correlation(),
            None => Ok(None),
        }
    }
    fn service_clock(&mut self) -> Result<(), Error> {
        self.check()?;
        if let Some(clock) = &mut self.clock {
            clock
                .service(&mut self.transport)
                .map_err(clock_synchronization)?;
        }
        self.check()
    }

    /// Receive this approved session's display catalog without choosing a
    /// default. The UI explicitly chooses a handle from the received catalog.
    pub fn select_display(
        &mut self,
        timeout: Duration,
    ) -> Result<crate::display_selection::DisplaySelection, crate::display_selection::Error> {
        use crate::display_selection::{DisplaySelection, Error as DisplayError};
        self.check().map_err(|_| DisplayError::Closed)?;
        DisplaySelection::viewer(
            self.cx.clone(),
            &mut self.transport,
            fr_transport::quic::ChannelScope {
                control: self.routes,
                parent: self.opened.binding,
                selection: &self.opened.selection,
            },
            timeout,
        )
    }
    /// Consume a binding offer from this session's authenticated control queue.
    /// The caller's dispatcher retains the bounded bytes and blocks that record
    /// until this method can reserve the actual native streams. It cannot use
    /// another connection or silently enable an unnegotiated channel role.
    pub fn accept_media_channel(
        &mut self,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<fr_transport::quic::MediaChannel, Error> {
        self.check()?;
        let cx = &self.cx;
        let until = self.deadline();
        let expired = Cell::new(None);
        let result = self
            .transport
            .accept_media_channel(
                cx,
                fr_transport::quic::ChannelScope {
                    control: self.routes,
                    parent: self.opened.binding,
                    selection: &self.opened.selection,
                },
                bytes,
                timeout,
                || live_until(cx, until, &expired),
            )
            .map_err(|error| expired.get().unwrap_or(Error::Transport(error)));
        if matches!(result, Err(Error::Transport(quic::Error::Backpressure))) {
            result
        } else {
            self.complete(result)
        }
    }

    fn new(
        cx: Cx,
        transport: QuicRecords,
        routes: ControlRoutes,
        opened: Opened,
        startup_until: u64,
        observation_lifetime: Arc<ObservationLifetime>,
    ) -> Result<Self, Error> {
        let current = now(&cx)?;
        let responder = ObservationResponder::new(
            authority::Binding {
                channel: opened.binding.id,
                session: opened.binding.remote_session,
            },
            opened.selection.limits,
            ClientInstant(current),
        )
        .map_err(Error::ClientRenewal)?;
        let heard_until = current.checked_add(SILENCE_US).ok_or(Error::Clock)?;
        let observation = ConfirmedObservation::new(opened.observation_until_us, current)
            .map_err(observation_error)?;
        let connection = transport.binding();
        let mut this = Self {
            cx,
            transport,
            connection,
            routes,
            opened,
            responder,
            response_nonce: None,
            observation,
            observation_lifetime,
            startup_until,
            clock: None,
            clock_read: None,
            last: current,
            heard_until,
            closed: false,
            remote_closed: None,
            failure: None,
        };
        this.check()?;
        Ok(this)
    }
    pub fn metadata(&self) -> &Opened {
        &self.opened
    }
    /// The original peer's validated final report, retained after local teardown.
    /// This is reported cleanup, not independent native-effect confirmation.
    /// No report remains None; closing a socket cannot invent successful cleanup.
    pub const fn closed_report(&self) -> Option<fr_wire::closure::Closed> {
        self.remote_closed
    }
    pub fn is_closed(&self) -> bool {
        self.closed || self.transport.is_closed()
    }
    pub fn check(&mut self) -> Result<(), Error> {
        let result = (|| {
            if let Some(error) = self.failure {
                return Err(error);
            }
            self.observation_lifetime.check()?;
            if let Some(report) = self.remote_closed {
                return Err(Error::RemoteClosed(report));
            }
            if self.closed
                || !self.transport.is_bound_to(&self.connection)
                || self.transport.is_closed()
                || self.transport.receive_ended(self.routes.inbound)?
            {
                return Err(Error::Closed);
            }
            let current = now(&self.cx)?;
            if current < self.last {
                return Err(Error::Clock);
            }
            if current >= self.heard_until {
                return Err(Error::Expired);
            }
            self.last = current;
            self.responder
                .tick(ClientInstant(current))
                .map_err(Error::ClientRenewal)?;
            self.check_observation(current)
        })();
        self.complete(result)
    }
    fn complete<T>(&mut self, result: Result<T, Error>) -> Result<T, Error> {
        match result {
            Ok(value) => Ok(value),
            Err(error) => {
                let error = *self.failure.get_or_insert(error);
                self.close();
                Err(error)
            }
        }
    }
    fn correlation(&self) -> Result<Option<ClockCorrelation>, Error> {
        self.clock_read
            .as_ref()
            .map(ClockRead::correlation)
            .transpose()
            .map(Option::flatten)
            .map_err(clock_synchronization)
    }
    fn check_observation(&mut self, at: u64) -> Result<(), Error> {
        let clock = self.correlation()?;
        self.observation
            .check(clock, at)
            .map_err(observation_error)?;
        self.observation_lifetime.publish(self.deadline())
    }
    fn deadline(&self) -> u64 {
        observation_deadline(
            &self.observation,
            &self.responder,
            self.startup_until,
            self.heard_until,
        )
    }
    /// Borrow for already-bound media/input/clock owners. Replacement is refused
    /// at the next session check. The session-local Cx must also own their work.
    pub fn io(&mut self) -> Result<(&mut QuicRecords, ControlRoutes), Error> {
        self.check()?;
        Ok((&mut self.transport, self.routes))
    }
    fn send_response(&mut self) -> Result<(), Error> {
        self.check()?;
        let Some(deadline) = self.responder.response_deadline() else {
            return Ok(());
        };
        let until = deadline.0.min(self.deadline());
        let nonce = self.response_nonce.ok_or(Error::Order)?;
        if let Some(bytes) = self
            .responder
            .pending(ClientInstant(now(&self.cx)?))
            .map_err(Error::ClientRenewal)?
        {
            let expired = Cell::new(None);
            match self.transport.send(
                &self.cx,
                Route::Stream(self.routes.outbound),
                bytes,
                until,
                || live_until(&self.cx, until, &expired),
            ) {
                Ok(()) => {
                    let at = now(&self.cx)?;
                    self.responder
                        .sent(ClientInstant(at))
                        .map_err(Error::ClientRenewal)?;
                    let clock = self.correlation()?;
                    self.observation
                        .response_queued(nonce, clock, at)
                        .map_err(observation_error)?;
                    self.response_nonce = None;
                    self.observation_lifetime.publish(self.deadline())?;
                }
                Err(quic::Error::Backpressure) => {}
                Err(e) => return Err(expired.get().unwrap_or(Error::Transport(e))),
            }
        }
        Ok(())
    }
    fn step(
        &mut self,
        other: &mut impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
    ) -> Result<(), Error> {
        self.send_response()?;
        self.service_clock()?;
        let binding = authority::Binding {
            channel: self.opened.binding.id,
            session: self.opened.binding.remote_session,
        };
        let limits = self.opened.selection.limits;
        let cx = &self.cx;
        let inbound = self.routes.inbound;
        let until = self.deadline();
        let mut observation = observation::ObservationReceive {
            cx,
            responder: &mut self.responder,
            response_nonce: &mut self.response_nonce,
            observation: &mut self.observation,
            lifetime: &self.observation_lifetime,
            startup_until: self.startup_until,
            clock: self.clock_read.as_ref(),
            heard_until: &mut self.heard_until,
        };
        let clock = &mut self.clock;
        let terminal = &mut self.remote_closed;
        let expired = Cell::new(None);
        let mut failure = None;
        self.transport
            .receive(
                cx,
                || live_until(cx, until, &expired),
                |route, bytes| {
                    observation.check().map_err(|error| failure = Some(error))?;
                    let result = (|| {
                        if let Some(error) =
                            closure::receive(terminal, route, bytes, inbound, binding, &limits)
                        {
                            failure = Some(error);
                            return Err(());
                        }
                        if let Some(clock) = clock {
                            match clock.dispatch_record(route, bytes) {
                                Ok(Some(disposition)) => return Ok(disposition),
                                Ok(None) => {}
                                Err(error) => {
                                    failure = Some(clock_synchronization(error));
                                    return Err(());
                                }
                            }
                        }
                        if route == Route::Stream(inbound)
                            && bytes.get(6..8) == Some(&(Kind::Challenge as u16).to_be_bytes())
                        {
                            if let Some(disposition) = receive_observation_challenge(
                                &mut observation,
                                bytes,
                                binding,
                                &limits,
                            )
                            .map_err(|error| failure = Some(error))?
                            {
                                return Ok(disposition);
                            }
                        }
                        other(route, bytes)
                    })();
                    if result.is_ok() {
                        // Include a first clock reply handled by this dispatcher
                        // or the original external endpoint before more media.
                        observation.check().map_err(|error| failure = Some(error))?;
                    }
                    result
                },
            )
            .map_err(|e| failure.or(expired.get()).unwrap_or(Error::Transport(e)))?;
        self.send_response()?;
        self.service_clock()?;
        self.check()
    }
    pub fn tick(
        &mut self,
        mut other: impl FnMut(Route, &[u8]) -> Result<Disposition, ()>,
    ) -> Result<(), Error> {
        let result = self.step(&mut other);
        self.complete(result)
    }
    pub fn drive<'a>(
        &'a mut self,
        wait: Duration,
        mut other: impl FnMut(Route, &[u8]) -> Result<Disposition, ()> + 'a,
    ) -> impl Future<Output = Result<(), Error>> + 'a {
        let guard = SessionDrive {
            viewer: self,
            complete: false,
        };
        async move {
            let mut guard = guard;
            let result = async {
                if wait > Duration::from_millis(100) {
                    return Err(Error::InvalidConfiguration);
                }
                guard.viewer.reconcile_acknowledgements(|| true).await?;
                guard.viewer.step(&mut other)?;
                let until = guard.viewer.deadline();
                let cx = &guard.viewer.cx;
                let remaining = until.checked_sub(now(cx)?).ok_or(Error::Expired)?;
                let expired = Cell::new(None);
                guard
                    .viewer
                    .transport
                    .drive_local(cx, wait.min(Duration::from_micros(remaining)), || {
                        live_until(cx, until, &expired)
                    })
                    .await
                    .map_err(|e| expired.get().unwrap_or(Error::Transport(e)))?;
                guard.viewer.step(&mut other)?;
                Ok(())
            }
            .await;
            let result = guard.viewer.complete(result);
            guard.complete = result.is_ok();
            result
        }
    }
    /// ACK-only evidence on this original session, before a caller's ordinary
    /// synchronous send/receive services. No application record is dispatched or
    /// retransmitted, and original silence/response/local permission still fence
    /// any actual socket read. The transport's no-due path samples no additional
    /// application permission before its normal maintenance turn.
    pub(super) fn reconcile_acknowledgements<'a>(
        &'a mut self,
        mut permitted: impl FnMut() -> bool + 'a,
    ) -> impl Future<Output = Result<(), Error>> + 'a {
        let guard = SessionDrive {
            viewer: self,
            complete: false,
        };
        async move {
            let mut guard = guard;
            let result = async {
                guard.viewer.check()?;
                let until = guard.viewer.deadline();
                let cx = &guard.viewer.cx;
                let expired = Cell::new(None);
                guard
                    .viewer
                    .transport
                    .reconcile_acknowledgements_local(cx, || {
                        permitted() && live_until(cx, until, &expired)
                    })
                    .await
                    .map_err(|e| expired.get().unwrap_or(Error::Transport(e)))?;
                guard.viewer.check()?;
                Ok(())
            }
            .await;
            let result = guard.viewer.complete(result);
            guard.complete = result.is_ok();
            result
        }
    }
    pub fn close(&mut self) {
        self.closed = true;
        self.observation_lifetime.stop();
        self.responder.stop();
        if let Some(clock) = &mut self.clock {
            clock.stop();
        }
        self.transport.close();
        self.cx.cancel_fast(CancelKind::User);
    }
}

fn receive_observation_challenge(
    observation: &mut observation::ObservationReceive<'_>,
    bytes: &[u8],
    binding: authority::Binding,
    limits: &fr_core::limits::ProtocolLimits,
) -> Result<Option<Disposition>, Error> {
    match authority::decode(
        bytes,
        binding,
        limits,
        InputDirection::HostToViewer,
        InputDelivery::Reliable,
    ) {
        Ok(Message::Challenge {
            scope: Scope::Observation,
            nonce,
            deadline_micros,
        }) => observation
            .challenge(bytes, nonce, deadline_micros)
            .map(Some),
        // Control challenges keep their distinct lease owner.
        Ok(_) => Ok(None),
        Err(error) => Err(Error::ClientRenewal(fr_client::authority::Error::Wire(
            error,
        ))),
    }
}

fn observation_deadline(
    observation: &ConfirmedObservation,
    responder: &ObservationResponder,
    startup_until: u64,
    heard_until: u64,
) -> u64 {
    let until = observation
        .local_deadline_us()
        .unwrap_or(startup_until)
        .min(heard_until);
    responder
        .response_deadline()
        .map_or(until, |response| until.min(response.0))
}

fn observation_error(error: fr_client::authority::observation::Error) -> Error {
    use fr_client::authority::observation::Error as ObservationError;
    match error {
        ObservationError::InvalidGrant => Error::InvalidConfiguration,
        ObservationError::InvalidChallenge | ObservationError::InvalidState => {
            Error::ClientRenewal(fr_client::authority::Error::StaleChallenge)
        }
        ObservationError::Clock => Error::Clock,
        ObservationError::Expired => Error::Expired,
    }
}
impl Drop for ViewerSession {
    fn drop(&mut self) {
        self.close();
    }
}
struct SessionDrive<'a> {
    viewer: &'a mut ViewerSession,
    complete: bool,
}
impl Drop for SessionDrive<'_> {
    fn drop(&mut self) {
        if !self.complete {
            self.viewer.close();
        }
    }
}

/// `Error::ClockSynchronization` carries no cause (the clock error embeds this
/// error type), so the content-free cause goes to the log: the Windows app
/// keeps it in sessions.log, frd in frd.log.
pub(super) fn clock_synchronization(error: clock::Error) -> Error {
    eprintln!("frd: clock synchronization ended: {error:?}");
    Error::ClockSynchronization
}

// Preserve an actual local silence/response deadline failure through the
// transport's boolean permission callback. The transport evaluates its original
// identity gate first; an identity refusal is never relabelled as a timeout.
fn live_until(cx: &Cx, until: u64, failure: &Cell<Option<Error>>) -> bool {
    match now(cx) {
        Ok(at) if at < until => true,
        Ok(_) => {
            failure.set(Some(Error::Expired));
            false
        }
        Err(error) => {
            failure.set(Some(error));
            false
        }
    }
}

#[cfg(test)]
mod tests;
