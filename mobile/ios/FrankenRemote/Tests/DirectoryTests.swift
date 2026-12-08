import XCTest
@testable import FrankenRemote

/// The tailnet directory as the app reads it: the core's JSON decoded
/// exactly (nothing invented), listed machines opened at their listed
/// addresses, and the real C ABI reporting a failed fetch.
final class DirectoryTests: XCTestCase {
    private let listed = """
    {"status":"ok","via":"mac-mini-old.tail1f21e.ts.net","truncated":false,"machines":[
     {"name":"mac-mini-old.tail1f21e.ts.net","node_id":"nA1CNTRL","os":"macOS","online":true,"serving":true,
      "ipv4":"100.70.0.1","ipv6":"fd7a:115c:a1e0::1","pin":"fr-pin-v1 mac-mini-old.tail1f21e.ts.net 100.70.0.1 fd7a:115c:a1e0::1"},
     {"name":"mac-studio.tail1f21e.ts.net","node_id":"nB2CNTRL","os":"macOS","online":true,"serving":false,
      "ipv4":null,"ipv6":"fd7a:115c:a1e0::2","pin":"fr-pin-v1 mac-studio.tail1f21e.ts.net fd7a:115c:a1e0::2"},
     {"name":"odd.sub.tail1f21e.ts.net","node_id":"nC3CNTRL","os":"","online":false,"serving":false,
      "ipv4":"100.70.0.3","ipv6":null,"pin":null}]}
    """

    func testAListingDecodesExactlyWhatTheHostSent() throws {
        guard case .listed(let via, let machines, let truncated)? = DirectoryResult.parse(listed) else {
            return XCTFail("not a listing")
        }
        XCTAssertEqual(via, "mac-mini-old.tail1f21e.ts.net")
        XCTAssertFalse(truncated)
        XCTAssertEqual(machines.map(\.machine), ["mac-mini-old", "mac-studio", "odd"])
        XCTAssertEqual(machines.map(\.serving), [true, false, false])
        XCTAssertEqual(machines[1].ipv6, "fd7a:115c:a1e0::2")
        XCTAssertNil(machines[1].ipv4)
        XCTAssertEqual(machines[1].nodeID, "nB2CNTRL")
        XCTAssertNil(machines[2].pin)

        // A listed machine opens directly at its listed addresses...
        let studio = try XCTUnwrap(machines[1].host(port: 8443))
        XCTAssertEqual(studio.name, "mac-studio.tail1f21e.ts.net")
        XCTAssertEqual(studio.pin, "fr-pin-v1 mac-studio.tail1f21e.ts.net fd7a:115c:a1e0::2")
        XCTAssertTrue(studio.dialsDirectly)
        // ...and one the app cannot name (no pin) or a zero port never opens.
        XCTAssertNil(machines[2].host(port: 8443))
        XCTAssertNil(machines[1].host(port: 0))
    }

    func testRefusalsAndFailuresStayTypedAndIncompleteDocumentsAreRejected() {
        let disabled = DirectoryResult.parse(#"{"status":"refused","via":"a.tailtest.ts.net","reason":"directory_disabled"}"#)
        XCTAssertEqual(disabled, .refused(via: "a.tailtest.ts.net", .disabled))
        XCTAssertEqual(DirectoryResult.parse(#"{"status":"refused","via":"a.tailtest.ts.net","reason":"directory_unavailable"}"#),
                       .refused(via: "a.tailtest.ts.net", .unavailable))
        XCTAssertEqual(DirectoryResult.parse(#"{"status":"refused","via":"a.tailtest.ts.net","reason":"required_capability"}"#),
                       .refused(via: "a.tailtest.ts.net", .unsupported))
        XCTAssertEqual(DirectoryResult.parse(#"{"status":"refused","via":"a.tailtest.ts.net","reason":"permission_denied"}"#),
                       .refused(via: "a.tailtest.ts.net", .denied))
        XCTAssertEqual(DirectoryResult.parse(#"{"status":"failed","via":"a.tailtest.ts.net","end":2,"detail":"Tailnet(NameUnresolved)"}"#),
                       .failed(via: "a.tailtest.ts.net", end: 2, detail: "Tailnet(NameUnresolved)"))
        XCTAssertTrue(DirectoryRefusal.disabled.message(via: "mini").contains("--directory"))
        // Planted negatives: nothing partial or unknown becomes a listing.
        for bad in ["", "{}", "not json",
                    #"{"status":"ok","via":"a.tailtest.ts.net","truncated":false}"#,
                    #"{"status":"ok","via":"a.tailtest.ts.net","machines":[]}"#,
                    #"{"status":"refused","via":"a.tailtest.ts.net"}"#,
                    #"{"status":"failed","via":"a.tailtest.ts.net","detail":"x"}"#,
                    #"{"status":"maybe","via":"a.tailtest.ts.net"}"#] {
            XCTAssertNil(DirectoryResult.parse(bad), bad)
        }
    }

    func testOnlyRecentTypedMachinesAreAskedNeverDirectoryOnes() {
        let now = Date()
        func host(_ name: String, _ age: TimeInterval?, direct: Bool? = nil) -> SavedHost {
            SavedHost(id: UUID(), name: name, port: 8443, nickname: nil,
                      pin: direct == true ? "fr-pin-v1 \(name) 100.64.0.1" : nil,
                      lastConnected: age.map { now.addingTimeInterval(-$0) }, direct: direct)
        }
        let hosts = [host("old.tailtest.ts.net", 900), host("never.tailtest.ts.net", nil),
                     host("listed.tailtest.ts.net", 1, direct: true),
                     host("new.tailtest.ts.net", 10), host("mid.tailtest.ts.net", 100)]
        XCTAssertEqual(AppModel.directoryCandidates(hosts).map(\.name),
                       ["new.tailtest.ts.net", "mid.tailtest.ts.net", "old.tailtest.ts.net"])
        XCTAssertEqual(AppModel.directoryCandidates([]), [])
    }

    @MainActor
    func testAConnectionWaitsForTheExistingDirectoryRequest() async throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let store = HostStore(defaults: defaults, isValidName: { _ in true })
        let host = try XCTUnwrap(store.add("studio.fixture.ts.net", port: 8443))
        let began = expectation(description: "The original directory request is in flight")
        let directory = HeldDirectory(began: began)
        let model = AppModel(store: store, settings: AppSettings(defaults: defaults),
                             directory: directory, monitor: nil)
        model.scenePhaseChanged(.active)
        let original = Task { await model.refreshDirectory() }
        await fulfillment(of: [began], timeout: 2)
        XCTAssertEqual(model.listingFrom, host.name)

        let repeated = Task { await model.refreshDirectory() }
        await Task.yield()
        model.connect(host, control: false)
        XCTAssertEqual(model.starting?.host, host)
        XCTAssertNil(model.session)
        // Cancel the user action without opening a real connection. The
        // original lookup still owns the slot until its native reply.
        model.disconnect()
        XCTAssertEqual(model.listingFrom, host.name)
        directory.finish()
        await original.value
        await repeated.value
        XCTAssertEqual(directory.requests, 1)
        XCTAssertNil(model.listingFrom)
        XCTAssertNil(model.session)
    }

    @MainActor
    func testRemovingTheOnlySavedHostKeepsDiscoveredMachinesAcrossRelaunch() async throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let store = HostStore(defaults: defaults, isValidName: { _ in true })
        let result = try XCTUnwrap(DirectoryResult.parse(listed))
        let host = try XCTUnwrap(store.add(result.via, port: 8443))
        let directory = RecordedDirectory(result: result)
        let model = AppModel(store: store, settings: AppSettings(defaults: defaults),
                             directory: directory, monitor: nil)
        await model.refreshDirectory()
        let snapshot = try XCTUnwrap(model.directorySnapshot)
        XCTAssertTrue(model.directoryIsCurrent)
        XCTAssertEqual(snapshot.machines.map(\.machine), ["mac-mini-old", "mac-studio", "odd"])

        store.remove(host.id)
        XCTAssertTrue(store.hosts.isEmpty)
        XCTAssertFalse(model.directoryIsCurrent)
        await model.refreshDirectory()
        XCTAssertNil(model.listing)
        XCTAssertEqual(model.directorySnapshot, snapshot)
        XCTAssertTrue(model.hasDirectoryMachines)
        XCTAssertEqual(directory.asked, [host.name])

        let relaunchedStore = HostStore(defaults: defaults, isValidName: { _ in true })
        let relaunched = AppModel(store: relaunchedStore, settings: AppSettings(defaults: defaults),
                                  directory: directory, monitor: nil)
        XCTAssertTrue(relaunchedStore.hosts.isEmpty)
        XCTAssertTrue(relaunched.hasDirectoryMachines)
        XCTAssertFalse(relaunched.directoryIsCurrent)
        XCTAssertEqual(relaunched.directorySnapshot, snapshot)
        XCTAssertTrue(relaunched.directorySnapshot?.machines[1].host(port: 8443)?.dialsDirectly == true)
    }

    @MainActor
    func testRefreshFailureKeepsTheLastListingAsHistorical() async throws {
        let defaults = try XCTUnwrap(UserDefaults(suiteName: UUID().uuidString))
        let store = HostStore(defaults: defaults, isValidName: { _ in true })
        let answer = try XCTUnwrap(DirectoryResult.parse(listed))
        let host = try XCTUnwrap(store.add(answer.via, port: 8443))
        let directory = RecordedDirectory(result: answer)
        let model = AppModel(store: store, settings: AppSettings(defaults: defaults),
                             directory: directory, monitor: nil)
        await model.refreshDirectory()
        let snapshot = try XCTUnwrap(model.directorySnapshot)

        for refusal in [DirectoryRefusal.unavailable, .denied] {
            directory.result = .refused(via: host.name, refusal)
            await model.refreshDirectory()
            XCTAssertEqual(model.listing, directory.result)
            XCTAssertEqual(model.directorySnapshot, snapshot)
            XCTAssertEqual(store.cachedDirectory, snapshot)
            XCTAssertFalse(model.directoryIsCurrent)
        }
    }

    func testAListedMachineTheUserSavedOpensAsSaved() throws {
        guard case .listed(_, let machines, _)? = DirectoryResult.parse(listed) else {
            return XCTFail("not a listing")
        }
        let saved = SavedHost(id: UUID(), name: "mac-mini-old.tail1f21e.ts.net", port: 18443,
                              nickname: "Mini", pin: "fr-pin-v1 mac-mini-old.tail1f21e.ts.net 100.70.0.1")
        let other = SavedHost(id: UUID(), name: "trj.tail1f21e.ts.net", port: 8443)
        // The serving host (saved, as every directory source is) keeps its
        // own port, pin and name resolution, not the listing's.
        let match = try XCTUnwrap(AppModel.savedMatch(for: machines[0], in: [other, saved]))
        XCTAssertEqual(match.id, saved.id)
        XCTAssertEqual(match.port, 18443)
        XCTAssertFalse(match.dialsDirectly)
        // Planted negative: an unsaved listed machine has no saved match.
        XCTAssertNil(AppModel.savedMatch(for: machines[1], in: [other, saved]))
    }

    func testHostsSavedBeforeTheDirectoryStillLoadAndDialByName() throws {
        let suite = "fr.tests.directory.compat"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defaults.removePersistentDomain(forName: suite)
        defer { defaults.removePersistentDomain(forName: suite) }
        let old = #"[{"id":"6F9619FF-8B86-D011-B42D-00C04FC964FF","name":"mac.tailtest.ts.net","port":8443,"pin":"fr-pin-v1 mac.tailtest.ts.net 100.64.0.1"}]"#
        defaults.set(Data(old.utf8), forKey: "savedHosts.v1")
        let store = HostStore(defaults: defaults, isValidName: { $0.withCString { fr_host_name_valid($0) } })
        let host = try XCTUnwrap(store.hosts.first)
        XCTAssertNil(host.direct)
        XCTAssertFalse(host.dialsDirectly, "a typed machine keeps resolving its name")
    }

    /// The real C ABI and Swift bridge: an unresolvable name ends the fetch
    /// with exactly that reason, once, and lists nothing.
    func testTheCoreReportsAFailedFetchThroughTheBridge() async {
        let host = SavedHost(id: UUID(), name: "fr-ios-directory.tail00000.ts.net", port: 18443)
        let result = await TailnetDirectory().fetch(from: host)
        guard case .failed(let via, let end, let detail) = result else {
            return XCTFail("\(result)")
        }
        XCTAssertEqual(via, host.name)
        XCTAssertEqual(Int32(bitPattern: end), FR_END_NAME_UNRESOLVED, detail)
    }

    func testTheCoreRefusesABadFetchWithoutCallingBack() {
        // A direct fetch without a pin is invalid; the callback must not run.
        let status: Int32 = "mac.tailtest.ts.net".withCString { name in
            var config = FrConfig(host: name, port: 8443, control: false, direct: true, pin: nil,
                                  picture_width: 0, picture_height: 0)
            return fr_directory_fetch(&config, nil, { _, _ in fatalError("called back") })
        }
        XCTAssertEqual(status, FR_INVALID)
    }
}

@MainActor
private final class RecordedDirectory: HostDirectory {
    var result: DirectoryResult
    private(set) var asked: [String] = []

    init(result: DirectoryResult) { self.result = result }

    func fetch(from host: SavedHost) async -> DirectoryResult {
        asked.append(host.name)
        return result
    }
}

@MainActor
private final class HeldDirectory: HostDirectory {
    private let began: XCTestExpectation
    private var pending: [CheckedContinuation<DirectoryResult, Never>] = []
    private(set) var requests = 0
    private var finished = false

    init(began: XCTestExpectation) { self.began = began }

    func fetch(from host: SavedHost) async -> DirectoryResult {
        requests += 1
        if requests == 1 { began.fulfill() }
        let result = DirectoryResult.refused(via: host.name, .disabled)
        if finished { return result }
        return await withCheckedContinuation { pending.append($0) }
    }

    func finish() {
        finished = true
        for query in pending { query.resume(returning: .refused(via: "studio.fixture.ts.net", .disabled)) }
        pending.removeAll()
    }
}
