import XCTest
@testable import FrankenRemote

final class HostStoreTests: XCTestCase {
    private var defaults: UserDefaults!
    private let suite = "fr.tests.hoststore"

    override func setUp() {
        defaults = UserDefaults(suiteName: suite)
        defaults.removePersistentDomain(forName: suite)
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
    }

    /// The app's real name check: the Rust core through the C ABI.
    private func store() -> HostStore {
        HostStore(defaults: defaults, isValidName: { $0.withCString { fr_host_name_valid($0) } })
    }

    func testNamesAreNormalizedAndOnlyTailnetNamesAreAccepted() {
        XCTAssertEqual(HostStore.normalize("  https://Mac-Studio.tail1f21e.TS.net.:8443/x "),
                       "mac-studio.tail1f21e.ts.net")
        let s = store()
        XCTAssertNil(s.problem(with: "mac-studio.tail1f21e.ts.net"))
        XCTAssertEqual(s.problem(with: ""), .empty)
        for bad in ["100.89.198.71", "mac-studio", "mac.example.com", "a.b.c.ts.net"] {
            XCTAssertEqual(s.problem(with: bad), .notTailnetName, bad)
        }
        XCTAssertNotNil(s.add("mac-studio.tail1f21e.ts.net", port: 8443))
        XCTAssertEqual(s.problem(with: "MAC-STUDIO.tail1f21e.ts.net"), .duplicate)
        XCTAssertNil(s.add("mac.example.com", port: 8443))
        XCTAssertNil(s.add("other.tail1f21e.ts.net", port: 0))
    }

    func testASetupLinkIsSavedOnlyAfterItConnects() throws {
        let s = store()
        let url = try XCTUnwrap(URL(string: "frs://MAC.tailtest.ts.net:18443"))
        let link = try XCTUnwrap(MachineLink(url))
        XCTAssertEqual(link.name, "mac.tailtest.ts.net")
        XCTAssertEqual(link.port, 18443)
        XCTAssertTrue(s.hosts.isEmpty)

        let setup = try XCTUnwrap(s.prepareSetup(link))
        XCTAssertTrue(s.hosts.isEmpty)
        XCTAssertFalse(s.finishSetup(setup, verifiedPin: "fr-pin-v1 other.tailtest.ts.net 100.64.0.1"))
        XCTAssertTrue(s.hosts.isEmpty)
        XCTAssertTrue(s.finishSetup(setup, verifiedPin: "fr-pin-v1 mac.tailtest.ts.net 100.64.0.1"))
        var host = try XCTUnwrap(s.host(setup.host.id))
        host.nickname = "Work"
        host.pin = "fr-pin-v1 mac.tailtest.ts.net 100.64.0.1"
        host.direct = true
        s.update(host)
        let shared = try XCTUnwrap(host.shareURL)
        XCTAssertEqual(shared.absoluteString, "fr://mac.tailtest.ts.net:18443")
        XCTAssertEqual(MachineLink(shared), link)
        XCTAssertEqual(s.prepareSetup(link)?.host, host)

        let different = try XCTUnwrap(MachineLink(try XCTUnwrap(URL(string: "fr://mac.tailtest.ts.net"))))
        XCTAssertEqual(different.port, 8443)
        XCTAssertEqual(s.prepareSetup(different)?.host.port, 8443)
        XCTAssertEqual(s.hosts, [host])
        XCTAssertEqual(store().hosts, [host])
    }

    func testFirstLinkUsesTheListeningFamilyWithoutTrustingAnUnverifiedPin() throws {
        let s = store()
        let route = "fd7a:115c:a1e0::cafe"
        let text = "fr://mac.tailtest.ts.net:8444?via="+route
        let link = try XCTUnwrap(MachineLink(text: text))
        XCTAssertTrue(s.hosts.isEmpty)
        XCTAssertEqual(MachineAddressInput(text, portField: "8443").linkAddress, route)
        let setup = try XCTUnwrap(s.prepareSetup(link))
        let host = setup.host
        XCTAssertNil(host.pin)
        XCTAssertTrue(host.dialsDirectly)
        XCTAssertEqual(host.connectionPin, "fr-pin-v1 mac.tailtest.ts.net "+route)
        XCTAssertEqual(host.shareURL.flatMap(MachineLink.init), link)
        XCTAssertFalse(s.finishSetup(setup, verifiedPin: "fr-pin-v1 mac.tailtest.ts.net 100.64.0.1"))
        XCTAssertTrue(s.hosts.isEmpty)
        XCTAssertTrue(s.finishSetup(setup, verifiedPin: try XCTUnwrap(host.connectionPin)))
        let other = try XCTUnwrap(MachineLink(text: "fr://mac.tailtest.ts.net:8444?via=fd7a:115c:a1e0::abcd"))
        XCTAssertNil(s.prepareSetup(other))
        XCTAssertEqual(store().host(host.id)?.pin, host.connectionPin)
        s.forgetPin(host.id)
        XCTAssertNil(s.host(host.id)?.connectionPin)
        XCTAssertEqual(s.host(host.id)?.dialsDirectly, false)
    }

    func testLinkRouteIsOneCanonicalTailnetNodeAddress() throws {
        XCTAssertEqual(MachineLink(text: "fr://mac.tailtest.ts.net?via=100.65.1.2")?.address, "100.65.1.2")
        XCTAssertEqual(MachineLink(text: "fr://mac.tailtest.ts.net?via=FD7A:115C:A1E0:0:0:0:0:F")?.address, "fd7a:115c:a1e0::f")
        for value in ["", "8.8.8.8", "127.0.0.1", "100.100.100.100", "100.115.92.3",
                      "::1", "::ffff:100.65.2.3", "fd7a:115c:a1e0:b1a::1", "fd7a:115c:a1e0::53",
                      "fd7a:115c:a1e0::1%25en0", "100.65.1.2&control=1", "100.65.1.2?via=100.65.1.3",
                      "100.65.1.2#anything", "100.65.1.2,100.65.1.3"] {
            XCTAssertNil(MachineLink(text: "fr://mac.tailtest.ts.net?via="+value), value)
        }
    }

    func testPastingALinkIntoTheEditorUsesItsOwnPortAndDoesNotConnect() {
        let s = store()
        let input = MachineAddressInput("  fr://MAC.tailtest.ts.net:18443\n", portField: "9443")
        XCTAssertEqual(input.name, "mac.tailtest.ts.net")
        XCTAssertEqual(input.port, 18443)
        XCTAssertTrue(input.portFromLink)
        XCTAssertNil(s.problem(with: input.name))
        XCTAssertTrue(s.hosts.isEmpty)
        XCTAssertEqual(MachineAddressInput("frs://mac.tailtest.ts.net", portField: "9443").port, 8443)
        let manual = MachineAddressInput(" Mac.tailtest.ts.net ", portField: "9443")
        XCTAssertEqual(manual.name, input.name)
        XCTAssertEqual(manual.port, 9443)
        XCTAssertFalse(manual.portFromLink)
        XCTAssertNil(MachineAddressInput(manual.name, portField: "0").port)
        let malformed = MachineAddressInput("fr://mac.tailtest.ts.net?token=abc", portField: "8443")
        XCTAssertEqual(s.problem(with: malformed.name), .notTailnetName)
    }

    func testManualEntryKeepsThePortAndSeparateListeningAddress() {
        let input = MachineAddressInput("HTTPS://Mac.tailtest.ts.net.:8444/", portField: "8443",
                                        addressField: " FD7A:115C:A1E0::CAFE ")
        XCTAssertEqual(input.name, "mac.tailtest.ts.net")
        XCTAssertEqual(input.port, 8444)
        XCTAssertTrue(input.portFromName)
        XCTAssertEqual(input.linkAddress, "fd7a:115c:a1e0::cafe")
        for suffix in ["", "0", "65536", "wrong"] {
            XCTAssertNil(MachineAddressInput("mac.tailtest.ts.net:\(suffix)", portField: "8443").port)
        }
        let invalid = MachineAddressInput(input.name, portField: "8443", addressField: "::1")
        XCTAssertTrue(invalid.invalidAddress)
        let link = MachineAddressInput("fr://mac.tailtest.ts.net?via=100.65.1.2", portField: "8443",
                                       addressField: "invalid hidden field")
        XCTAssertTrue(link.addressFromLink)
        XCTAssertFalse(link.invalidAddress)
        XCTAssertEqual(link.linkAddress, "100.65.1.2")
    }

    func testAReviewedNewAddressFamilyKeepsTheOriginalPinUntilTheSessionVerifiesIt() throws {
        let s = store()
        let previous = try XCTUnwrap(s.add("mac.tailtest.ts.net", port: 8443))
        let oldPin = "fr-pin-v1 mac.tailtest.ts.net 100.64.0.1"
        s.recordPin(oldPin, for: previous.id)
        let link = try XCTUnwrap(MachineLink(text: "fr://mac.tailtest.ts.net:8443?via=fd7a:115c:a1e0::cafe"))
        let setup = try XCTUnwrap(s.prepareSetup(link))
        let reviewed = setup.host
        XCTAssertEqual(reviewed.id, previous.id)
        XCTAssertTrue(reviewed.dialsDirectly)
        XCTAssertEqual(reviewed.pin, oldPin)
        let dial = try XCTUnwrap(reviewed.connectionPin)
        XCTAssertEqual(dial, "fr-pin-v1 mac.tailtest.ts.net fd7a:115c:a1e0::cafe")
        XCTAssertNil(s.host(previous.id)?.linkAddress)
        XCTAssertTrue(s.finishSetup(setup, verifiedPin: dial))
        XCTAssertEqual(store().host(previous.id)?.pin, oldPin + " fd7a:115c:a1e0::cafe")
        let different = try XCTUnwrap(MachineLink(text: "fr://mac.tailtest.ts.net:8443?via=fd7a:115c:a1e0::abcd"))
        XCTAssertNil(s.prepareSetup(different))
    }

    func testScanningANewPortKeepsTheSavedRowUntilVerification() throws {
        let s = store()
        let host = try XCTUnwrap(s.add("mac.tailtest.ts.net", port: 8443, nickname: "Studio"))
        let pin = "fr-pin-v1 mac.tailtest.ts.net 100.65.1.2"
        s.recordPin(pin, for: host.id)
        var edited = try XCTUnwrap(s.host(host.id))
        let link = try XCTUnwrap(MachineLink(text: "fr://mac.tailtest.ts.net:8444?via=100.65.1.2"))
        let first = try XCTUnwrap(s.prepareSetup(link, refreshRoute: true))
        XCTAssertEqual(first.host.port, 8444)
        XCTAssertEqual(s.host(host.id)?.port, 8443)
        edited.port = 8445
        s.update(edited)
        XCTAssertFalse(s.finishSetup(first, verifiedPin: pin))
        XCTAssertEqual(s.host(host.id)?.port, 8445)
        let next = try XCTUnwrap(s.prepareSetup(link, refreshRoute: true))
        edited.nickname = "Renamed while connecting"
        s.update(edited)
        XCTAssertTrue(s.finishSetup(next, verifiedPin: pin))
        let accepted = try XCTUnwrap(s.host(host.id))
        XCTAssertEqual(accepted.id, host.id)
        XCTAssertEqual(accepted.port, 8444)
        XCTAssertEqual(accepted.nickname, "Renamed while connecting")
        XCTAssertEqual(accepted.pin, pin)
        XCTAssertEqual(accepted.linkAddress, "100.65.1.2")
        XCTAssertEqual(s.hosts, [accepted])
    }

    func testANewCodeCanReplaceAnOldRoutingHintWithoutChangingThePin() throws {
        let s = store()
        let host = try XCTUnwrap(s.add("mac.tailtest.ts.net", port: 8443, linkAddress: "100.65.1.2"))
        let pin = "fr-pin-v1 mac.tailtest.ts.net 100.65.1.2"
        s.recordPin(pin, for: host.id)
        let link = try XCTUnwrap(MachineLink(text: "fr://mac.tailtest.ts.net:8443"))
        XCTAssertEqual(s.prepareSetup(link)?.host.linkAddress, "100.65.1.2")
        let scanned = try XCTUnwrap(s.prepareSetup(link, refreshRoute: true))
        XCTAssertFalse(scanned.host.dialsDirectly)
        XCTAssertTrue(s.finishSetup(scanned, verifiedPin: pin))
        XCTAssertEqual(s.host(host.id)?.pin, pin)
        XCTAssertNil(s.host(host.id)?.linkAddress)
    }

    func testDualStackSetupStoresOnlyTheAddressThatAnswered() throws {
        let s = store()
        let link = try XCTUnwrap(MachineLink(text: "fr://mac.tailtest.ts.net:8449?via=fd7a:115c:a1e0::cafe&alternate=100.65.1.2"))
        let setup = try XCTUnwrap(s.prepareSetup(link, refreshRoute: true))
        let offered = "fr-pin-v1 mac.tailtest.ts.net 100.65.1.2 fd7a:115c:a1e0::cafe"
        XCTAssertEqual(setup.alternateRoutePin, offered)
        XCTAssertFalse(s.finishSetup(setup, verifiedPin: offered))
        XCTAssertFalse(s.finishSetup(setup, verifiedPin: "fr-pin-v1 mac.tailtest.ts.net 100.65.1.3"))
        XCTAssertTrue(s.hosts.isEmpty)
        let authenticated = "fr-pin-v1 mac.tailtest.ts.net 100.65.1.2"
        XCTAssertTrue(s.finishSetup(setup, verifiedPin: authenticated))
        let saved = try XCTUnwrap(store().hosts.first)
        XCTAssertEqual(saved.port, 8449)
        XCTAssertEqual(saved.linkAddress, "100.65.1.2")
        XCTAssertEqual(saved.connectionPin, authenticated)
        XCTAssertEqual(saved.pin, authenticated)
    }

    func testDualStackSetupNeverDialsAnAddressThatConflictsWithTheSavedPin() throws {
        let s = store()
        let host = try XCTUnwrap(s.add("mac.tailtest.ts.net", port: 8443))
        let original = "fr-pin-v1 mac.tailtest.ts.net 100.65.1.2 fd7a:115c:a1e0::a"
        s.recordPin(original, for: host.id)
        let link = try XCTUnwrap(MachineLink(text: "fr://mac.tailtest.ts.net:8449?via=fd7a:115c:a1e0::b&alternate=100.65.1.2"))
        let accepted = try XCTUnwrap(s.prepareSetup(link, refreshRoute: true))
        XCTAssertNil(accepted.alternateRoutePin)
        XCTAssertEqual(accepted.host.linkAddress, "100.65.1.2")
        XCTAssertFalse(s.finishSetup(accepted, verifiedPin: "fr-pin-v1 mac.tailtest.ts.net fd7a:115c:a1e0::b"))
        XCTAssertTrue(s.finishSetup(accepted, verifiedPin: "fr-pin-v1 mac.tailtest.ts.net 100.65.1.2"))
        XCTAssertEqual(s.host(host.id)?.pin, original)
        XCTAssertEqual(s.host(host.id)?.port, 8449)
    }

    func testMachineLinkRejectsCredentialsAmbiguousTargetsAndUnusablePorts() {
        for raw in [
            "https://mac.tailtest.ts.net", "fr://100.64.0.1", "fr://mac", "fr://mac.example.com",
            "fr://a.b.c.ts.net", "fr://mac.tailtest.ts.net:0", "fr://mac.tailtest.ts.net:65536",
            "fr://mac.tailtest.ts.net:", "fr://person@mac.tailtest.ts.net",
            "fr://mac.tailtest.ts.net?control=1", "fr://mac.tailtest.ts.net?token=abc",
            "fr://mac.tailtest.ts.net#pin", "fr://mac.tailtest.ts.net/file",
            "fr://mac%2etailtest.ts.net", "fr://mac.tailtest.ts.net/%00",
            "fr://mac.tailtest.ts.net?alternate=100.65.1.2",
            "fr://mac.tailtest.ts.net?via=100.65.1.2&alternate=100.65.1.3",
            "fr://mac.tailtest.ts.net?via=fd7a:115c:a1e0::cafe&alternate=10.0.0.1",
            "fr://mac.tailtest.ts.net?via=fd7a:115c:a1e0::cafe&alternate=100.65.1.2&control=1"
        ] {
            XCTAssertNil(URL(string: raw).flatMap(MachineLink.init), raw)
        }
    }

    func testHostsPersistAndPinsAreRecordedOnlyForTheirOwnNameAndNeverReplaced() throws {
        let s = store()
        let host = try XCTUnwrap(s.add("mac.tailtest.ts.net", port: 18443, nickname: "Mac"))
        s.recordPin("fr-pin-v1 other.tailtest.ts.net 100.64.0.2", for: host.id)
        XCTAssertNil(s.host(host.id)?.pin, "a pin for another name is ignored")
        s.recordPin("fr-pin-v1 mac.tailtest.ts.net 100.64.0.1", for: host.id)
        XCTAssertEqual(s.host(host.id)?.pin, "fr-pin-v1 mac.tailtest.ts.net 100.64.0.1")
        s.recordPin("fr-pin-v1 mac.tailtest.ts.net 100.64.0.9", for: host.id)
        XCTAssertEqual(s.host(host.id)?.pin, "fr-pin-v1 mac.tailtest.ts.net 100.64.0.1",
                       "only the user's explicit forget replaces a pin")
        // A pin that keeps every saved address and adds a new family is
        // recorded (the core admitted the family and pinned it)...
        s.recordPin("fr-pin-v1 mac.tailtest.ts.net 100.64.0.1 fd7a:115c:a1e0::1", for: host.id)
        XCTAssertEqual(s.host(host.id)?.pin, "fr-pin-v1 mac.tailtest.ts.net 100.64.0.1 fd7a:115c:a1e0::1")
        // ...but one that drops a saved address never replaces it.
        s.recordPin("fr-pin-v1 mac.tailtest.ts.net fd7a:115c:a1e0::1 100.64.0.9", for: host.id)
        XCTAssertEqual(s.host(host.id)?.pin, "fr-pin-v1 mac.tailtest.ts.net 100.64.0.1 fd7a:115c:a1e0::1")
        let reloaded = store()
        XCTAssertEqual(reloaded.hosts.map(\.name), ["mac.tailtest.ts.net"])
        XCTAssertEqual(reloaded.hosts.first?.title, "Mac")
        reloaded.forgetPin(host.id)
        XCTAssertNil(reloaded.host(host.id)?.pin)
        // Renaming drops the pin: it belonged to the old name.
        reloaded.recordPin("fr-pin-v1 mac.tailtest.ts.net 100.64.0.1", for: host.id)
        var renamed = try XCTUnwrap(reloaded.host(host.id))
        renamed.name = "mac2.tailtest.ts.net"
        reloaded.update(renamed)
        XCTAssertNil(reloaded.host(host.id)?.pin)
    }

    func testTheRustCoreRefusesASessionForAnInvalidNameWithoutStartingOne() {
        var out: FrHandle = 0
        let status: Int32 = "not-a-tailnet-name.example".withCString { name in
            var config = FrConfig(host: name, port: 8443, control: false, direct: false, pin: nil,
                                  picture_width: 0, picture_height: 0)
            return fr_session_start(&config, &out)
        }
        XCTAssertEqual(status, FR_INVALID)
        XCTAssertEqual(out, 0)
        XCTAssertEqual(fr_session_free(12345), FR_STALE)
    }
}
