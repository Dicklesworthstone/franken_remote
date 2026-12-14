import XCTest
@testable import FrankenRemote

final class AudioPlaybackTests: XCTestCase {
    func testPlaybackIsOffByDefaultAndPersistsOnlyAnExplicitChoice() throws {
        let suite = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        XCTAssertFalse(AppSettings(defaults: defaults).playHostAudio)
        AppSettings(defaults: defaults).playHostAudio = true
        XCTAssertTrue(AppSettings(defaults: defaults).playHostAudio)
        AppSettings(defaults: defaults).playHostAudio = false
        XCTAssertFalse(AppSettings(defaults: defaults).playHostAudio)
    }

    func testSetupVerificationNeverRequestsAudioRegardlessOfPreference() {
        XCTAssertFalse(AudioPlaybackStatus.requested(false, verifyingSetup: false))
        XCTAssertTrue(AudioPlaybackStatus.requested(true, verifyingSetup: false))
        XCTAssertFalse(AudioPlaybackStatus.requested(false, verifyingSetup: true))
        XCTAssertFalse(AudioPlaybackStatus.requested(true, verifyingSetup: true))
    }

    func testARequestedStreamDoesNotClaimDevicePlayback() {
        let status = AudioPlaybackStatus(requested: true)
        XCTAssertEqual(status.title(), "Opening host audio…")
        XCTAssertFalse(status.active)
        XCTAssertFalse(status.acknowledged)
        XCTAssertEqual(status.submitted, 0)
        XCTAssertTrue(status.adjustable)
        XCTAssertEqual(AudioPlaybackStatus().title(), "Host audio off")
    }

    func testConfigurationAcknowledgmentAloneIsNotPlaying() {
        var native = snapshot()
        native.acknowledged = true
        XCTAssertEqual(AudioPlaybackStatus(native).title(), "Waiting for host sound…")
        native.submitted = 99 // Earlier generations do not imply current activity.
        XCTAssertEqual(AudioPlaybackStatus(native).title(), "Waiting for host sound…")
        native.active = true
        XCTAssertEqual(AudioPlaybackStatus(native).title(), "Playing host audio")
    }

    func testMuteAndZeroVolumeAreDistinctPreferences() {
        var native = snapshot()
        native.active = true
        native.muted = true
        XCTAssertEqual(AudioPlaybackStatus(native).title(), "Host audio muted")
        native.muted = false
        native.volume_percent = 0
        XCTAssertEqual(AudioPlaybackStatus(native).title(), "Host audio muted")
        native.volume_percent = 63
        let status = AudioPlaybackStatus(native)
        XCTAssertEqual(status.title(), "Playing host audio")
        XCTAssertEqual(status.volumePercent, 63)
        XCTAssertFalse(status.muted)
    }

    func testHostWithoutPlaybackIsUnavailableEvenWhenNativeOwnerIsDisabled() {
        var native = snapshot()
        native.reason = UInt32(FR_AUDIO_NOT_SELECTED)
        native.enabled = false
        native.cleanup_complete = true
        let status = AudioPlaybackStatus(native)
        XCTAssertEqual(status.title(), "Audio unavailable on this host")
        XCTAssertFalse(status.adjustable)
    }

    func testStoppedOwnerWaitsForActualCleanupAndKeepsItsCounters() {
        var native = snapshot()
        native.reason = UInt32(FR_AUDIO_STOPPED)
        native.enabled = false
        native.active = true // A stale earlier snapshot cannot override Stop.
        native.submitted = 45
        native.dropped_packets = 3
        native.resets = 2
        native.expired_generations = 1
        native.failed_generations = 4
        let stopping = AudioPlaybackStatus(native)
        XCTAssertEqual(stopping.title(), "Stopping host audio…")
        XCTAssertFalse(stopping.adjustable)
        XCTAssertEqual(stopping.submitted, 45)
        XCTAssertEqual(stopping.droppedPackets, 3)
        XCTAssertEqual(stopping.resets, 2)
        XCTAssertEqual(stopping.expiredGenerations, 1)
        XCTAssertEqual(stopping.failedGenerations, 4)
        native.cleanup_complete = true
        XCTAssertEqual(AudioPlaybackStatus(native).title(), "Host audio off")
    }

    func testExpiredAndFailedGenerationsCannotClaimPlaybackFromOldReceipts() {
        var native = snapshot()
        native.active = true
        native.submitted = 45
        native.reason = UInt32(FR_AUDIO_EXPIRED)
        XCTAssertEqual(AudioPlaybackStatus(native).title(), "Waiting for fresh host audio…")
        native.reason = UInt32(FR_AUDIO_FAILED)
        XCTAssertEqual(AudioPlaybackStatus(native).title(), "Host audio interrupted")
    }

    func testEndedSessionDoesNotClaimCurrentPlayback() {
        var native = snapshot()
        native.active = true
        XCTAssertEqual(AudioPlaybackStatus(native).title(ended: true), "Stopping host audio…")
        native.cleanup_complete = true
        XCTAssertEqual(AudioPlaybackStatus(native).title(ended: true), "Host audio off")
    }

    func testUnknownReasonDoesNotTrapOrImplyActivity() {
        var native = snapshot()
        native.active = true
        native.reason = .max
        let status = AudioPlaybackStatus(native)
        XCTAssertEqual(status.title(), "Host audio unavailable")
        XCTAssertFalse(status.adjustable)
    }

    func testVolumeRejectsNonfiniteValuesAndBoundsBeforeIntegerConversion() {
        XCTAssertNil(AudioPlaybackStatus.volumePercent(.nan))
        XCTAssertNil(AudioPlaybackStatus.volumePercent(.infinity))
        XCTAssertNil(AudioPlaybackStatus.volumePercent(-.infinity))
        XCTAssertEqual(AudioPlaybackStatus.volumePercent(-Double.greatestFiniteMagnitude), 0)
        XCTAssertEqual(AudioPlaybackStatus.volumePercent(Double.greatestFiniteMagnitude), 100)
        XCTAssertEqual(AudioPlaybackStatus.volumePercent(37.5), 38)
        XCTAssertEqual(AudioPlaybackStatus.volumePercent(0), 0)
        XCTAssertEqual(AudioPlaybackStatus.volumePercent(100), 100)
    }

    private func snapshot() -> FrAudioStatus {
        var native = FrAudioStatus()
        native.requested = true
        native.enabled = true
        native.volume_percent = 100
        return native
    }
}
