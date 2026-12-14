import XCTest
@testable import FrankenRemote

final class SessionInterruptionTests: XCTestCase {
    let wifi = SessionNetworkPath(online: true, media: [.wifi, .other])
    let cellular = SessionNetworkPath(online: true, media: [.cellular, .other])
    let offline = SessionNetworkPath(online: false, media: [.wifi])

    func testReachableInitialAndRepeatedPathsKeepTheSession() {
        XCTAssertFalse(wifi.interrupts(nil))
        XCTAssertFalse(wifi.interrupts(wifi))
        XCTAssertTrue(offline.interrupts(nil))
        XCTAssertTrue(offline.interrupts(wifi))
        XCTAssertTrue(cellular.interrupts(wifi))
        // A route can change even if the friendly primary label stays "Wi-Fi".
        let wifiOnly = SessionNetworkPath(online: true, media: [.wifi])
        XCTAssertEqual(wifiOnly.description, wifi.description)
        XCTAssertTrue(wifiOnly.interrupts(wifi))
    }

    @MainActor
    func testScanningUsesTheAdvertisedEndpointInViewOnlyBeforeSaving() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let store = HostStore(defaults: defaults, isValidName: { _ in true })
        let settings = AppSettings(defaults: defaults)
        settings.controlOnConnect = true
        settings.playHostAudio = true
        let model = AppModel(store: store, settings: settings, monitor: nil)
        defer { model.disconnect() }
        let code = try XCTUnwrap(MachineLink(text: "fr://studio.tailtest.ts.net:8444?via=fd7a:115c:a1e0::cafe"))

        model.connectSetup(code, scanned: true)
        XCTAssertNil(model.session, "an inactive scanner cannot open a view")
        model.scenePhaseChanged(.active)
        model.connectSetup(code, scanned: true)
        let session = try XCTUnwrap(model.session)
        XCTAssertFalse(session.controlCapable)
        XCTAssertFalse(session.clipboardRequested)
        XCTAssertFalse(session.playbackRequested, "setup verification never enables playback")
        XCTAssertEqual(session.host.port, 8444)
        XCTAssertEqual(session.host.linkAddress, code.address)
        XCTAssertTrue(session.host.dialsDirectly)
        XCTAssertTrue(store.hosts.isEmpty, "a pending handshake cannot save the scanned route")
    }

    @MainActor
    func testReviewingAPastedDualRouteStartsANewViewOnlySetupWithBothFamilies() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let store = HostStore(defaults: defaults, isValidName: { _ in true })
        let settings = AppSettings(defaults: defaults)
        settings.controlOnConnect = true
        let model = AppModel(store: store, settings: settings, monitor: nil)
        model.scenePhaseChanged(.active)
        defer { model.disconnect() }

        let text = "fr://studio.tailtest.ts.net:18443?via=fd7a:115c:a1e0::cafe&alternate=100.64.0.9"
        let pasted = try XCTUnwrap(MachineAddressInput(text, portField: "8443").routedLink)
        var review = MachineLinkReview()
        review.show(pasted)
        XCTAssertNil(model.session)
        let item = try XCTUnwrap(review.current)
        let accepted = try XCTUnwrap(review.take(item.id))
        model.connectSetup(accepted.link, scanned: accepted.scanned)
        let session = try XCTUnwrap(model.session)
        XCTAssertEqual(session.host.port, 18443)
        XCTAssertEqual(session.setup?.alternateRoutePin,
                       "fr-pin-v1 studio.tailtest.ts.net 100.64.0.9 fd7a:115c:a1e0::cafe")
        XCTAssertFalse(session.controlCapable)
        XCTAssertFalse(session.wantsControl)
        XCTAssertFalse(session.clipboardRequested)
        XCTAssertFalse(session.receivesFiles)
        XCTAssertTrue(store.hosts.isEmpty)
    }

    @MainActor
    func testPendingReceiveHandoffRequiresAnOnlineGestureAndKeepsOriginalDestination() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let store = HostStore(defaults: defaults, isValidName: { _ in true })
        let host = try XCTUnwrap(store.add("work.tailtest.ts.net", port: 8443))
        let model = AppModel(store: store, settings: AppSettings(defaults: defaults), monitor: nil)
        model.scenePhaseChanged(.active)
        model.pathChanged(wifi)
        model.connect(host, control: true, receiveFiles: true)
        XCTAssertTrue(model.starting?.receiveFiles == true)

        // All calls stay on the same main-actor turn: preparation never dials.
        model.pathChanged(offline)
        let original = try XCTUnwrap(model.reconnectOffer)
        XCTAssertNil(model.starting)
        XCTAssertNil(model.session)
        XCTAssertNil(original.retirement)
        model.reconnect(original)
        XCTAssertNil(model.starting, "offline taps cannot consume an offer")

        var edited = host
        edited.port = 9443
        store.update(edited)
        model.pathChanged(cellular)
        XCTAssertNil(model.starting, "the new route alone never opens a session")
        model.reconnect(original)
        XCTAssertEqual(model.starting?.host, host)
        XCTAssertTrue(model.starting?.control == true)
        XCTAssertTrue(model.starting?.receiveFiles == false)
        XCTAssertNil(model.reconnectOffer)

        // A second handoff cancels the same wait, issues a new gesture token
        // and cannot turn the original file destination back on.
        model.pathChanged(wifi)
        let again = try XCTUnwrap(model.reconnectOffer)
        XCTAssertNotEqual(again.id, original.id)
        model.reconnect(original)
        XCTAssertNil(model.starting)
        model.reconnect(again)
        XCTAssertTrue(model.starting?.receiveFiles == false)
        model.disconnect()
    }

    @MainActor
    func testInactiveAndBackgroundCannotCompleteAnInterruptedStart() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let model = AppModel(store: HostStore(defaults: defaults, isValidName: { _ in true }),
                             settings: AppSettings(defaults: defaults), monitor: nil)
        let host = SavedHost(id: UUID(), name: "work.tailtest.ts.net", port: 8443)
        model.scenePhaseChanged(.active)
        model.pathChanged(wifi)
        model.connect(host, control: true, receiveFiles: true)
        model.scenePhaseChanged(.background)
        let offer = try XCTUnwrap(model.reconnectOffer)
        model.reconnect(offer)
        XCTAssertNil(model.starting)
        model.scenePhaseChanged(.active)
        model.reconnect(offer)
        XCTAssertNotNil(model.starting)
        model.scenePhaseChanged(.inactive)
        XCTAssertNil(model.starting)
        let next = try XCTUnwrap(model.reconnectOffer)
        XCTAssertNotEqual(next.id, offer.id)
        model.reconnect(next)
        XCTAssertNil(model.starting)
        model.scenePhaseChanged(.active)
        model.reconnect(offer)
        XCTAssertNil(model.starting)
        model.reconnect(next)
        XCTAssertTrue(model.starting?.receiveFiles == false)
        model.disconnect()
    }

    @MainActor
    func testResumeStartsRealHandleWithoutStoredControlOrTransferChoices() async throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let settings = AppSettings(defaults: defaults)
        settings.controlOnConnect = true
        settings.videoResolution = .hd720
        let model = AppModel(store: HostStore(defaults: defaults, isValidName: { _ in true }),
                             settings: settings, monitor: nil)
        let name = "fr-ios-interruption.tail00000.ts.net"
        let host = SavedHost(id: UUID(), name: name, port: 18443,
                             pin: "fr-pin-v1 \(name) 100.64.0.9")
        model.scenePhaseChanged(.active)
        model.pathChanged(wifi)
        model.connect(host, control: true, receiveFiles: true, windowPixels: CGSize(width: 2460, height: 1640))
        let requested = PictureRequest(width: 1280, height: 720)
        XCTAssertEqual(model.starting?.picture, requested)
        settings.videoResolution = .device
        model.pathChanged(cellular)
        model.reconnect(try XCTUnwrap(model.reconnectOffer))
        let deadline = ContinuousClock.now + .seconds(2)
        while model.starting != nil, ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(10))
        }
        let session = try XCTUnwrap(model.session, model.startError ?? "session did not start")
        defer { model.disconnect() }
        XCTAssertEqual(session.requestedPicture, requested)
        XCTAssertTrue(session.controlCapable)
        XCTAssertFalse(session.wantsControl)
        XCTAssertFalse(session.receivesFiles)
        XCTAssertFalse(session.clipboardRequested)

        model.pathChanged(offline)
        XCTAssertNil(model.session)
        let offer = try XCTUnwrap(model.reconnectOffer)
        XCTAssertTrue(offer.retirement?.original === session)
        XCTAssertEqual(offer.host, host)
        XCTAssertEqual(offer.picture, requested)
        XCTAssertEqual(session.phase, .closing)
        model.pathChanged(wifi)
        XCTAssertNil(model.session, "route restoration cannot open a second handle")
        model.reconnect(offer)
        // The first handle never established a desktop. Its terminal event
        // cannot supply the successful service-cleanup proof.
        let cleanup = ContinuousClock.now + .seconds(12)
        while model.starting != nil, ContinuousClock.now < cleanup {
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertNil(model.session)
        XCTAssertNotNil(model.startError)

        // The picker remains usable after an unsuccessful dial terminates.
        // It still waits on the original service, then performs cold admission.
        XCTAssertNil(offer.retirement?.original, "the receipt must release the original resources")
        model.connect(host, control: false, windowPixels: CGSize(width: 900, height: 1300))
        XCTAssertNil(model.session)
        XCTAssertNotNil(model.starting)
        let fresh = ContinuousClock.now + .seconds(2)
        while model.starting != nil, ContinuousClock.now < fresh {
            try await Task.sleep(for: .milliseconds(20))
        }
        let next = try XCTUnwrap(model.session)
        XCTAssertFalse(session === next)
        XCTAssertEqual(next.requestedPicture, PictureRequest(width: 900, height: 1300))
        XCTAssertFalse(next.controlCapable)
        model.retryEndedSession(session)
        model.retryEndedSession(session, viewOnly: true)
        model.disconnect(session)
        XCTAssertTrue(model.session === next, "retired card gestures cannot change the new session")
    }

    @MainActor
    func testDismissingOfferDoesNotBypassOriginalRetirementForPickerStart() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let model = AppModel(store: HostStore(defaults: defaults, isValidName: { _ in true }),
                             settings: AppSettings(defaults: defaults), monitor: nil)
        let name = "fr-ios-interruption.tail00000.ts.net"
        let host = SavedHost(id: UUID(), name: name, port: 18443,
                             pin: "fr-pin-v1 \(name) 100.64.0.9")
        model.scenePhaseChanged(.active)
        model.pathChanged(wifi)
        model.connect(host, control: false)
        let original = try XCTUnwrap(model.session)
        model.pathChanged(cellular)
        XCTAssertTrue(model.reconnectOffer?.retirement?.original === original)
        model.reconnectOffer = nil
        model.connect(host, control: false)
        XCTAssertNil(model.session)
        XCTAssertNotNil(model.starting)
        model.scenePhaseChanged(.inactive)
        XCTAssertNil(model.starting, "an ordinary picker start cannot keep waiting behind Control Center")
        model.scenePhaseChanged(.active)
        XCTAssertNil(model.starting)
        XCTAssertNil(model.session)
        model.connect(host, control: false)
        XCTAssertNotNil(model.starting, "a new picker gesture can wait for the original service")
        model.disconnect()
    }

    @MainActor
    func testClosingAViewFencesAnImmediateSecondPickerStart() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let store = HostStore(defaults: defaults, isValidName: { _ in true })
        let model = AppModel(store: store, settings: AppSettings(defaults: defaults), monitor: nil)
        let host = try XCTUnwrap(store.add("work.tailtest.ts.net", port: 18443))
        model.scenePhaseChanged(.active)
        model.connect(host, control: false)
        let original = try XCTUnwrap(model.session)
        model.disconnect(original)
        XCTAssertTrue(original.phase == .closing || original.phase.isEnded)
        XCTAssertNil(model.session)

        model.connect(host, control: false)
        XCTAssertEqual(model.starting?.host, host)
        XCTAssertNil(model.session)
        model.disconnect()
    }

    @MainActor
    func testPickerReplacementWaitsForOriginalNativeSession() async throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let store = HostStore(defaults: defaults, isValidName: { _ in true })
        let model = AppModel(store: store, settings: AppSettings(defaults: defaults), monitor: nil)
        let originalHost = try XCTUnwrap(store.add("original.tailtest.ts.net", port: 18443))
        let nextHost = try XCTUnwrap(store.add("replacement.tailtest.ts.net", port: 18444))
        model.scenePhaseChanged(.active)
        defer { model.disconnect() }
        model.connect(originalHost, control: false)
        let original = try XCTUnwrap(model.session)

        model.connect(nextHost, control: false)
        XCTAssertTrue(original.phase == .closing || original.phase.isEnded)
        XCTAssertNil(model.session, "a replacement must not dial while the original closes")
        XCTAssertEqual(model.starting?.host, nextHost)

        // Replacing a queued request must still wait for the same original.
        model.connect(originalHost, control: false)
        XCTAssertNil(model.session)
        XCTAssertEqual(model.starting?.host, originalHost)
        let deadline = ContinuousClock.now + .seconds(12)
        while model.starting != nil, ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(20))
        }
        let replacement = try XCTUnwrap(model.session, model.startError ?? "replacement did not start")
        XCTAssertTrue(original.phase.isEnded)
        XCTAssertFalse(replacement === original)
        XCTAssertEqual(replacement.host, originalHost)
    }

    @MainActor
    func testPickerCannotOpenOrReplaceAnOfferOutsideAnActiveScene() throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let model = AppModel(store: HostStore(defaults: defaults, isValidName: { _ in true }),
                             settings: AppSettings(defaults: defaults), monitor: nil)
        let host = SavedHost(id: UUID(), name: "work.tailtest.ts.net", port: 8443)
        model.connect(host, control: true)
        XCTAssertNil(model.session, "launch alone supplies no active-scene evidence")
        XCTAssertNil(model.startError)
        model.scenePhaseChanged(.active)
        model.connect(host, control: true, receiveFiles: true)
        model.scenePhaseChanged(.background)
        let original = try XCTUnwrap(model.reconnectOffer)

        for receive in [false, true] {
            model.connect(host, control: true, receiveFiles: receive)
            XCTAssertNil(model.session)
            XCTAssertNil(model.starting)
            XCTAssertEqual(model.reconnectOffer?.id, original.id)
        }
        model.scenePhaseChanged(.active)
        XCTAssertNil(model.session)
        model.reconnect(original)
        XCTAssertTrue(model.starting?.receiveFiles == false)
        model.disconnect()
    }
}
