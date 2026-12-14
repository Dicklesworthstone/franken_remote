#![forbid(unsafe_code)]
//! Session-facing proxy. Every `PulseAudio` operation, including construction and
//! destruction, belongs to one foreign-work thread, not the session executor.
//! Desktop decoder process custody is retained. iOS's statically linked Opus
//! decoder lives only on this worker; its destructor completes before worker
//! exit can release the single admission slot. This is not a codec sandbox.
use super::{Report, Selected, end_reason, now};
use fr_client::audio::AudioVolumeControl;
use fr_client::audio::output::{
    AudioEnd as ViewerAudioEnd, AudioOutput as ViewerAudioOutput,
    OutputRefused as ViewerAudioRefused,
};
use fr_client::input::ClientInstant;
use fr_core::audio::{AudioDirection, AudioGeneration, MAX_OPUS_PAYLOAD_BYTES};
use fr_wire::audio::{self as wire, AudioConfiguration};
#[cfg(not(target_os = "ios"))]
use std::path::PathBuf;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const PACKETS: usize = 8;
const RECORD_BYTES: usize = wire::AUDIO_PACKET_OVERHEAD + MAX_OPUS_PAYLOAD_BYTES;
// A periodically refreshed observation snapshot, NOT an input lease. A stopped
// or expired snapshot cannot be revived. Drop/end/reset synchronously fence it.
const PERMISSION_US: u64 = 100_000;
const STALL_US: u64 = 250_000;
const TICK: Duration = Duration::from_millis(1);
const CLEANUP: Duration = Duration::from_secs(2);
// One absolute setup budget, including original-owner retirement. Starting the
// replacement thread or accepting its reply cannot restart this clock.
const SETUP_US: u64 = 2_000_000;
const ACK_PENDING: u8 = 0;
const ACK_ACCEPTED: u8 = 1;
type Ack = [u8; wire::AUDIO_CONFIGURED_RECORD_BYTES];

// An uninterruptible foreign call must not allow reconnects to accumulate
// abandoned threads/devices. Only proven native/child cleanup releases this slot.
static WORKER_SLOT: OnceLock<Arc<AtomicBool>> = OnceLock::new();

#[derive(Clone, Copy)]
#[repr(u8)]
enum Fault {
    Native = 1,
    Stalled,
    Permission,
    Acknowledgement = 5,
    Expired,
    Setup,
    #[cfg(target_os = "macos")]
    Selection,
}
fn reason(code: u8) -> &'static str {
    match code {
        2 => "audio_output_worker_stalled",
        3 => "audio_output_permission_expired",
        5 => "audio_output_acknowledgement_failed",
        6 => "audio_output_late",
        7 => "audio_output_setup_timeout",
        #[cfg(target_os = "macos")]
        8 => "audio_output_selection_unavailable",
        _ => "audio_output_failed",
    }
}
impl From<super::Failure> for Fault {
    fn from(failure: super::Failure) -> Self {
        match failure {
            super::Failure::Expired => Self::Expired,
            super::Failure::Native => Self::Native,
            #[cfg(target_os = "macos")]
            super::Failure::Selection => Self::Selection,
        }
    }
}

struct Shared {
    /// Exact outer session attempt. UI close/hide can fence native work even
    /// while the session executor or a previous worker callback is stalled.
    external_stop: Arc<AtomicBool>,
    stopped: AtomicBool,
    until: AtomicU64,
    progress: AtomicU64,
    fault: AtomicU8,
    ack: AtomicU8,
    submitted: AtomicU64,
    retired: AtomicBool,
}
impl Shared {
    #[cfg(test)]
    fn new(now: u64) -> Self {
        Self::with_stop(now, Arc::new(AtomicBool::new(false)))
    }
    fn with_stop(now: u64, external_stop: Arc<AtomicBool>) -> Self {
        Self {
            external_stop,
            stopped: AtomicBool::new(false),
            until: AtomicU64::new(0),
            progress: AtomicU64::new(now),
            fault: AtomicU8::new(0),
            ack: AtomicU8::new(ACK_PENDING),
            submitted: AtomicU64::new(0),
            retired: AtomicBool::new(false),
        }
    }
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }
    fn is_stopped(&self) -> bool {
        if self.external_stop.load(Ordering::Acquire) {
            self.stop();
        }
        self.stopped.load(Ordering::Acquire)
    }
    fn fail(&self, fault: Fault) {
        let _ = self
            .fault
            .compare_exchange(0, fault as u8, Ordering::AcqRel, Ordering::Acquire);
        self.stop();
    }
    fn live_at(&self, now: u64) -> bool {
        !self.is_stopped() && now < self.until.load(Ordering::Acquire)
    }
    fn authorize_at(&self, now: u64) -> Result<(), ViewerAudioRefused> {
        if self.is_stopped() {
            return Err(ViewerAudioRefused);
        }
        let old = self.until.load(Ordering::Acquire);
        let Some(until) = now.checked_add(PERMISSION_US) else {
            self.fail(Fault::Permission);
            return Err(ViewerAudioRefused);
        };
        if old != 0 && now >= old {
            self.fail(Fault::Permission);
            return Err(ViewerAudioRefused);
        }
        if now.saturating_sub(self.progress.load(Ordering::Acquire)) >= STALL_US {
            self.fail(Fault::Stalled);
            return Err(ViewerAudioRefused);
        }
        self.until.store(until, Ordering::Release);
        if self.is_stopped() {
            return Err(ViewerAudioRefused);
        }
        Ok(())
    }
}

// Fixed-size records make the inbox byte bound independent of allocator capacity:
// PACKETS * size_of::<Packet>(), plus one producer and one worker-local packet.
struct Packet {
    arrived: ClientInstant,
    len: usize,
    bytes: [u8; RECORD_BYTES],
}
impl Packet {
    fn new(bytes: &[u8], arrived: ClientInstant) -> Result<Self, ViewerAudioRefused> {
        if bytes.len() > RECORD_BYTES {
            return Err(ViewerAudioRefused);
        }
        let mut packet = Self {
            arrived,
            len: bytes.len(),
            bytes: [0; RECORD_BYTES],
        };
        packet.bytes[..bytes.len()].copy_from_slice(bytes);
        Ok(packet)
    }
}
struct Job {
    shared: Arc<Shared>,
    packets: SyncSender<Packet>,
    replies: Receiver<Ack>,
    thread: Arc<JoinHandle<()>>,
    acknowledged: bool,
    counted: Rc<Cell<u64>>,
    fault_counted: Rc<Cell<bool>>,
}
impl Job {
    fn spawn(
        slot: &Arc<AtomicBool>,
        shared: Arc<Shared>,
        work: impl FnOnce(&Shared, Receiver<Packet>, SyncSender<Ack>) -> bool + Send + 'static,
    ) -> Result<Self, ViewerAudioRefused> {
        slot.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| ViewerAudioRefused)?;
        let (packets, inbox) = mpsc::sync_channel(PACKETS);
        let (replies, outbox) = mpsc::sync_channel(1);
        let worker = shared.clone();
        let worker_slot = slot.clone();
        let thread = thread::Builder::new()
            .name("fr-audio-output".into())
            .spawn(move || {
                let mut exit = Exit {
                    shared: worker,
                    slot: worker_slot,
                    clean: false,
                };
                exit.clean = work(&exit.shared, inbox, replies);
            });
        let Ok(thread) = thread else {
            slot.store(false, Ordering::Release);
            return Err(ViewerAudioRefused);
        };
        Ok(Self {
            shared,
            packets,
            replies: outbox,
            thread: Arc::new(thread),
            acknowledged: false,
            counted: Rc::default(),
            fault_counted: Rc::default(),
        })
    }
    fn stop(&self) {
        self.shared.stop();
        self.thread.thread().unpark();
    }
}

/// The same original worker after the session drops its output proxy. This
/// owner can fence it and retain final committed output while native cleanup
/// completes. A different attempt gets a different handle.
#[derive(Clone)]
pub struct Retirement {
    current: Rc<RefCell<Option<Retiring>>>,
    /// Terminal for the entire original output, including metadata accepted
    /// before its first native worker exists. Epoch reset never clears this.
    stopped: Rc<Cell<bool>>,
    report: Rc<RefCell<Report>>,
}
#[derive(Clone)]
struct Retiring {
    shared: Arc<Shared>,
    thread: Arc<JoinHandle<()>>,
    counted: Rc<Cell<u64>>,
    fault_counted: Rc<Cell<bool>>,
}
impl Retirement {
    fn new(report: Rc<RefCell<Report>>) -> Self {
        Self {
            current: Rc::default(),
            stopped: Rc::default(),
            report,
        }
    }
    fn track(&self, job: &Job) {
        *self.current.borrow_mut() = Some(Retiring {
            shared: job.shared.clone(),
            thread: job.thread.clone(),
            counted: job.counted.clone(),
            fault_counted: job.fault_counted.clone(),
        });
        if self.stopped.get() {
            job.stop();
        }
    }
    fn collect(&self) {
        let current = self.current.borrow();
        let Some(worker) = current.as_ref() else {
            return;
        };
        let submitted = worker.shared.submitted.load(Ordering::Acquire);
        let mut report = self.report.borrow_mut();
        report.submitted = report
            .submitted
            .saturating_add(submitted.saturating_sub(worker.counted.replace(submitted)));
        let fault = worker.shared.fault.load(Ordering::Acquire);
        if fault != 0 && !worker.fault_counted.replace(true) {
            report.failed_generation(reason(fault), fault == Fault::Expired as u8);
        }
    }
    pub fn stop(&self) {
        self.stopped.set(true);
        if let Some(worker) = self.current.borrow().as_ref() {
            worker.shared.stop();
            worker.thread.thread().unpark();
        }
    }
    pub fn is_complete(&self) -> bool {
        self.collect();
        self.current.borrow().as_ref().is_none_or(|worker| {
            worker.thread.is_finished() && worker.shared.retired.load(Ordering::Acquire)
        })
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        self.stop(); // Never join or run a foreign destructor on the session thread.
    }
}
struct Exit {
    shared: Arc<Shared>,
    slot: Arc<AtomicBool>,
    clean: bool,
}
impl Drop for Exit {
    fn drop(&mut self) {
        self.shared.stop();
        if self.clean {
            self.shared.retired.store(true, Ordering::Release);
            self.slot.store(false, Ordering::Release);
        } else {
            // Panic/unknown cleanup deliberately poisons admission for this CLI.
            self.shared.fail(Fault::Native);
        }
    }
}

pub struct Output {
    external_stop: Arc<AtomicBool>,
    selected: Selected,
    #[cfg(not(target_os = "ios"))]
    image: Option<PathBuf>,
    job: Option<Job>,
    pending: Option<NativeConfig>,
    setup_until: Option<ClientInstant>,
    current: Option<(u32, AudioConfiguration)>,
    last: Option<AudioGeneration>,
    ended: bool,
    report: Rc<RefCell<Report>>,
    volume: AudioVolumeControl,
    cleanup: Retirement,
}
impl Output {
    /// Explicitly selected iOS playback on one original session attempt.
    /// No Audio Session, Audio Queue or codec opens on the calling executor.
    /// The caller permanently sets `external_stop` on hide, replacement or
    /// close; a later session requires a different stop gate and complete
    /// original queue/decoder/thread retirement.
    #[cfg(target_os = "ios")]
    pub fn ios_with_stop(
        report: Rc<RefCell<Report>>,
        volume: AudioVolumeControl,
        external_stop: Arc<AtomicBool>,
    ) -> Self {
        let mut output = Self::selected(Selected {}, report, volume);
        output.external_stop = external_stop;
        output
    }
    #[cfg(target_os = "macos")]
    pub fn macos(report: Rc<RefCell<Report>>, volume: AudioVolumeControl) -> Self {
        Self::macos_with_sink(None, report, volume)
    }
    /// Keep the exact local output UID for every generation on this attempt.
    #[cfg(target_os = "macos")]
    pub fn macos_with_sink(
        sink: Option<String>,
        report: Rc<RefCell<Report>>,
        volume: AudioVolumeControl,
    ) -> Self {
        Self::selected(Selected { sink }, report, volume)
    }
    #[cfg(target_os = "linux")]
    pub fn new(
        server: PathBuf,
        sink: Option<String>,
        report: Rc<RefCell<Report>>,
        volume: AudioVolumeControl,
    ) -> Self {
        Self::selected(Selected { server, sink }, report, volume)
    }
    /// Select the installed Windows decoder without opening a device or codec.
    /// Shells with an independent session stop gate use `windows_with_stop`.
    #[cfg(windows)]
    pub fn windows(report: Rc<RefCell<Report>>, volume: AudioVolumeControl) -> Self {
        let mut output = Self::selected(Selected {}, report, volume);
        output.image = super::super::decoder_image();
        output
    }
    /// Prepare one Windows attempt without opening a device or codec. The
    /// caller owns this immutable stop gate and the original cleanup witness.
    #[cfg(windows)]
    pub fn windows_with_stop(
        image: PathBuf,
        report: Rc<RefCell<Report>>,
        volume: AudioVolumeControl,
        external_stop: Arc<AtomicBool>,
    ) -> Self {
        let mut output = Self::selected(Selected {}, report, volume);
        output.image = image.is_absolute().then_some(image);
        output.external_stop = external_stop;
        output
    }
    fn selected(
        selected: Selected,
        report: Rc<RefCell<Report>>,
        volume: AudioVolumeControl,
    ) -> Self {
        Self {
            external_stop: Arc::new(AtomicBool::new(false)),
            selected,
            // The Windows shell supplies its exact preflighted sibling path.
            // Do not inspect the filesystem on the session authority thread.
            #[cfg(windows)]
            image: None,
            #[cfg(not(any(windows, target_os = "ios")))]
            image: super::super::decoder_image(),
            job: None,
            pending: None,
            setup_until: None,
            current: None,
            last: None,
            ended: false,
            cleanup: Retirement::new(report.clone()),
            report,
            volume,
        }
    }
    fn is_stopped(&self) -> bool {
        if self.external_stop.load(Ordering::Acquire) {
            self.cleanup.stop();
        }
        self.cleanup.stopped.get()
    }
    fn account(&mut self) {
        if let Some(job) = &self.job {
            self.cleanup.track(job);
            self.cleanup.collect();
            let fault = job.shared.fault.load(Ordering::Acquire);
            if fault == 0 && self.current.is_some() && !job.shared.is_stopped() {
                self.report.borrow_mut().recovered();
            }
        }
    }
    pub fn retirement(&self) -> Retirement {
        if let Some(job) = &self.job {
            self.cleanup.track(job);
        }
        self.cleanup.clone()
    }
    fn account_retired(&mut self) -> bool {
        if self.job.as_ref().is_some_and(|job| {
            !job.thread.is_finished() || !job.shared.retired.load(Ordering::Acquire)
        }) {
            return false;
        }
        // Retirement makes the worker's final PCM and fault stores stable. It
        // can finish after configure's first snapshot but before this check.
        self.account();
        true
    }
    fn authorize(&self, live: &mut dyn FnMut() -> bool) -> Result<(), ViewerAudioRefused> {
        let job = self.job.as_ref().ok_or(ViewerAudioRefused)?;
        if self.is_stopped() || !live() || self.is_stopped() {
            job.stop();
            return Err(ViewerAudioRefused);
        }
        job.shared.authorize_at(now().0)?;
        job.thread.thread().unpark();
        Ok(())
    }
    /// A newer offer owns one metadata slot while the fenced worker drains.
    /// No old permission is renewed and no native/device owners overlap. The
    /// spawn operation lets custody tests use real bounded threads separately
    /// from native playback qualification.
    fn start_pending(
        &mut self,
        spawn: impl FnOnce(Arc<Shared>, NativeConfig) -> Result<Job, ViewerAudioRefused>,
    ) -> Result<bool, ViewerAudioRefused> {
        self.check_setup()?;
        if self.pending.is_none() {
            return Ok(true);
        }
        if !self.account_retired() {
            return Ok(false);
        }
        self.check_setup()?;
        let config = self.pending.take().ok_or(ViewerAudioRefused)?;
        let shared = Arc::new(Shared::with_stop(now().0, self.external_stop.clone()));
        let job = spawn(shared, config).inspect_err(|_| {
            self.report
                .borrow_mut()
                .absent("audio_output_worker_unavailable");
        })?;
        self.job = Some(job);
        self.cleanup
            .track(self.job.as_ref().ok_or(ViewerAudioRefused)?);
        if self.is_stopped() {
            return Err(ViewerAudioRefused);
        }
        // Cleanup can publish the old worker's final committed-PCM count.
        // Only submissions beyond this stable boundary can prove recovery.
        self.report.borrow_mut().begin_generation();
        Ok(true)
    }
    fn check_setup(&mut self) -> Result<(), ViewerAudioRefused> {
        if self.is_stopped() {
            self.pending = None;
            self.setup_until = None;
            return Err(ViewerAudioRefused);
        }
        if self.setup_until.is_some_and(|until| now() >= until) {
            if self.pending.take().is_some() {
                self.report
                    .borrow_mut()
                    .failed_generation(reason(Fault::Setup as u8), false);
            } else if let Some(job) = &self.job {
                job.shared.fail(Fault::Setup);
            }
            self.setup_until = None;
            return Err(ViewerAudioRefused);
        }
        Ok(())
    }
}
impl ViewerAudioOutput for Output {
    fn configure(
        &mut self,
        binding: u32,
        offer: AudioConfiguration,
    ) -> Result<(), ViewerAudioRefused> {
        self.account();
        if self.is_stopped()
            || self.ended
            || self.current.is_some()
            || binding == 0
            || offer.direction != AudioDirection::Downlink
            || self.last.is_some_and(|last| offer.generation <= last)
            || offer.validate().is_err()
        {
            return Err(ViewerAudioRefused);
        }
        #[cfg(not(target_os = "ios"))]
        let image = self.image.clone().ok_or(ViewerAudioRefused)?;
        let setup_until = ClientInstant(now().0.checked_add(SETUP_US).ok_or(ViewerAudioRefused)?);
        let config = NativeConfig {
            selected: self.selected.clone(),
            #[cfg(not(target_os = "ios"))]
            image,
            binding,
            offer,
            volume: self.volume.clone(),
            setup_until,
        };
        self.pending = Some(config);
        self.setup_until = Some(setup_until);
        self.last = Some(offer.generation);
        self.current = Some((binding, offer));
        self.report.borrow_mut().begin_generation();
        Ok(())
    }
    fn service(
        &mut self,
        live: &mut dyn FnMut() -> bool,
        acknowledge: &mut dyn FnMut(&[u8]) -> Result<(), ViewerAudioRefused>,
    ) -> Result<(), ViewerAudioRefused> {
        self.account();
        if self.is_stopped() {
            self.pending = None;
            self.setup_until = None;
            return Err(ViewerAudioRefused);
        }
        if self.current.is_none() {
            return Ok(()); // Cleanup is owned by the worker, not renewed here.
        }
        if !live() {
            self.pending = None;
            self.setup_until = None;
            if let Some(job) = &self.job {
                job.stop();
            }
            return Err(ViewerAudioRefused);
        }
        if !self.start_pending(|shared, config| {
            let slot = WORKER_SLOT
                .get_or_init(|| Arc::new(AtomicBool::new(false)))
                .clone();
            Job::spawn(&slot, shared, move |shared, packets, replies| {
                native(config, shared, &packets, &replies)
            })
        })? {
            return Ok(());
        }
        self.authorize(live)?;
        let setup_until = self.setup_until;
        let job = self.job.as_mut().ok_or(ViewerAudioRefused)?;
        match job.replies.try_recv() {
            Ok(record) => {
                if setup_until.is_some_and(|until| now() >= until) {
                    job.shared.fail(Fault::Setup);
                    return Err(ViewerAudioRefused);
                }
                if job.acknowledged || !job.shared.live_at(now().0) || !live() {
                    job.shared.fail(Fault::Acknowledgement);
                    return Err(ViewerAudioRefused);
                }
                if acknowledge(&record).is_err() {
                    job.shared.fail(Fault::Acknowledgement);
                    return Err(ViewerAudioRefused);
                }
                // Session custody releases the worker's one reply. Actual
                // transport acceptance is reported separately below; frd does
                // not deliver any packets until that admission succeeds.
                job.acknowledged = true;
                if setup_until.is_some_and(|until| now() >= until) {
                    job.shared.fail(Fault::Setup);
                    return Err(ViewerAudioRefused);
                }
                if !live() || !job.shared.live_at(now().0) {
                    job.stop();
                    return Err(ViewerAudioRefused);
                }
                job.shared.ack.store(ACK_ACCEPTED, Ordering::Release);
                job.thread.thread().unpark();
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                job.shared.fail(Fault::Native);
                return Err(ViewerAudioRefused);
            }
        }
        Ok(())
    }
    fn configuration_admitted(
        &mut self,
        binding: u32,
        offer: AudioConfiguration,
    ) -> Result<(), ViewerAudioRefused> {
        self.check_setup()?;
        if self.current != Some((binding, offer))
            || self.pending.is_some()
            || self
                .job
                .as_ref()
                .is_none_or(|job| !job.acknowledged || !job.shared.live_at(now().0))
        {
            return Err(ViewerAudioRefused);
        }
        self.setup_until = None;
        self.report.borrow_mut().acknowledged = true;
        Ok(())
    }
    fn receive(
        &mut self,
        bytes: &[u8],
        live: &mut dyn FnMut() -> bool,
    ) -> Result<(), ViewerAudioRefused> {
        let arrived = now();
        let (binding, offer) = self.current.ok_or(ViewerAudioRefused)?;
        // A stop is never enqueued behind media, even when the inbox is full.
        if let Ok(stop) = wire::decode_stop(bytes, binding) {
            if stop.direction == offer.direction && stop.generation == offer.generation {
                self.ended(ViewerAudioEnd::Host(stop.reason));
                return Ok(());
            }
            return Err(ViewerAudioRefused);
        }
        self.authorize(live)?;
        let job = self.job.as_ref().ok_or(ViewerAudioRefused)?;
        let valid = wire::decode_packet(bytes, binding).is_ok_and(|packet| {
            job.acknowledged
                && packet.direction == offer.direction
                && packet.generation == offer.generation
                && packet.payload.len() <= usize::try_from(offer.max_packet_bytes).unwrap_or(0)
                && u32::from(packet.duration_samples) <= offer.max_decoded_samples
        });
        if !valid {
            job.shared.fail(Fault::Native);
            return Err(ViewerAudioRefused);
        }
        let packet = Packet::new(bytes, arrived)?;
        match job.packets.try_send(packet) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                // This optional datagram never entered worker custody. Keep
                // the eight original records/arrivals, discard only this one,
                // and let the existing finite jitter/PLC policy handle loss.
                // A full inbox is not permission to restart an audio epoch.
                let mut report = self.report.borrow_mut();
                report.dropped_packets = report.dropped_packets.saturating_add(1);
            }
            Err(TrySendError::Disconnected(_)) => {
                job.shared.fail(Fault::Native);
                return Err(ViewerAudioRefused);
            }
        }
        job.thread.thread().unpark();
        Ok(())
    }
    fn ended(&mut self, end: ViewerAudioEnd) {
        if let Some(job) = &self.job {
            job.stop();
        }
        self.current = None;
        self.pending = None;
        self.setup_until = None;
        self.ended = true;
        self.account();
        self.report.borrow_mut().absent(end_reason(end));
    }
    fn reset(&mut self) {
        if let Some(job) = &self.job {
            job.stop();
        }
        self.current = None;
        self.pending = None;
        self.setup_until = None;
        self.account();
        let mut report = self.report.borrow_mut();
        report.resets = report.resets.saturating_add(1);
        report.begin_generation();
        // Keep the original job until its thread AND decoder have retired.
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        self.cleanup.stop();
        self.current = None;
        self.account();
    }
}

struct NativeConfig {
    selected: Selected,
    #[cfg(not(target_os = "ios"))]
    image: PathBuf,
    binding: u32,
    offer: AudioConfiguration,
    volume: AudioVolumeControl,
    setup_until: ClientInstant,
}
// The only wait in the acknowledgement bridge is on the foreign-work thread.
// PulsePlayout::acknowledge cannot return success until the session accepted its
// exact bytes. Cancellation and the ORIGINAL setup deadline still fence it.
fn forward_ack(
    shared: &Shared,
    setup_until: ClientInstant,
    replies: &SyncSender<Ack>,
    bytes: &[u8],
    progress: &mut super::AckProgress<'_>,
) -> Result<(), ViewerAudioRefused> {
    let record: Ack = bytes.try_into().map_err(|_| ViewerAudioRefused)?;
    if now() >= setup_until {
        shared.fail(Fault::Setup);
        return Err(ViewerAudioRefused);
    }
    if !shared.live_at(now().0) || replies.try_send(record).is_err() {
        return Err(ViewerAudioRefused);
    }
    let until = ClientInstant(now().0.saturating_add(PERMISSION_US)).min(setup_until);
    while shared.live_at(now().0) && now() < until {
        if shared.ack.load(Ordering::Acquire) == ACK_ACCEPTED {
            return Ok(());
        }
        // Keep the same native speaker clock and bounded startup silence alive
        // while the session handles the reply. This never admits media or
        // refreshes either the permission window or the original setup bound.
        progress().map_err(|error| {
            shared.fail(super::Failure::from(error).into());
            ViewerAudioRefused
        })?;
        if !shared.live_at(now().0) || now() >= until {
            break;
        }
        thread::park_timeout(TICK);
    }
    shared.fail(if now() >= setup_until {
        Fault::Setup
    } else {
        Fault::Acknowledgement
    });
    Err(ViewerAudioRefused)
}
fn native(
    config: NativeConfig,
    shared: &Shared,
    packets: &Receiver<Packet>,
    replies: &SyncSender<Ack>,
) -> bool {
    let report = Rc::new(RefCell::new(Report::default()));
    let mut output = super::Output::selected(config.selected, report.clone(), config.volume);
    #[cfg(not(target_os = "ios"))]
    {
        output.image = Some(config.image);
    }
    let result = (|| {
        // configure() cannot receive the observation callback. Wait for the first
        // session service turn instead of assuming creation grants permission.
        while shared.until.load(Ordering::Acquire) == 0 {
            if shared.is_stopped() {
                return Err(ViewerAudioRefused);
            }
            if now() >= config.setup_until {
                shared.fail(Fault::Setup);
                return Err(ViewerAudioRefused);
            }
            thread::park_timeout(TICK);
        }
        if !shared.live_at(now().0) {
            return Err(ViewerAudioRefused);
        }
        if now() >= config.setup_until {
            shared.fail(Fault::Setup);
            return Err(ViewerAudioRefused);
        }
        output.configure(config.binding, config.offer)?;
        loop {
            if shared.is_stopped() {
                return Ok(());
            }
            if !shared.live_at(now().0) {
                shared.fail(Fault::Permission);
                return Err(ViewerAudioRefused);
            }
            if !report.borrow().acknowledged && now() >= config.setup_until {
                shared.fail(Fault::Setup);
                return Err(ViewerAudioRefused);
            }
            output.service_with_ack(&mut || shared.live_at(now().0), &mut |bytes, progress| {
                forward_ack(shared, config.setup_until, replies, bytes, progress)
            })?;
            shared.progress.store(now().0, Ordering::Release);
            shared
                .submitted
                .store(report.borrow().submitted, Ordering::Release);
            for _ in 0..PACKETS {
                match packets.try_recv() {
                    Ok(packet) => output.receive_at(
                        &packet.bytes[..packet.len],
                        packet.arrived,
                        &mut || shared.live_at(now().0),
                    )?,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
            thread::park_timeout(TICK);
        }
    })();
    // A service turn may submit fresh PCM before a later operation fails. Its
    // committed output must still be counted, even when the turn returned Err.
    shared
        .submitted
        .store(report.borrow().submitted, Ordering::Release);
    if result.is_err() && !shared.is_stopped() {
        shared.fail(output.failure.unwrap_or(super::Failure::Native).into());
    }
    shared.stop();
    // All foreign cleanup stays here. On timeout, the process-wide slot remains
    // unavailable instead of permitting an unbounded population of leaked owners.
    let until = Instant::now() + CLEANUP;
    output.ended(ViewerAudioEnd::Local);
    while matches!(output.stage, super::Stage::Stopping(_)) && Instant::now() < until {
        let _ = output.service(&mut || false, &mut |_| Err(ViewerAudioRefused));
        thread::park_timeout(TICK);
    }
    output.reset();
    #[cfg(not(target_os = "ios"))]
    let retirement = output.retirement.clone();
    #[cfg(any(target_os = "macos", target_os = "ios", windows))]
    let device_retirement = output.device_retirement.clone();
    drop(output);
    #[cfg(not(target_os = "ios"))]
    while retirement.as_ref().is_some_and(|r| !r.is_complete()) {
        if Instant::now() >= until {
            return false;
        }
        thread::park_timeout(TICK);
    }
    #[cfg(any(target_os = "macos", target_os = "ios", windows))]
    while device_retirement.as_ref().is_some_and(|r| !r.is_complete()) {
        if Instant::now() >= until {
            return false;
        }
        thread::park_timeout(TICK);
    }
    true
}

#[cfg(test)]
#[path = "threaded/tests.rs"]
mod tests;
