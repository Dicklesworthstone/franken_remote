//! Historical viewer totals from the last native connection attempt. They carry
//! no per-frame timestamps, controller input snapshots or physical scanout proof.

use super::{CodecPathKind, TransportKind};
use fr_wire::quality_decision::{Decision, Mode, Reason};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeCompletion {
    pub last_attempt_media: Option<NativeMediaSummary>,
    pub terminal_note: Option<String>,
}

impl NativeCompletion {
    pub(super) fn sanitize_note(&mut self) {
        if let Some(note) = &mut self.terminal_note {
            *note = super::sanitize_diagnostic_text(note);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeMediaSummary {
    pub transport: TransportKind,
    pub decoder_backend: CodecPathKind,
    pub decoded: u64,
    pub compositor_submissions: u64,
    pub decoded_picture: Option<(u32, u32)>,
    pub repair_requests: u64,
    pub recovered_streams: u64,
    pub presented_age_reports: u64,
    pub presented_age_p50_us_at_most: Option<u64>,
    pub presented_age_p95_us_at_most: Option<u64>,
    pub host_quality_decisions_received: u64,
    pub last_host_quality_decision: Option<ReportedQualityDecision>,
}

/// An advisory received from the host. Applied and pending encoder settings
/// are distinct from measured delivery and from a replayable controller step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportedQualityDecision {
    pub sequence: u64,
    pub capture_interval_us: u32,
    #[serde(with = "ModeDef")]
    pub mode: Mode,
    #[serde(with = "ReasonDef")]
    pub reason: Reason,
    pub applied_bitrate_bps: Option<u32>,
    pub pending_bitrate_bps: Option<u32>,
}

impl From<Decision> for ReportedQualityDecision {
    fn from(value: Decision) -> Self {
        Self {
            sequence: value.sequence,
            capture_interval_us: value.capture_interval_us,
            mode: value.mode,
            reason: value.reason,
            applied_bitrate_bps: value.applied_bitrate_bps,
            pending_bitrate_bps: value.pending_bitrate_bps,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Mode", rename_all = "snake_case")]
enum ModeDef {
    Active,
    Idle,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Reason", rename_all = "snake_case")]
enum ReasonDef {
    Hold,
    SourceWork,
    SendAdmission,
    CaptureCredit,
    ReceiverBacklog,
    DecoderWork,
    HeadroomProbe,
    VerifiedIdle,
    ChangedAfterIdle,
    EvidenceGap,
}
