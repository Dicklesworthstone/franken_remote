import Foundation

/// Local preference and content-free observations from the original Rust audio
/// owner. Acknowledgment alone never means PCM reached the device.
struct AudioPlaybackStatus: Equatable {
    let requested: Bool
    let enabled: Bool
    let acknowledged: Bool
    let active: Bool
    let cleanupComplete: Bool
    let muted: Bool
    let volumePercent: UInt32
    let reason: UInt32
    let submitted: UInt64
    let droppedPackets: UInt64
    let resets: UInt64
    let expiredGenerations: UInt64
    let failedGenerations: UInt64

    init(requested: Bool = false) {
        self.requested = requested
        enabled = requested
        acknowledged = false
        active = false
        cleanupComplete = !requested
        muted = false
        volumePercent = 100
        reason = UInt32(FR_AUDIO_NONE)
        submitted = 0
        droppedPackets = 0
        resets = 0
        expiredGenerations = 0
        failedGenerations = 0
    }

    init(_ native: FrAudioStatus) {
        requested = native.requested
        enabled = native.enabled
        acknowledged = native.acknowledged
        active = native.active
        cleanupComplete = native.cleanup_complete
        muted = native.muted
        volumePercent = min(native.volume_percent, 100)
        reason = native.reason
        submitted = native.submitted
        droppedPackets = native.dropped_packets
        resets = native.resets
        expiredGenerations = native.expired_generations
        failedGenerations = native.failed_generations
    }

    static func requested(_ preference: Bool, verifyingSetup: Bool) -> Bool {
        preference && !verifyingSetup
    }

    static func volumePercent(_ value: Double) -> UInt32? {
        guard value.isFinite else { return nil }
        return UInt32(min(100, max(0, value)).rounded())
    }

    var adjustable: Bool {
        requested && enabled && (reason == UInt32(FR_AUDIO_NONE)
            || reason == UInt32(FR_AUDIO_FAILED) || reason == UInt32(FR_AUDIO_EXPIRED))
    }

    func title(ended: Bool = false) -> String {
        guard requested else { return "Host audio off" }
        if ended || reason == UInt32(FR_AUDIO_STOPPED) {
            return cleanupComplete ? "Host audio off" : "Stopping host audio…"
        }
        switch reason {
        case UInt32(FR_AUDIO_NOT_SELECTED): return "Audio unavailable on this host"
        case UInt32(FR_AUDIO_FAILED): return "Host audio interrupted"
        case UInt32(FR_AUDIO_EXPIRED): return "Waiting for fresh host audio…"
        case UInt32(FR_AUDIO_NONE):
            guard enabled else { return cleanupComplete ? "Host audio off" : "Stopping host audio…" }
            guard active else {
                return acknowledged ? "Waiting for host sound…" : "Opening host audio…"
            }
            return muted || volumePercent == 0 ? "Host audio muted" : "Playing host audio"
        default: return "Host audio unavailable"
        }
    }
}
