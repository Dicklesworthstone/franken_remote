//! Explicit, optional playback on one separately ticketed WSS connection.
//!
//! The local source profile and original observation remain immutable. This
//! adapter owns only admission, bounded WSS custody and cumulative receiver
//! credit; the production AudioSource/AudioRing/AudioLane own actual capture,
//! Opus chronology and configuration acknowledgement.
use super::*;
use crate::media::shared_publisher::{AudioFeed, AudioProfile, AudioSource};
use asupersync::io::split_owned;
use fr_wire::{
    audio as canonical,
    negotiation::browser::audio as wire,
    receiver_pressure::{self, ChannelRole},
};
use subtle::ConstantTimeEq;

pub(super) const SOCKET_LANE: usize = 2;
const CHANNEL_BINDING: u32 = 3;
const ATTACH_US: u64 = 3_000_000;
const INBOUND_RECORD_US: u64 = 1_000_000;

pub(super) struct Owner {
    state: Mutex<State>,
    retirement: Arc<Mutex<Option<Retirement>>>,
    closed: AtomicBool,
    active: AtomicBool,
    reaping: AtomicBool,
    reaped: AtomicBool,
    parked: Mutex<Option<Waker>>,
}
struct State {
    profile: Option<AudioProfile>,
    grant: Option<wire::Grant>,
    attached: bool,
    feed: Option<AudioFeed>,
    credit: Option<ReceiverCreditWindow>,
}
impl Owner {
    pub(super) fn new(playback: AudioPlayback) -> Self {
        Self {
            state: Mutex::new(State {
                profile: Some(playback.profile),
                grant: None,
                attached: false,
                feed: None,
                credit: None,
            }),
            retirement: playback.retirement,
            closed: AtomicBool::new(false),
            active: AtomicBool::new(false),
            reaping: AtomicBool::new(false),
            reaped: AtomicBool::new(false),
            parked: Mutex::new(None),
        }
    }
    pub(super) fn check(&self) -> io::Result<()> {
        if self.closed.load(Ordering::Acquire) {
            Err(failed())
        } else {
            Ok(())
        }
    }
    fn poll_check(&self, task: &mut Context<'_>) -> io::Result<()> {
        let old = self
            .parked
            .lock()
            .map_err(|_| failed())?
            .replace(task.waker().clone());
        drop(old);
        self.check()
    }
    pub(super) fn attached(&self) -> bool {
        !self.closed.load(Ordering::Acquire) && self.state.lock().is_ok_and(|state| state.attached)
    }
    pub(super) fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(feed) = &state.feed {
                feed.close_browser();
            }
            state.profile.take();
            drop(state);
            let waker = self
                .parked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }
    pub(super) fn has_cleanup(&self) -> bool {
        self.closed.load(Ordering::Acquire)
            && !self.reaped.load(Ordering::Acquire)
            && !self.reaping.load(Ordering::Acquire)
            && !self.active.load(Ordering::Acquire)
    }
    /// Called by the original control writer only after first video decode.
    /// Waiting for video does not create audio demand or launch a worker.
    pub(super) fn offer(&self, ingress: &BrowserIngress, session: &Session) -> io::Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        let now = session.check()?;
        let running = session.state.lock().map_err(|_| failed())?.running;
        if !running {
            return Ok(());
        }
        let grant = {
            let mut state = self.state.lock().map_err(|_| failed())?;
            self.check()?;
            if let Some(grant) = state.grant {
                if !state.attached && now >= grant.deadline_us {
                    return Err(expired());
                }
                return Ok(());
            }
            let ticket = ingress
                .policy
                .issue_auxiliary_ticket(
                    session.binding.remote_session,
                    AuxiliaryChannelRole::AudioDownlink,
                    session.peer.addresses().peer.ip(),
                    HostInstant::from_micros(now),
                )
                .map_err(|_| failed())?;
            let (byte_allowance, packet_allowance) =
                allowance(session.selection.limits.per_viewer_compressed_bytes())?;
            let grant = wire::Grant {
                parent: session.binding,
                channel_binding: CHANNEL_BINDING,
                ticket: browser::attachment::Ticket(*ticket.as_bytes()),
                deadline_us: now.checked_add(ATTACH_US).ok_or_else(expired)?,
                byte_allowance,
                packet_allowance,
                credit_epoch: 1,
            };
            let credit = ReceiverCreditWindow::new(
                grant.credit_epoch,
                grant.byte_allowance,
                u64::from(grant.packet_allowance),
            )
            .map_err(|_| failed())?;
            state.grant = Some(grant);
            state.credit = Some(credit);
            grant
        };
        session.enqueue(
            2,
            encode_attachment(wire::Attachment::Ticket(grant), session)?,
        )
    }
    fn expected(&self) -> io::Result<wire::Grant> {
        self.check()?;
        self.state
            .lock()
            .map_err(|_| failed())?
            .grant
            .ok_or_else(failed)
    }
    fn claim(
        &self,
        ingress: &BrowserIngress,
        session: &Session,
        peer: &Lease,
        grant: wire::Grant,
    ) -> io::Result<(AudioProfile, AudioFeed)> {
        let now = session.check()?;
        let mut state = self.state.lock().map_err(|_| failed())?;
        self.check()?;
        if state.attached
            || state.profile.is_none()
            || state
                .grant
                .is_none_or(|original| !same_grant(original, grant))
            || now >= grant.deadline_us
        {
            return Err(failed());
        }
        // The handle cannot capture anything. Actual AudioSource construction
        // happens only after this role-specific one-use ticket was consumed.
        let feed = AudioFeed::browser(session.control.clone(), grant.channel_binding)
            .map_err(|_| failed())?;
        ingress
            .policy
            .consume_auxiliary_ticket(
                Some(&grant.ticket.0),
                session.binding.remote_session,
                AuxiliaryChannelRole::AudioDownlink,
                peer.addresses().peer.ip(),
                HostInstant::from_micros(now),
            )
            .map_err(|_| failed())?;
        let profile = state.profile.take().ok_or_else(failed)?;
        state.attached = true;
        state.feed = Some(feed.clone());
        // A cleanup owner must wait for this exact future to drop. A missing
        // launch receipt while worker startup is pending is not exit evidence.
        self.active.store(true, Ordering::Release);
        Ok((profile, feed))
    }
    fn has_packet_credit(&self) -> io::Result<bool> {
        self.check()?;
        Ok(self
            .state
            .lock()
            .map_err(|_| failed())?
            .credit
            .as_ref()
            .ok_or_else(failed)?
            .can_send(wire::PACKET_CHARGE))
    }
    fn reserve_packet(&self) -> io::Result<()> {
        self.check()?;
        self.state
            .lock()
            .map_err(|_| failed())?
            .credit
            .as_mut()
            .ok_or_else(failed)?
            .try_reserve(wire::PACKET_CHARGE)
            .map_err(|_| failed())
    }
    fn pressure(&self, bytes: &[u8], session: &Session) -> io::Result<()> {
        self.check()?;
        let report = receiver_pressure::decode(
            bytes,
            session.binding,
            &session.selection.limits,
            Direction::ViewerToHost,
            Delivery::Reliable,
        )
        .map_err(|_| failed())?;
        // This profile has one fixed resource cost per packet. A report
        // cannot release bytes of one packet and count another as completed.
        if report.released_frames.checked_mul(wire::PACKET_CHARGE) != Some(report.released_bytes)
            || report.queued_items > wire::MAX_PACKETS
            || u64::from(report.queued_items).checked_mul(wire::PACKET_CHARGE)
                != Some(report.queued_bytes)
        {
            return Err(failed());
        }
        let mut state = self.state.lock().map_err(|_| failed())?;
        if !state.attached {
            return Err(failed());
        }
        state
            .credit
            .as_mut()
            .ok_or_else(failed)?
            .apply_wire_pressure(CHANNEL_BINDING, ChannelRole::AudioDown, &report)
            .map_err(|_| failed())?;
        Ok(())
    }
    /// Independent cleanup custody survives cancellation of either socket.
    /// Success means this source future ended AND its original launch receipt
    /// reported exit, never merely that a socket or logical owner was dropped.
    pub(super) async fn retire(&self, cleanup: &Cx) -> io::Result<()> {
        self.close();
        if self.reaped.load(Ordering::Acquire) {
            return Ok(());
        }
        self.reaping
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "original browser audio cleanup is already owned",
                )
            })?;
        let _claim = Reaping(&self.reaping);
        let deadline =
            worker::Deadline::after(cleanup, Duration::from_secs(2)).map_err(|_| failed())?;
        while self.active.load(Ordering::Acquire) {
            wait_cleanup(cleanup, deadline).await?;
        }
        let original = self.retirement.lock().map_err(|_| failed())?.take();
        if let Some(original) = original {
            let mut retained = RetainedRetirement {
                slot: &self.retirement,
                original: Some(original),
                complete: false,
            };
            loop {
                match retained
                    .original
                    .as_mut()
                    .ok_or_else(failed)?
                    .reap(cleanup, deadline)
                    .await
                {
                    Ok(_) => break,
                    Err(worker::Error::ReapPending) => wait_cleanup(cleanup, deadline).await?,
                    Err(_) => return Err(failed()),
                }
            }
            retained.complete = true;
        }
        // No active future can still create a receipt, and the immutable
        // unused profile was dropped by close. Absence now means no launch.
        self.reaped.store(true, Ordering::Release);
        Ok(())
    }
}
struct Reaping<'a>(&'a AtomicBool);
impl Drop for Reaping<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
async fn wait_cleanup(cx: &Cx, deadline: worker::Deadline) -> io::Result<()> {
    cx.checkpoint().map_err(|_| failed())?;
    let now = host_now(cx).map_err(|_| failed())?.as_micros();
    if Time::from_nanos(now.saturating_mul(1000)) >= deadline.time() {
        return Err(expired());
    }
    sleep_until(
        Time::from_nanos(now.saturating_add(5_000).saturating_mul(1000)).min(deadline.time()),
    )
    .await;
    Ok(())
}
fn allowance(available: u64) -> io::Result<(u64, u32)> {
    let packets = (available / wire::PACKET_CHARGE).min(u64::from(wire::MAX_PACKETS));
    if packets == 0 {
        return Err(failed());
    }
    Ok((
        packets
            .checked_mul(wire::PACKET_CHARGE)
            .ok_or_else(failed)?,
        u32::try_from(packets).map_err(|_| failed())?,
    ))
}
fn same_grant(left: wire::Grant, right: wire::Grant) -> bool {
    left.parent == right.parent
        && left.channel_binding == right.channel_binding
        && left.deadline_us == right.deadline_us
        && left.byte_allowance == right.byte_allowance
        && left.packet_allowance == right.packet_allowance
        && left.credit_epoch == right.credit_epoch
        && bool::from(left.ticket.0.ct_eq(&right.ticket.0))
}
fn encode_attachment(message: wire::Attachment, session: &Session) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; wire::GRANT_RECORD_BYTES];
    let length = wire::encode_attachment(
        message,
        session.binding,
        &session.selection.limits,
        &mut bytes,
        Direction::HostToViewer,
        Delivery::Reliable,
    )
    .map_err(|_| failed())?;
    bytes.truncate(length);
    Ok(bytes)
}

pub(super) async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    ingress: &BrowserIngress,
    stream: &mut S,
    req: &http::HttpRequest,
    metadata: &FetchMetadata<'_>,
    peer: Lease,
    sni: Option<&str>,
) -> io::Result<()> {
    let service = ingress.desktop.as_ref().ok_or_else(failed)?;
    // Invalid candidates never close the legitimate optional owner or consume
    // its ticket. The authenticated attachment is the only ownership handoff.
    let first = bounded_startup(
        first_message_auth_duration().min(ingress.startup_budget()),
        async {
            if !ingress
                .validate_ws_upgrade(
                    stream,
                    req,
                    metadata,
                    sni,
                    fr_transport::wss::WssChannelRole::Audio,
                )
                .await?
            {
                return Ok(None);
            }
            let websocket::WsFrame::Binary(bytes) =
                websocket::read_ws_frame(stream, wire::GRANT_RECORD_BYTES, true)
                    .await
                    .map_err(|_| failed())?
            else {
                return Err(failed());
            };
            Ok(Some(bytes))
        },
    )
    .await?;
    let Some(bytes) = first else {
        return Ok(());
    };
    let session = service.session()?;
    if !peer.same_peer(&session.peer).map_err(|_| failed())? {
        return Err(failed());
    }
    let audio = session.audio.as_ref().ok_or_else(failed)?;
    let expected = audio.expected()?;
    let wire::Attachment::Attach(grant) = wire::decode_attachment(
        &bytes,
        session.binding,
        expected.channel_binding,
        &session.selection.limits,
        Direction::ViewerToHost,
        Delivery::Reliable,
    )
    .map_err(|_| failed())?
    else {
        return Err(failed());
    };
    if !same_grant(grant, expected) {
        return Err(failed());
    }
    let (profile, feed) = audio.claim(ingress, &session, &peer, grant)?;
    let guard = Active(Arc::clone(&session));
    let result = session
        .run(
            SOCKET_LANE,
            active(stream, peer, Arc::clone(&session), grant, profile, feed),
        )
        .await;
    // active's production source future has been dropped (aborting its worker)
    // before the guard publishes that no more launch/pull can run.
    drop(guard);
    let cleanup = audio.retire(&session.cleanup).await;
    result.and(cleanup)
}
struct Active(Arc<Session>);
impl Drop for Active {
    fn drop(&mut self) {
        if let Some(audio) = &self.0.audio {
            audio.close();
            audio.active.store(false, Ordering::Release);
        }
    }
}
async fn active<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    peer: Lease,
    session: Arc<Session>,
    grant: wire::Grant,
    profile: AudioProfile,
    feed: AudioFeed,
) -> io::Result<()> {
    let (read, write) = split_owned(stream);
    let mut read = GuardedIo::session(read, peer.clone(), Arc::clone(&session), SOCKET_LANE);
    let mut write = GuardedIo::session(write, peer, Arc::clone(&session), SOCKET_LANE);
    write.until_us = Some(grant.deadline_us);
    let attached = encode_attachment(wire::Attachment::Attached(grant), &session)?;
    let custody = session.begin_write(SOCKET_LANE)?;
    websocket::write_server_binary(&mut write, &attached).await?;
    custody.flushed();
    read.read_budget_us = Some(INBOUND_RECORD_US);
    write.until_us = None;
    let mut source = pin!(AudioSource::new(profile, feed.clone()).serve());
    let mut reader = pin!(read_audio(read, Arc::clone(&session), feed.clone()));
    let mut writer = pin!(write_audio(write, Arc::clone(&session), feed));
    poll_fn(|task| {
        let audio = session.audio.as_ref().ok_or_else(failed)?;
        if let Err(error) = audio.poll_check(task) {
            return Poll::Ready(Err(error));
        }
        if let Poll::Ready(result) = reader.as_mut().poll(task) {
            return Poll::Ready(result);
        }
        if let Poll::Ready(result) = source.as_mut().poll(task) {
            return Poll::Ready(result.map_err(|_| failed()));
        }
        writer.as_mut().poll(task)
    })
    .await
}
async fn read_audio<R: AsyncRead + Unpin>(
    mut read: GuardedIo<R>,
    session: Arc<Session>,
    feed: AudioFeed,
) -> io::Result<()> {
    let mut rate_start = session.check()?;
    let mut count = 0_u32;
    loop {
        // An idle audio reply socket is legitimate during silence. Once ANY
        // byte arrives the immutable record deadline bounds a partial frame.
        read.until_us = None;
        read.alarm = None;
        let frame = websocket::read_ws_frame(&mut read, wire::MAX_RECORD_BYTES, true)
            .await
            .map_err(|_| failed())?;
        let bytes = match frame {
            websocket::WsFrame::Close => return Ok(()),
            websocket::WsFrame::Binary(bytes) => bytes,
            _ => return Err(failed()),
        };
        let now = session.check()?;
        if now.saturating_sub(rate_start) >= 1_000_000 {
            rate_start = now;
            count = 0;
        }
        count = count.checked_add(1).ok_or_else(failed)?;
        if count
            > session
                .selection
                .limits
                .max_control_requests_per_sec()
                .min(128)
        {
            return Err(failed());
        }
        match canonical::record_kind(&bytes) {
            Some(0x0081) => session
                .audio
                .as_ref()
                .ok_or_else(failed)?
                .pressure(&bytes, &session)?,
            Some(0x0061 | 0x0063) => feed.browser_reply(&bytes).map_err(|_| failed())?,
            _ => return Err(failed()),
        }
        if feed.browser_stopped() {
            return Ok(());
        }
        session.pause(1_000).await?;
    }
}
async fn write_audio<W: AsyncWrite + Unpin>(
    mut write: GuardedIo<W>,
    session: Arc<Session>,
    feed: AudioFeed,
) -> io::Result<()> {
    let audio = session.audio.as_ref().ok_or_else(failed)?;
    loop {
        audio.check()?;
        if feed.browser_stopped() {
            return Ok(());
        }
        let record = feed
            .browser_offer(audio.has_packet_credit()?)
            .map_err(|_| failed())?;
        if let Some(record) = record {
            let bytes = if let Some(captured) = record.captured_us() {
                let packet = canonical::decode_packet(record.bytes(), CHANNEL_BINDING)
                    .map_err(|_| failed())?;
                let mut bytes = vec![0; wire::MAX_RECORD_BYTES];
                let length = wire::encode_packet(
                    &packet,
                    CHANNEL_BINDING,
                    captured,
                    captured
                        .checked_add(wire::MAX_PLAYOUT_AGE_US)
                        .ok_or_else(expired)?,
                    &mut bytes,
                )
                .map_err(|_| failed())?;
                bytes.truncate(length);
                // The reservation belongs to the native socket from the first
                // attempted write. Partial/failed frames never refund credit.
                audio.reserve_packet()?;
                bytes
            } else {
                record.bytes().to_vec()
            };
            write.until_us = Some(record.deadline_us());
            let custody = session.begin_write(SOCKET_LANE)?;
            let mut checked = RecordIo {
                write: &mut write,
                feed: &feed,
                id: record.id(),
            };
            websocket::write_server_binary(&mut checked, &bytes).await?;
            custody.flushed();
            feed.browser_record_sent(record.id())
                .map_err(|_| failed())?;
        }
        // Ready work cannot monopolize the executor or manufacture catch-up
        // audio. Credit starvation leaves only the shared, age-bounded ring.
        session.pause(5_000).await?;
    }
}
/// A retained configuration/packet/stop is checked against the exact production
/// lane action on every native submission, including TLS's final flush.
struct RecordIo<'a, W> {
    write: &'a mut W,
    feed: &'a AudioFeed,
    id: u64,
}
impl<W: AsyncWrite + Unpin> AsyncWrite for RecordIo<'_, W> {
    fn poll_write(
        self: Pin<&mut Self>,
        task: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.feed.browser_record_authorized(this.id).is_err() {
            return Poll::Ready(Err(failed()));
        }
        Pin::new(&mut *this.write).poll_write(task, bytes)
    }
    fn poll_flush(self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.feed.browser_record_authorized(this.id).is_err() {
            return Poll::Ready(Err(failed()));
        }
        Pin::new(&mut *this.write).poll_flush(task)
    }
    fn poll_shutdown(self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.feed.browser_record_authorized(this.id).is_err() {
            return Poll::Ready(Err(failed()));
        }
        Pin::new(&mut *this.write).poll_shutdown(task)
    }
}

#[cfg(test)]
mod tests;
