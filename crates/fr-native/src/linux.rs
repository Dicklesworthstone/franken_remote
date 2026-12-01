#[path = "decoder_sandbox.rs"]
mod decoder_sandbox;
pub use decoder_sandbox::DecoderSandboxUnavailable;

#[path = "presentation_fit.rs"]
mod presentation_fit;
pub use presentation_fit::FittedFrame;
#[path = "cursor_overlay.rs"]
mod cursor_overlay;
pub use cursor_overlay::{CursorOverlay, Placement as OverlayPlacement};
#[path = "presentation.rs"]
mod presentation;
pub use presentation::PresentationMaintenance;

use crate::NativeError;

use core::{
    ffi::{c_char, c_int, c_ulong, c_void},
    fmt,
    marker::PhantomData,
    ptr::NonNull,
};
use fr_core::{ids::RecoveryGeneration, limits::ProtocolLimits};
use fr_media::{
    access_unit::{EncodedAccessUnit, FrameId, FrameKind},
    config::{CodecConfiguration, ColorInfo, GopPolicy},
    hevc::{HevcGuard, framing::annex_b_to_length_prefixed},
};
use std::{collections::VecDeque, ffi::CString, rc::Rc};

unsafe extern "C" {
    fn fr_native_quiet();
    fn fr_x11_screens_new(display: *const c_char, out: *mut *mut c_void, count: *mut u32) -> c_int;
    fn fr_x11_screens_free(screens: *mut c_void);
    fn fr_x11_screen(
        screens: *mut c_void,
        index: u32,
        root: *mut u64,
        width: *mut u32,
        height: *mut u32,
    ) -> c_int;
    fn fr_x11_screen_select(
        screens: *mut c_void,
        index: u32,
        root: u64,
        width: u32,
        height: u32,
        out: *mut *mut c_void,
    ) -> c_int;
    fn fr_native_avcodec_version() -> u32;
    fn fr_native_compiled_avcodec_version() -> u32;
    fn fr_encoder_new(
        backend: c_int,
        source_width: c_int,
        source_height: c_int,
        w: c_int,
        h: c_int,
        fps: c_int,
        bitrate: c_int,
        opening_bitrate: c_int,
        gop: c_int,
        level_idc: c_int,
        out: *mut *mut c_void,
    ) -> c_int;
    fn fr_encoder_free(p: *mut c_void);
    fn fr_encoder_send(
        p: *mut c_void,
        bytes: *const u8,
        len: usize,
        pts: i64,
        idr: c_int,
        refine: c_int,
    ) -> c_int;
    fn fr_encoder_drain(p: *mut c_void) -> c_int;
    fn fr_encoder_peek(p: *mut c_void, len: *mut usize, pts: *mut i64) -> c_int;
    fn fr_encoder_take(p: *mut c_void, bytes: *mut u8, len: usize) -> c_int;
    fn fr_decoder_new(
        w: c_int,
        h: c_int,
        coded_w: c_int,
        coded_h: c_int,
        configuration: *const u8,
        configuration_len: usize,
        out: *mut *mut c_void,
    ) -> c_int;
    fn fr_decoder_prepare(
        w: c_int,
        h: c_int,
        coded_w: c_int,
        coded_h: c_int,
        out: *mut *mut c_void,
    ) -> c_int;
    fn fr_decoder_configure(
        p: *mut c_void,
        configuration: *const u8,
        configuration_len: usize,
    ) -> c_int;
    fn fr_decoder_free(p: *mut c_void);
    fn fr_decoder_send(p: *mut c_void, bytes: *const u8, len: usize, pts: i64) -> c_int;
    fn fr_decoder_receive(p: *mut c_void, bytes: *mut u8, len: usize, pts: *mut i64) -> c_int;
    fn fr_decoder_receive_reference(p: *mut c_void, pts: *mut i64) -> c_int;
    fn fr_x11_new(
        display: *const c_char,
        presenter: c_int,
        w: c_int,
        h: c_int,
        out: *mut *mut c_void,
        width: *mut c_int,
        height: *mut c_int,
    ) -> c_int;
    fn fr_x11_attach(
        display: *const c_char,
        window: u32,
        w: c_int,
        h: c_int,
        out: *mut *mut c_void,
    ) -> c_int;
    fn fr_x11_target(p: *mut c_void, window: *mut u32) -> c_int;
    fn fr_x11_damage_source(
        p: *mut c_void,
        display: *mut *mut c_void,
        drawable: *mut c_ulong,
    ) -> c_int;
    fn fr_x11_free(p: *mut c_void);
    fn fr_x11_validate(x: *mut c_void) -> c_int;
    fn fr_x11_bind_observation(x: *mut c_void, parent: u32, descriptor: u32) -> c_int;
    fn fr_x11_check_observation(x: *mut c_void) -> c_int;
    fn fr_x11_capture(p: *mut c_void, bytes: *mut u8, len: usize) -> c_int;
    fn fr_x11_present(p: *mut c_void, bytes: *const u8, len: usize) -> c_int;
}

pub(crate) fn status(code: c_int) -> Result<(), NativeError> {
    match code {
        0 => Ok(()),
        1 => Err(NativeError::NeedInput),
        2 => Err(NativeError::EndOfStream),
        -1 => Err(NativeError::InvalidConfiguration),
        -2 => Err(NativeError::Unavailable),
        -3 => Err(NativeError::Allocation),
        -5 => Err(NativeError::GeometryChanged),
        -6 => Err(NativeError::DisplayUnavailable),
        -7 => Err(NativeError::ObservationEnded),
        _ => Err(NativeError::Codec),
    }
}
pub(crate) fn zeroed(len: usize) -> Result<Vec<u8>, NativeError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_| NativeError::Allocation)?;
    v.resize(len, 0);
    Ok(v)
}
pub(crate) fn frame_len(w: u32, h: u32, limits: &ProtocolLimits) -> Result<usize, NativeError> {
    limits
        .validate_coded_dimensions(w, h)
        .map_err(|_| NativeError::InvalidConfiguration)?;
    if w < 16 || h < 16 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        return Err(NativeError::InvalidConfiguration);
    }
    usize::try_from(u64::from(w) * u64::from(h) * 4).map_err(|_| NativeError::Allocation)
}
fn initialize() -> Result<(), NativeError> {
    // SAFETY: version queries touch no caller memory. This process owns native logging.
    static LOG_INIT: std::sync::Once = std::sync::Once::new();
    // SAFETY: the bridge's log-quieting call has no arguments and runs once.
    LOG_INIT.call_once(|| unsafe { fr_native_quiet() });
    // SAFETY: both version queries take no arguments and touch no caller memory.
    let (built, loaded) = unsafe {
        (
            fr_native_compiled_avcodec_version(),
            fr_native_avcodec_version(),
        )
    };
    if built >> 16 != loaded >> 16 {
        return Err(NativeError::Unavailable);
    }
    Ok(())
}
/// CPU-staging is explicit; this is not an opaque GPU or zero-copy frame.
pub struct BgraFrame {
    width: u32,
    height: u32,
    bytes: Vec<u8>,
}
impl fmt::Debug for BgraFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BgraFrame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("byte_len", &self.bytes.len())
            .finish_non_exhaustive()
    }
}
impl BgraFrame {
    pub fn new(
        width: u32,
        height: u32,
        bytes: Vec<u8>,
        limits: &ProtocolLimits,
    ) -> Result<Self, NativeError> {
        if bytes.len() != frame_len(width, height, limits)? {
            return Err(NativeError::InvalidConfiguration);
        }
        Ok(Self {
            width,
            height,
            bytes,
        })
    }
    pub const fn width(&self) -> u32 {
        self.width
    }
    pub const fn height(&self) -> u32 {
        self.height
    }
    pub fn pixels(&self) -> &[u8] {
        &self.bytes
    }
}
/// Backend choice is local policy. Unavailable hardware NEVER selects software.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum EncodeBackend {
    Nvenc = 0,
    Vaapi = 1,
    SoftwareExplicit = 2,
}
struct Pending {
    frame: FrameId,
    capture: u64,
    force_idr: bool,
}
/// Thread-confined `FFmpeg` owner. Run in the supervised media process, not `frd`.
pub struct HevcEncoder {
    // None only during an explicit stop/reopen or after its terminal failure.
    // Never retain two native encoder sessions during a bitrate transition.
    raw: Option<NonNull<c_void>>,
    config: CodecConfiguration,
    limits: ProtocolLimits,
    admission: HevcGuard,
    source_size: (u32, u32),
    backend: EncodeBackend,
    fps: u32,
    initial_bitrate: u32,
    bitrate: u32,
    pending_bitrate: Option<u32>,
    level_idc: Option<u8>,
    pending: VecDeque<Pending>,
    last_submitted: Option<FrameId>,
    last_output: Option<FrameId>,
    since_idr: u32,
    draining: bool,
    closed: bool,
    _thread: PhantomData<Rc<()>>,
}
impl HevcEncoder {
    pub fn new(
        config: CodecConfiguration,
        limits: ProtocolLimits,
        backend: EncodeBackend,
        fps: u32,
        bitrate: u32,
    ) -> Result<Self, NativeError> {
        let g = config.geometry();
        Self::for_display(
            config,
            limits,
            backend,
            fps,
            bitrate,
            (g.crop_width(), g.crop_height()),
        )
    }

    /// Encode the selected X11 display into its native or canonical fitted
    /// picture. Bind source geometry once, including across rate changes.
    pub fn for_display(
        config: CodecConfiguration,
        limits: ProtocolLimits,
        backend: EncodeBackend,
        fps: u32,
        bitrate: u32,
        source_size: (u32, u32),
    ) -> Result<Self, NativeError> {
        let g = config.geometry();
        frame_len(source_size.0, source_size.1, &limits)?;
        if !fr_wire::display::picture::is_picture(source_size, (g.crop_width(), g.crop_height())) {
            return Err(NativeError::GeometryChanged);
        }
        initialize()?;
        frame_len(g.coded_width(), g.coded_height(), &limits)?;
        frame_len(g.crop_width(), g.crop_height(), &limits)?;
        if config.color() != ColorInfo::sdr_bt709()
            || !(1..=240).contains(&fps)
            || !(10_000..=200_000_000).contains(&bitrate)
            || config.gop().max_gop_frames() > GopPolicy::MAX_ADMITTED_FRAMES
        {
            return Err(NativeError::InvalidConfiguration);
        }
        let admission =
            HevcGuard::new(config, limits, 4).map_err(|_| NativeError::InvalidConfiguration)?;
        let raw = Self::open(config, source_size, backend, fps, bitrate, bitrate, 0)?;
        Ok(Self {
            raw: Some(raw),
            config,
            limits,
            admission,
            source_size,
            backend,
            fps,
            initial_bitrate: bitrate,
            bitrate,
            pending_bitrate: None,
            level_idc: None,
            pending: VecDeque::with_capacity(4),
            last_submitted: None,
            last_output: None,
            since_idr: 0,
            draining: false,
            closed: false,
            _thread: PhantomData,
        })
    }
    fn open(
        config: CodecConfiguration,
        source_size: (u32, u32),
        backend: EncodeBackend,
        fps: u32,
        bitrate: u32,
        opening_bitrate: u32,
        level_idc: u8,
    ) -> Result<NonNull<c_void>, NativeError> {
        let g = config.geometry();
        let mut ptr = core::ptr::null_mut();
        // SAFETY: checked geometry/rate bounds; the optional level comes only
        // from admitted native output. The bridge owns every native allocation.
        status(unsafe {
            fr_encoder_new(
                backend as c_int,
                c_int::try_from(source_size.0).map_err(|_| NativeError::InvalidConfiguration)?,
                c_int::try_from(source_size.1).map_err(|_| NativeError::InvalidConfiguration)?,
                c_int::try_from(g.crop_width()).map_err(|_| NativeError::InvalidConfiguration)?,
                c_int::try_from(g.crop_height()).map_err(|_| NativeError::InvalidConfiguration)?,
                c_int::try_from(fps).map_err(|_| NativeError::InvalidConfiguration)?,
                c_int::try_from(bitrate).map_err(|_| NativeError::InvalidConfiguration)?,
                c_int::try_from(opening_bitrate).map_err(|_| NativeError::InvalidConfiguration)?,
                c_int::try_from(config.gop().max_gop_frames())
                    .map_err(|_| NativeError::InvalidConfiguration)?,
                c_int::from(level_idc),
                &raw mut ptr,
            )
        })?;
        NonNull::new(ptr).ok_or(NativeError::Allocation)
    }
    /// Initial local ceiling; it is never raised by a worker request.
    pub const fn initial_bitrate(&self) -> u32 {
        self.initial_bitrate
    }
    /// Last rate with validated output, not merely an accepted reopen request.
    pub const fn bitrate(&self) -> u32 {
        self.bitrate
    }
    pub(crate) fn validate_bitrate(&self, bitrate: u32) -> Result<(), NativeError> {
        if self.backend == EncodeBackend::Vaapi {
            return Err(NativeError::Unavailable);
        }
        if !(10_000.max(self.initial_bitrate / 16)..=self.initial_bitrate).contains(&bitrate) {
            return Err(NativeError::InvalidConfiguration);
        }
        Ok(())
    }
    /// Stop first: no temporary second encoder or reference/surface overlap.
    /// Keep the ORIGINAL admission guard, frame IDs and decoder configuration.
    /// Failure after stop is terminal; neither the old encoder nor its pending
    /// work can be resurrected. Capture owns the separate dual-clock rate gate.
    pub(crate) fn reopen_bitrate(&mut self, bitrate: u32) -> Result<bool, NativeError> {
        if self.closed || self.draining {
            return Err(NativeError::Closed);
        }
        self.validate_bitrate(bitrate)?;
        if !self.pending.is_empty() || self.pending_bitrate.is_some() {
            return Err(NativeError::NeedDrain);
        }
        if bitrate == self.bitrate {
            return Ok(false);
        }
        let level = self.level_idc.ok_or(NativeError::NeedInput)?;
        let raw = self.raw.take().ok_or(NativeError::Closed)?;
        self.closed = true;
        // SAFETY: no pending submission/output remains. This is the unique
        // encoder context, released BEFORE allocating the replacement.
        unsafe { fr_encoder_free(raw.as_ptr()) };
        let replacement = Self::open(
            self.config,
            self.source_size,
            self.backend,
            self.fps,
            bitrate,
            self.initial_bitrate,
            level,
        )?;
        self.raw = Some(replacement);
        self.pending_bitrate = Some(bitrate);
        self.closed = false;
        Ok(true)
    }
    pub fn submit(
        &mut self,
        frame: &BgraFrame,
        id: FrameId,
        capture_micros: u64,
        force_idr: bool,
    ) -> Result<(), NativeError> {
        self.submit_inner(frame, id, capture_micros, force_idr, false)
    }
    /// Per-picture quantization refinement is qualified only for the software
    /// libx265 path. It keeps the configured bitrate, VBV and parameter sets;
    /// hardware backends are not inferred from the existence of an ROI API.
    pub const fn supports_refinement(&self) -> bool {
        matches!(self.backend, EncodeBackend::SoftwareExplicit)
    }
    pub(crate) fn refinement_ready(&self) -> bool {
        self.supports_refinement()
            && !self.closed
            && !self.draining
            && self.pending.is_empty()
            && self.pending_bitrate.is_none()
            && self.last_output.is_some()
            && self.since_idr < self.config.gop().max_gop_frames()
    }
    pub(crate) fn submit_refinement(
        &mut self,
        frame: &BgraFrame,
        id: FrameId,
        capture_micros: u64,
    ) -> Result<(), NativeError> {
        if !self.refinement_ready() {
            return Err(NativeError::Unavailable);
        }
        self.submit_inner(frame, id, capture_micros, false, true)
    }
    fn submit_inner(
        &mut self,
        frame: &BgraFrame,
        id: FrameId,
        capture_micros: u64,
        force_idr: bool,
        refine: bool,
    ) -> Result<(), NativeError> {
        if self.closed || self.draining {
            return Err(NativeError::Closed);
        }
        if (frame.width, frame.height) != self.source_size {
            return Err(NativeError::GeometryChanged);
        }
        if self.last_submitted.is_some_and(|last| id <= last) || id.as_raw() > i64::MAX as u64 {
            return Err(NativeError::StaleGeneration);
        }
        if self.pending.len() >= 4 {
            return Err(NativeError::NeedDrain);
        }
        let idr = force_idr || self.last_submitted.is_none() || self.pending_bitrate.is_some();
        // SAFETY: frame is immutable and complete; bridge copies it before return and retains no Rust pointer.
        match status(unsafe {
            fr_encoder_send(
                self.raw.ok_or(NativeError::Closed)?.as_ptr(),
                frame.bytes.as_ptr(),
                frame.bytes.len(),
                i64::try_from(id.as_raw()).map_err(|_| NativeError::StaleGeneration)?,
                c_int::from(idr),
                c_int::from(refine),
            )
        }) {
            Ok(()) => {}
            Err(NativeError::NeedInput) => return Err(NativeError::NeedDrain),
            Err(e) => {
                self.closed = true;
                return Err(e);
            }
        }
        self.pending.push_back(Pending {
            frame: id,
            capture: capture_micros,
            force_idr: idr,
        });
        self.last_submitted = Some(id);
        Ok(())
    }
    pub fn poll_output(&mut self) -> Result<EncodedAccessUnit, NativeError> {
        if self.closed {
            return Err(NativeError::Closed);
        }
        let mut len = 0;
        let mut pts = 0;
        // SAFETY: live unique context and valid out parameters; packet remains bridge-owned until take.
        status(unsafe {
            fr_encoder_peek(
                self.raw.ok_or(NativeError::Closed)?.as_ptr(),
                &raw mut len,
                &raw mut pts,
            )
        })?;
        if len == 0
            || self.limits.validate_access_unit_len(len).is_err()
            || self
                .pending
                .front()
                .is_none_or(|p| p.frame.as_raw() != pts.cast_unsigned())
        {
            self.closed = true;
            return Err(NativeError::UnsupportedBitstream);
        }
        let mut bytes = zeroed(len)?;
        // SAFETY: destination has exactly the size returned by peek on this exclusively owned context.
        status(unsafe {
            fr_encoder_take(
                self.raw.ok_or(NativeError::Closed)?.as_ptr(),
                bytes.as_mut_ptr(),
                len,
            )
        })?;
        let p = self.pending.pop_front().ok_or(NativeError::Codec)?;
        // Drop encoder metadata SEI (NVENC pic_timing on every picture) before
        // the unchanged strict admission; it is not needed to decode.
        let Ok(bytes) = fr_media::hevc::strip_encoder_sei(&bytes) else {
            self.closed = true;
            return Err(NativeError::UnsupportedBitstream);
        };
        let idr = match annex_b_idr(&bytes) {
            Ok(idr) => idr,
            Err(error) => {
                self.closed = true;
                return Err(error);
            }
        };
        if p.force_idr && !idr {
            self.closed = true;
            return Err(NativeError::UnsupportedBitstream);
        }
        let info = self.admission.validate_annex_b(&bytes, idr).map_err(|_| {
            self.closed = true;
            NativeError::UnsupportedBitstream
        })?;
        // Annex B is a native API detail. Only canonical four-byte-length NALs
        // leave this adapter for delivery, IPC or browser sample preparation.
        let Ok(bytes) = annex_b_to_length_prefixed(&bytes, self.limits) else {
            self.closed = true;
            return Err(NativeError::UnsupportedBitstream);
        };
        let kind = if idr {
            FrameKind::Idr {
                recovery: RecoveryGeneration::INITIAL,
            }
        } else {
            FrameKind::Predicted {
                references: self.last_output.ok_or(NativeError::UnsupportedBitstream)?,
            }
        };
        let au = EncodedAccessUnit::new(
            &self.limits,
            p.frame,
            kind,
            self.config.generation(),
            p.capture,
            bytes,
        )
        .map_err(|_| NativeError::Codec)?;
        self.last_output = Some(p.frame);
        self.level_idc = Some(info.level_idc);
        if let Some(bitrate) = self.pending_bitrate.take() {
            self.bitrate = bitrate;
        }
        self.since_idr = if idr {
            1
        } else {
            self.since_idr.saturating_add(1)
        };
        Ok(au)
    }
    pub fn drain(&mut self) -> Result<(), NativeError> {
        if self.closed {
            return Err(NativeError::Closed);
        }
        // SAFETY: null-frame draining is inside the bridge, on the unique context.
        match status(unsafe { fr_encoder_drain(self.raw.ok_or(NativeError::Closed)?.as_ptr()) }) {
            Err(NativeError::NeedInput) => Err(NativeError::NeedDrain),
            Ok(()) => {
                self.draining = true;
                Ok(())
            }
            other => other,
        }
    }
}
impl Drop for HevcEncoder {
    fn drop(&mut self) {
        if let Some(raw) = self.raw.take() {
            // SAFETY: unique native context; bridge releases frames before
            // backing device refs. Failed stop/reopen leaves no old pointer.
            unsafe { fr_encoder_free(raw.as_ptr()) };
        }
    }
}

fn decoder_dimensions(
    config: CodecConfiguration,
    limits: ProtocolLimits,
) -> Result<[c_int; 4], NativeError> {
    let g = config.geometry();
    frame_len(g.coded_width(), g.coded_height(), &limits)?;
    frame_len(g.crop_width(), g.crop_height(), &limits)?;
    if config.color() != ColorInfo::sdr_bt709() {
        return Err(NativeError::InvalidConfiguration);
    }
    let convert = |n| c_int::try_from(n).map_err(|_| NativeError::InvalidConfiguration);
    Ok([
        convert(g.crop_width())?,
        convert(g.crop_height())?,
        convert(g.coded_width())?,
        convert(g.coded_height())?,
    ])
}

/// A bounded native slice pool with no remote parameter sets or pictures.
/// Preparation creates exactly four slice threads before process confinement.
/// Configuration consumes this owner after confinement and admits the hvcC
/// record before any native parse. Dropping an unused preparation joins its pool.
pub struct PreparedHevcDecoder {
    raw: Option<NonNull<c_void>>,
    config: CodecConfiguration,
    limits: ProtocolLimits,
    _thread: PhantomData<Rc<()>>,
}
impl PreparedHevcDecoder {
    pub fn configure(mut self, record: &[u8]) -> Result<HevcDecoder, NativeError> {
        let admission = HevcGuard::from_decoder_record(self.config, self.limits, 4, record)
            .map_err(|_| NativeError::InvalidConfiguration)?;
        let raw = self.raw.ok_or(NativeError::Closed)?;
        // SAFETY: exclusive prepared context; complete, bounded parameter sets
        // were admitted above. Native packet/side-data storage owns padded copies.
        // A metadata-only exchange configures the API without producing a frame.
        status(unsafe { fr_decoder_configure(raw.as_ptr(), record.as_ptr(), record.len()) })?;
        Ok(HevcDecoder::from_native(
            self.raw.take().ok_or(NativeError::Closed)?,
            self.config,
            self.limits,
            admission,
        ))
    }
}
impl Drop for PreparedHevcDecoder {
    fn drop(&mut self) {
        if let Some(raw) = self.raw.take() {
            // SAFETY: this owner has not transferred its unique context. Native
            // shutdown joins all bounded slice workers before freeing their state.
            unsafe { fr_decoder_free(raw.as_ptr()) };
        }
    }
}

/// Software decode with fixed admitted dimensions and padded packet ownership.
/// The pure-Rust HEVC guard admits parameter sets and complete slice headers
/// before foreign submission. This is not CABAC validation or an OS sandbox;
/// native decoding still belongs in the deadline-supervised media process.
pub struct HevcDecoder {
    raw: NonNull<c_void>,
    config: CodecConfiguration,
    limits: ProtocolLimits,
    admission: HevcGuard,
    pending: VecDeque<FrameId>,
    last: Option<FrameId>,
    closed: bool,
    /// One BGRA buffer of exactly the output size, reused instead of zeroing a
    /// fresh allocation per poll. A successful receive overwrites every byte.
    spare: Option<Vec<u8>>,
    _thread: PhantomData<Rc<()>>,
}
impl HevcDecoder {
    pub fn new(
        config: CodecConfiguration,
        limits: ProtocolLimits,
        record: &[u8],
    ) -> Result<Self, NativeError> {
        let [width, height, coded_width, coded_height] = decoder_dimensions(config, limits)?;
        let admission = HevcGuard::from_decoder_record(config, limits, 4, record)
            .map_err(|_| NativeError::InvalidConfiguration)?;
        initialize()?;
        let mut ptr = core::ptr::null_mut();
        // SAFETY: dimensions/parameter sets/resource demands admitted before FFI.
        // Bridge copies the exact record into padded native-owned extradata.
        status(unsafe {
            fr_decoder_new(
                width,
                height,
                coded_width,
                coded_height,
                record.as_ptr(),
                record.len(),
                &raw mut ptr,
            )
        })?;
        Ok(Self::from_native(
            NonNull::new(ptr).ok_or(NativeError::Allocation)?,
            config,
            limits,
            admission,
        ))
    }
    /// Prepare the fixed slice pool before applying a process-wide sandbox.
    /// This function passes only checked geometry into the native library;
    /// the returned owner's consuming `configure` operation parses media later.
    /// `new` remains the single-thread path usable after confinement.
    pub fn prepare(
        config: CodecConfiguration,
        limits: ProtocolLimits,
    ) -> Result<PreparedHevcDecoder, NativeError> {
        let [width, height, coded_width, coded_height] = decoder_dimensions(config, limits)?;
        initialize()?;
        let mut ptr = core::ptr::null_mut();
        // SAFETY: bounded scalar dimensions and writable output pointer only.
        // No remote record or encoded bytes enter this preparation operation.
        status(unsafe {
            fr_decoder_prepare(width, height, coded_width, coded_height, &raw mut ptr)
        })?;
        Ok(PreparedHevcDecoder {
            raw: Some(NonNull::new(ptr).ok_or(NativeError::Allocation)?),
            config,
            limits,
            _thread: PhantomData,
        })
    }
    fn from_native(
        raw: NonNull<c_void>,
        config: CodecConfiguration,
        limits: ProtocolLimits,
        admission: HevcGuard,
    ) -> Self {
        Self {
            raw,
            config,
            limits,
            admission,
            pending: VecDeque::with_capacity(4),
            last: None,
            closed: false,
            spare: None,
            _thread: PhantomData,
        }
    }
    /// Return a presented frame's buffer for the next decode. Only a buffer of
    /// exactly this decoder's output size is kept; anything else is dropped.
    pub fn recycle(&mut self, frame: BgraFrame) {
        let g = self.config.geometry();
        if (frame.width, frame.height) == (g.crop_width(), g.crop_height()) {
            self.spare = Some(frame.bytes);
        }
    }
    pub fn submit(&mut self, unit: &EncodedAccessUnit) -> Result<(), NativeError> {
        if self.closed {
            return Err(NativeError::Closed);
        }
        if unit.config_generation() != self.config.generation()
            || unit.frame().as_raw() > i64::MAX as u64
            || self.last.is_some_and(|n| unit.frame() <= n)
        {
            return Err(NativeError::StaleGeneration);
        }
        self.limits
            .validate_access_unit_len(unit.bytes().len())
            .map_err(|_| NativeError::UnsupportedBitstream)?;
        let idr = unit.is_idr();
        if !idr
            && unit.kind()
                != (FrameKind::Predicted {
                    references: self.last.ok_or(NativeError::UnsupportedBitstream)?,
                })
        {
            return Err(NativeError::UnsupportedBitstream);
        }
        if self.pending.len() >= 4 {
            return Err(NativeError::NeedDrain);
        }
        // Validation and codec acceptance form one transaction. A native EAGAIN
        // must not consume a picture or make the retry look like a replay.
        let mut admission = self.admission.clone();
        admission
            .validate_length_prefixed(unit.bytes(), idr)
            .map_err(|_| NativeError::UnsupportedBitstream)?;
        // hvcC selects length-prefixed packets in FFmpeg. Preserve canonical
        // four-byte framing rather than switching this configured stream to Annex B.
        let bytes = unit.bytes();
        // SAFETY: bridge copies into av_new_packet's padded reference-counted storage before returning.
        match status(unsafe {
            fr_decoder_send(
                self.raw.as_ptr(),
                bytes.as_ptr(),
                bytes.len(),
                i64::try_from(unit.frame().as_raw()).map_err(|_| NativeError::StaleGeneration)?,
            )
        }) {
            Ok(()) => {}
            Err(NativeError::NeedInput) => return Err(NativeError::NeedDrain),
            Err(e) => {
                self.closed = true;
                return Err(e);
            }
        }
        self.admission = admission;
        self.pending.push_back(unit.frame());
        self.last = Some(unit.frame());
        Ok(())
    }
    /// Complete one real decode whose pixels are not needed for presentation.
    /// No CPU BGRA buffer is acquired or converted. Only the native output
    /// reference is released; the codec keeps its reference-picture pool for
    /// later dependent frames. This is decode completion, never visible state.
    /// `NeedInput` consumes neither an identity nor the existing spare buffer.
    pub fn poll_reference(&mut self) -> Result<FrameId, NativeError> {
        if self.closed {
            return Err(NativeError::Closed);
        }
        let mut pts = 0;
        // SAFETY: exclusively owned live decoder and writable scalar output.
        // The bridge decodes and validates the same frame as receive(), then
        // drops only its AVFrame reference, without touching Rust pixel memory.
        self.receive_status(unsafe {
            fr_decoder_receive_reference(self.raw.as_ptr(), &raw mut pts)
        })?;
        self.complete_output(pts)
    }
    /// Both output modes consume exactly the oldest accepted input identity.
    /// An unexpected native output is terminal, not a reason to skip an entry.
    fn complete_output(&mut self, pts: i64) -> Result<FrameId, NativeError> {
        let Some(id) = self.pending.pop_front() else {
            self.closed = true;
            return Err(NativeError::Codec);
        };
        if i64::try_from(id.as_raw()) != Ok(pts) {
            self.closed = true;
            return Err(NativeError::UnsupportedBitstream);
        }
        Ok(id)
    }
    fn receive_status(&mut self, code: c_int) -> Result<(), NativeError> {
        let result = status(code);
        if result.as_ref().is_err_and(|e| *e != NativeError::NeedInput) {
            self.closed = true;
        }
        result
    }
    pub fn poll_output(&mut self) -> Result<(FrameId, BgraFrame), NativeError> {
        if self.closed {
            return Err(NativeError::Closed);
        }
        let g = self.config.geometry();
        let len = frame_len(g.crop_width(), g.crop_height(), &self.limits)?;
        let mut bytes = match self.spare.take() {
            Some(spare) if spare.len() == len => spare,
            _ => zeroed(len)?,
        };
        let mut pts = 0;
        // SAFETY: packed BGRA destination is exactly the admitted size; bridge rejects changed geometry.
        let received = self.receive_status(unsafe {
            fr_decoder_receive(
                self.raw.as_ptr(),
                bytes.as_mut_ptr(),
                bytes.len(),
                &raw mut pts,
            )
        });
        if let Err(error) = received {
            // No picture was ready, so nothing was written: keep the buffer.
            if error == NativeError::NeedInput {
                self.spare = Some(bytes);
            }
            return Err(error);
        }
        let id = self.complete_output(pts)?;
        Ok((
            id,
            BgraFrame {
                width: g.crop_width(),
                height: g.crop_height(),
                bytes,
            },
        ))
    }
}
impl Drop for HevcDecoder {
    fn drop(&mut self) {
        // SAFETY: uniquely owned context; outstanding codec refs are released internally.
        unsafe { fr_decoder_free(self.raw.as_ptr()) };
    }
}

/// Full X11 root-screen discovery on one retained, thread-confined connection.
/// This does not enumerate `RandR` physical monitors or certify Wayland capture.
/// Run it in the supervised capture child: Xlib may block or exit on server loss.
pub struct X11Screens {
    raw: NonNull<c_void>,
    screens: fr_media::worker::capture::Screens,
    limits: ProtocolLimits,
    _thread: PhantomData<Rc<()>>,
}
impl X11Screens {
    pub fn open(display: Option<&str>, limits: ProtocolLimits) -> Result<Self, NativeError> {
        crate::xlib::initialize_threads().map_err(|_| NativeError::DisplayUnavailable)?;
        let name = display
            .map(CString::new)
            .transpose()
            .map_err(|_| NativeError::DisplayUnavailable)?;
        let mut ptr = core::ptr::null_mut();
        let mut count = 0;
        // SAFETY: CString and out parameters live through this call. The bridge
        // owns the X connection; it never returns borrowed Xlib memory.
        status(unsafe {
            fr_x11_screens_new(
                name.as_ref().map_or(core::ptr::null(), |n| n.as_ptr()),
                &raw mut ptr,
                &raw mut count,
            )
        })?;
        let raw = NonNull::new(ptr).ok_or(NativeError::Allocation)?;
        let read = || {
            let count = usize::try_from(count).map_err(|_| NativeError::InvalidConfiguration)?;
            if count == 0 || count > fr_media::worker::capture::MAX_SCREENS {
                return Err(NativeError::InvalidConfiguration);
            }
            let mut entries = [fr_media::worker::capture::Screen::default();
                fr_media::worker::capture::MAX_SCREENS];
            for (i, entry) in entries[..count].iter_mut().enumerate() {
                entry.index = u32::try_from(i).map_err(|_| NativeError::InvalidConfiguration)?;
                // SAFETY: the live context is uniquely borrowed; all outputs are writable scalars.
                status(unsafe {
                    fr_x11_screen(
                        raw.as_ptr(),
                        entry.index,
                        &raw mut entry.root,
                        &raw mut entry.width,
                        &raw mut entry.height,
                    )
                })?;
                entry
                    .validate(&limits)
                    .map_err(|_| NativeError::InvalidConfiguration)?;
            }
            fr_media::worker::capture::Screens::new(&entries[..count])
                .map_err(|_| NativeError::InvalidConfiguration)
        };
        match read() {
            Ok(screens) => Ok(Self {
                raw,
                screens,
                limits,
                _thread: PhantomData,
            }),
            Err(error) => {
                // SAFETY: construction failed before ownership escaped.
                unsafe { fr_x11_screens_free(raw.as_ptr()) };
                Err(error)
            }
        }
    }
    pub fn catalog(&self) -> fr_media::worker::capture::Screens {
        self.screens
    }
    pub fn select(
        self,
        screen: fr_media::worker::capture::Screen,
    ) -> Result<X11Surface, NativeError> {
        if !self.screens.contains(screen) {
            return Err(NativeError::GeometryChanged);
        }
        let mut ptr = core::ptr::null_mut();
        // SAFETY: the bridge revalidates the exact root and dimensions, then
        // transfers its connection once. Dropping the now-empty catalog is safe.
        status(unsafe {
            fr_x11_screen_select(
                self.raw.as_ptr(),
                screen.index,
                screen.root,
                screen.width,
                screen.height,
                &raw mut ptr,
            )
        })?;
        Ok(X11Surface {
            damage: None,
            raw: NonNull::new(ptr).ok_or(NativeError::Allocation)?,
            width: screen.width,
            height: screen.height,
            limits: self.limits,
            _thread: PhantomData,
        })
    }
}
impl Drop for X11Screens {
    fn drop(&mut self) {
        // SAFETY: unique context. Selected connections have already been detached.
        unsafe { fr_x11_screens_free(self.raw.as_ptr()) };
    }
}

/// An explicit X11 session connection. No Wayland permission or isolation claim.
/// Xlib can terminate on display-server failure: keep this in the media worker.
pub struct X11Surface {
    raw: NonNull<c_void>,
    damage: Option<crate::damage::Damage>,
    width: u32,
    height: u32,
    limits: ProtocolLimits,
    _thread: PhantomData<Rc<()>>,
}
impl X11Surface {
    /// Bind one original-parent observation projection before presentation or
    /// decoder confinement. The sealed page is mapped read-only; no descriptor,
    /// writable mapping or new syscall permission enters the confined decoder.
    pub fn bind_observation(&mut self, parent: u32, descriptor: u32) -> Result<(), NativeError> {
        // SAFETY: the surface is uniquely owned and thread confined. C validates
        // the original parent, exact sealed fd, fixed page size and live bound.
        status(unsafe { fr_x11_bind_observation(self.raw.as_ptr(), parent, descriptor) })
    }

    /// Final-consumer admission for retained pixel export. Failure is terminal
    /// and destroys this decoder's private canvas, even if the parent is frozen.
    pub fn check_observation(&mut self) -> Result<(), NativeError> {
        // SAFETY: uniquely borrowed live C owner; failure retires only its own
        // image/connection. No borrowed pixel pointer survives this boundary.
        status(unsafe { fr_x11_check_observation(self.raw.as_ptr()) })
    }

    pub(crate) fn enable_damage(&mut self) -> Result<bool, NativeError> {
        if self.damage.is_none() {
            let mut display = core::ptr::null_mut();
            let mut drawable = 0;
            // SAFETY: accessor borrows our live C owner and returns its original
            // capture connection. No pointer escapes this named native boundary.
            status(unsafe {
                fr_x11_damage_source(self.raw.as_ptr(), &raw mut display, &raw mut drawable)
            })?;
            let display = NonNull::new(display).ok_or(NativeError::DisplayUnavailable)?;
            // SAFETY: Drop destroys damage before closing this exact connection.
            self.damage = unsafe { crate::damage::Damage::new(display, drawable) };
        }
        Ok(self.damage.is_some())
    }
    pub(crate) fn damage_unchanged(&mut self) -> Result<bool, NativeError> {
        self.revalidate()?;
        let unchanged = match &mut self.damage {
            Some(damage) => damage.unchanged()?,
            None => false,
        };
        self.revalidate()?;
        Ok(unchanged)
    }

    pub(crate) fn revalidate(&mut self) -> Result<(), NativeError> {
        // SAFETY: live thread-confined context; validation borrows it and retains
        // any geometry failure so restoring dimensions cannot revive the owner.
        status(unsafe { fr_x11_validate(self.raw.as_ptr()) })
    }

    pub fn capture(display: Option<&str>, limits: ProtocolLimits) -> Result<Self, NativeError> {
        Self::open(display, None, limits)
    }
    pub fn presenter(
        display: Option<&str>,
        width: u32,
        height: u32,
        limits: ProtocolLimits,
    ) -> Result<Self, NativeError> {
        frame_len(width, height, &limits)?;
        Self::open(display, Some((width, height)), limits)
    }
    /// Present in an existing local UI-owned window. Cleanup drops this worker's
    /// GC/connection, never the window. Resize, unmap or reparent is terminal for
    /// this attachment; returning to the old size does not restore it. Like all
    /// Xlib media work, call only outside the authority path/in a media worker.
    pub fn present_in(
        display: Option<&str>,
        target: fr_media::worker::presentation::X11Target,
        limits: ProtocolLimits,
    ) -> Result<Self, NativeError> {
        frame_len(target.width(), target.height(), &limits)?;
        crate::xlib::initialize_threads().map_err(|_| NativeError::DisplayUnavailable)?;
        let name = display
            .map(CString::new)
            .transpose()
            .map_err(|_| NativeError::DisplayUnavailable)?;
        let mut ptr = core::ptr::null_mut();
        // SAFETY: the string and writable output live through this call. The C
        // adapter independently validates the XID and owns only its GC/connection.
        status(unsafe {
            fr_x11_attach(
                name.as_ref().map_or(core::ptr::null(), |n| n.as_ptr()),
                target.window(),
                c_int::try_from(target.width()).map_err(|_| NativeError::InvalidConfiguration)?,
                c_int::try_from(target.height()).map_err(|_| NativeError::InvalidConfiguration)?,
                &raw mut ptr,
            )
        })?;
        Ok(Self {
            raw: NonNull::new(ptr).ok_or(NativeError::DisplayUnavailable)?,
            damage: None,
            width: target.width(),
            height: target.height(),
            limits,
            _thread: PhantomData,
        })
    }
    /// Export only a window this local owner created, never the capture root or
    /// a borrowed decoder destination. This does not grant input or certify a
    /// visible frame. Retain this owner until attached workers have stopped.
    pub fn presentation_target(
        &mut self,
    ) -> Result<fr_media::worker::presentation::X11Target, NativeError> {
        let mut window = 0;
        // SAFETY: unique thread-confined context and writable scalar output.
        status(unsafe { fr_x11_target(self.raw.as_ptr(), &raw mut window) })?;
        fr_media::worker::presentation::X11Target::new(window, self.width, self.height)
            .map_err(|_| NativeError::InvalidConfiguration)
    }
    fn open(
        display: Option<&str>,
        present: Option<(u32, u32)>,
        limits: ProtocolLimits,
    ) -> Result<Self, NativeError> {
        crate::xlib::initialize_threads().map_err(|_| NativeError::DisplayUnavailable)?;
        let name = display
            .map(CString::new)
            .transpose()
            .map_err(|_| NativeError::DisplayUnavailable)?;
        let mut ptr = core::ptr::null_mut();
        let (mut w, mut h) = (0, 0);
        let (pw, ph) = present.unwrap_or((0, 0));
        // SAFETY: NUL-terminated display name lives through the call; all three out pointers are writable.
        status(unsafe {
            fr_x11_new(
                name.as_ref().map_or(core::ptr::null(), |n| n.as_ptr()),
                c_int::from(present.is_some()),
                c_int::try_from(pw).map_err(|_| NativeError::InvalidConfiguration)?,
                c_int::try_from(ph).map_err(|_| NativeError::InvalidConfiguration)?,
                &raw mut ptr,
                &raw mut w,
                &raw mut h,
            )
        })?;
        let raw = NonNull::new(ptr).ok_or(NativeError::DisplayUnavailable)?;
        let surface = Self {
            raw,
            damage: None,
            width: w.cast_unsigned(),
            height: h.cast_unsigned(),
            limits,
            _thread: PhantomData,
        };
        frame_len(surface.width, surface.height, &limits)?;
        Ok(surface)
    }
    pub const fn width(&self) -> u32 {
        self.width
    }
    pub const fn height(&self) -> u32 {
        self.height
    }
    pub fn snapshot(&mut self) -> Result<BgraFrame, NativeError> {
        if let Some(damage) = &mut self.damage {
            damage.before_snapshot()?;
        }
        let mut bytes = zeroed(frame_len(self.width, self.height, &self.limits)?)?;
        // SAFETY: bridge owns the XImage and copies only into this exact-size output; no borrowed pixels escape.
        status(unsafe { fr_x11_capture(self.raw.as_ptr(), bytes.as_mut_ptr(), bytes.len()) })?;
        Ok(BgraFrame {
            width: self.width,
            height: self.height,
            bytes,
        })
    }
    pub fn present(&mut self, frame: &BgraFrame) -> Result<(), NativeError> {
        if frame.width != self.width || frame.height != self.height {
            return Err(NativeError::GeometryChanged);
        }
        // SAFETY: the bridge copies immutable pixels into its sole owned image.
        // It retains no borrowed pixels and releases that image on retirement/drop.
        status(unsafe {
            fr_x11_present(self.raw.as_ptr(), frame.bytes.as_ptr(), frame.bytes.len())
        })
    }
}
impl Drop for X11Surface {
    fn drop(&mut self) {
        drop(self.damage.take());
        // SAFETY: context is unique and thread-confined. The bridge owns and
        // destroys the sole retained presentation image before closing Xlib.
        unsafe { fr_x11_free(self.raw.as_ptr()) };
    }
}

fn annex_b_idr(bytes: &[u8]) -> Result<bool, NativeError> {
    let mut slices = 0;
    let mut idr = false;
    let mut i = 0;
    while i + 3 < bytes.len() {
        let n = if bytes[i..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if bytes[i..].starts_with(&[0, 0, 1]) {
            3
        } else {
            i += 1;
            continue;
        };
        let h = bytes
            .get(i + n..i + n + 2)
            .ok_or(NativeError::UnsupportedBitstream)?;
        if h[0] & 0x80 != 0 || (h[0] & 1) != 0 || h[1] != 1 {
            return Err(NativeError::UnsupportedBitstream);
        }
        let typ = h[0] >> 1;
        if typ < 32 {
            if !matches!(typ, 1 | 19 | 20) {
                return Err(NativeError::UnsupportedBitstream);
            }
            slices += 1;
            idr = matches!(typ, 19 | 20);
        }
        i += n + 2;
    }
    if slices != 1 {
        return Err(NativeError::UnsupportedBitstream);
    }
    Ok(idr)
}
#[cfg(test)]
mod tests {
    use super::*;
    use fr_core::ids::CodecConfigurationGeneration;
    use fr_media::config::CodedGeometry;
    fn config() -> CodecConfiguration {
        CodecConfiguration::new_baseline(
            CodecConfigurationGeneration::INITIAL,
            CodedGeometry::new(&ProtocolLimits::ABSOLUTE, 64, 64, 64, 64, 2).unwrap(),
            ColorInfo::sdr_bt709(),
            GopPolicy::baseline_for_frame_rate(30).unwrap(),
        )
        .unwrap()
    }
    #[test]
    fn real_software_hevc_encode_decode_keeps_frame_identity() {
        let configuration = config();
        let limits = ProtocolLimits::ABSOLUTE;
        let mut encoder = HevcEncoder::new(
            configuration,
            limits,
            EncodeBackend::SoftwareExplicit,
            30,
            1_000_000,
        )
        .unwrap();
        let mut decoder = None;
        for n in 0..4 {
            let source = BgraFrame::new(
                64,
                64,
                vec![u8::try_from(n * 20).unwrap(); 64 * 64 * 4],
                &limits,
            )
            .unwrap();
            encoder
                .submit(&source, FrameId::from_raw(n), n * 33_333, n == 2)
                .unwrap();
            let au = encoder.poll_output().unwrap();
            assert_eq!(au.frame().as_raw(), n);
            assert_eq!(au.is_idr(), n == 0 || n == 2);
            if decoder.is_none() {
                let mut admission = HevcGuard::new(configuration, limits, 4).unwrap();
                admission
                    .validate_length_prefixed(au.bytes(), true)
                    .unwrap();
                decoder = Some(
                    HevcDecoder::new(
                        configuration,
                        limits,
                        admission.decoder_record().unwrap().bytes(),
                    )
                    .unwrap(),
                );
            }
            let decoder = decoder.as_mut().unwrap();
            decoder.submit(&au).unwrap();
            let (id, pixels) = decoder.poll_output().unwrap();
            assert_eq!(id, au.frame());
            assert_eq!(pixels.pixels().len(), 64 * 64 * 4);
        }
        encoder.drain().unwrap();
        assert!(matches!(
            encoder.poll_output(),
            Err(NativeError::EndOfStream)
        ));
    }
    #[test]
    fn invalid_geometry_and_stale_frames_refuse_before_native_submission() {
        let l = ProtocolLimits::ABSOLUTE;
        assert!(BgraFrame::new(63, 64, vec![], &l).is_err());
        assert!(BgraFrame::new(64, 64, vec![0; 1], &l).is_err());
        let mut e =
            HevcEncoder::new(config(), l, EncodeBackend::SoftwareExplicit, 30, 1_000_000).unwrap();
        let f = BgraFrame::new(64, 64, vec![0; 64 * 64 * 4], &l).unwrap();
        e.submit(&f, FrameId::FIRST, 0, false).unwrap();
        assert_eq!(
            e.submit(&f, FrameId::FIRST, 0, false),
            Err(NativeError::StaleGeneration)
        );
    }
    #[test]
    fn malformed_annex_b_and_non_baseline_vcl_are_refused() {
        for b in [
            &[0, 0, 1, 2, 1][..],
            &[0, 0, 1, 4, 1][..],
            &[0, 0, 1, 38, 2][..],
            &[1, 2, 3][..],
        ] {
            if b == [0, 0, 1, 2, 1] {
                assert_eq!(annex_b_idr(b), Ok(false));
            } else {
                assert!(annex_b_idr(b).is_err());
            }
        }
    }
}

#[cfg(test)]
mod admission_tests;

#[cfg(test)]
mod rate_tests;

#[cfg(test)]
mod encoder_policy_tests;
