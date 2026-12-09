import Foundation

/// A machine the user added by its MagicDNS name.
struct SavedHost: Codable, Identifiable, Equatable, Hashable {
    var id: UUID
    /// `<machine>.<tailnet>.ts.net`, lowercase.
    var name: String
    var port: UInt16
    /// Optional label shown instead of the machine name.
    var nickname: String?
    /// The addresses this name resolved to when first trusted
    /// (`fr-pin-v1 ...`); a later resolution elsewhere is refused.
    var pin: String?
    var lastConnected: Date?
    /// Dial the pin's addresses instead of resolving the name: a machine a
    /// host's tailnet directory listed (absent in hosts saved before the
    /// directory existed).
    var direct: Bool?

    /// User-reviewed route from a setup code, machine link or manual entry.
    var linkAddress: String?

    var connectionPin: String? {
        if let address = usableLinkAddress { return "fr-pin-v1 \(name) \(address)" }
        return pin
    }

    /// Forward only the route originally supplied for this host.
    var shareURL: URL? {
        guard port != 0 else { return nil }
        return URL(string: "fr://\(name):\(port)" + (usableLinkAddress.map { "?via="+$0 } ?? ""))
    }

    private var usableLinkAddress: String? {
        guard let address = linkAddress.flatMap(MachineRoute.address), permitsRoute(address) else { return nil }
        return address
    }

    /// Match an existing address in this family. A different family can be
    /// tried against the same TLS name and kept only after an authenticated dial.
    func permitsRoute(_ address: String) -> Bool {
        guard MachineRoute.address(address) == address else { return false }
        guard let pin else { return true }
        guard let saved = HostStore.pinAddresses(pin, name: name) else { return false }
        if saved.contains(address) { return true }
        return saved.count < 4 && saved.allSatisfy {
            MachineRoute.address($0) == $0 && $0.contains(":") != address.contains(":")
        }
    }

    var dialsDirectly: Bool { (direct == true && pin != nil) || usableLinkAddress != nil }

    /// The machine label of the name (`mac-studio` in
    /// `mac-studio.tail1234.ts.net`).
    var machine: String { String(name.split(separator: ".").first ?? Substring(name)) }
    var title: String { nickname?.isEmpty == false ? nickname! : machine }
    /// The tailnet part, for the subtitle.
    var tailnet: String {
        let labels = name.split(separator: ".")
        return labels.count == 4 ? String(labels[1]) : ""
    }
}

/// The reviewed destination in a link. Parsing never saves or connects.
struct MachineLink: Equatable {
    let name: String
    let port: UInt16
    let address: String?
    let alternateAddress: String?

    var routes: [String] { [address, alternateAddress].compactMap { $0 } }

    init?(_ url: URL) {
        self.init(text: url.absoluteString)
    }

    init?(text raw: String) {
        guard raw.utf8.count <= MachineRoute.maximumLinkBytes,
              raw.hasPrefix("fr://") || raw.hasPrefix("frs://"),
              !raw.utf8.contains(0) else { return nil }
        let parts = raw.components(separatedBy: "?")
        guard parts.count <= 2 else { return nil }
        if parts.count == 2 {
            let query = parts[1].split(separator: "&", omittingEmptySubsequences: false)
            guard (1...2).contains(query.count), query[0].hasPrefix("via="),
                  let route = MachineRoute.address(String(query[0].dropFirst(4))) else { return nil }
            address = route
            if query.count == 2 {
                guard query[1].hasPrefix("alternate="),
                      let alternate = MachineRoute.address(String(query[1].dropFirst(10))),
                      route.contains(":") != alternate.contains(":") else { return nil }
                alternateAddress = alternate
            } else { alternateAddress = nil }
        } else {
            address = nil
            alternateAddress = nil
        }
        var buffer = [CChar](repeating: 0, count: 254)
        var servicePort: UInt16 = 0
        let valid = buffer.withUnsafeMutableBufferPointer { output in
            parts[0].withCString { fr_host_link_parse($0, output.baseAddress, output.count, &servicePort) }
        }
        guard valid else { return nil }
        name = buffer.withUnsafeBufferPointer { String(cString: $0.baseAddress!) }
        port = servicePort
    }
}

/// The picker consumes one exact review before starting a fresh view. An old
/// button cannot accept a new paste, URL or scan that replaced its review.
struct MachineLinkReview {
    struct Item: Identifiable {
        let id = UUID()
        let link: MachineLink
        let scanned: Bool
    }

    private(set) var current: Item?

    mutating func show(_ link: MachineLink?, scanned: Bool = false) {
        current = link.map { Item(link: $0, scanned: scanned) }
    }

    @discardableResult
    mutating func take(_ id: UUID) -> Item? {
        guard let item = current, item.id == id else { return nil }
        current = nil
        return item
    }
}

/// A connection can use a freshly advertised endpoint before that endpoint
/// becomes the saved machine. Keep the original row for the eventual write.
struct MachineSetup: Equatable {
    let host: SavedHost
    let original: SavedHost?
    let alternateAddress: String?

    var alternateRoutePin: String? {
        guard let address = host.linkAddress, let alternateAddress else { return nil }
        // Wire pins order IPv4 before IPv6.
        let ipv4 = address.contains(":") ? alternateAddress : address
        let ipv6 = address.contains(":") ? address : alternateAddress
        return "fr-pin-v1 \(host.name) \(ipv4) \(ipv6)"
    }

    func verifiedHost(addresses: Set<String>) -> SavedHost? {
        guard let address = host.linkAddress else { return host }
        guard addresses.count == 1, let reached = addresses.first,
              reached == address || reached == alternateAddress else { return nil }
        var verified = host
        verified.linkAddress = reached
        return verified
    }
}

/// An explicit port in the link or pasted hostname takes precedence over the form default.
struct MachineAddressInput {
    let name: String
    let port: UInt16?
    /// Pasted routes belong to the reviewed setup handshake, including any
    /// second family. Manual entries and name/port bookmarks use ordinary Save.
    let routedLink: MachineLink?
    let portFromLink: Bool
    let portFromName: Bool
    let linkAddress: String?
    let addressFromLink: Bool
    let invalidAddress: Bool

    init(_ text: String, portField: String, addressField: String = "") {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let link = MachineLink(text: trimmed)
        routedLink = link?.address == nil ? nil : link
        name = link?.name ?? HostStore.normalize(trimmed)
        portFromLink = link != nil
        var authority = trimmed.lowercased()[...]
        if authority.hasPrefix("https://") { authority = authority.dropFirst(8) }
        else if authority.hasPrefix("http://") { authority = authority.dropFirst(7) }
        authority = authority.prefix { $0 != "/" && $0 != "?" && $0 != "#" }
        let embeddedPort = authority.firstIndex(of: ":").map { String(authority.suffix(from: authority.index(after: $0))) }
        portFromName = link == nil && embeddedPort != nil
        port = link?.port ?? UInt16(embeddedPort ?? portField).flatMap { $0 == 0 ? nil : $0 }

        let typedAddress = addressField.trimmingCharacters(in: .whitespacesAndNewlines)
        addressFromLink = link?.address != nil
        linkAddress = link?.address ?? MachineRoute.address(typedAddress)
        invalidAddress = !typedAddress.isEmpty && linkAddress == nil
    }
}

/// Why a name was not accepted.
enum HostNameProblem: Equatable {
    case empty
    case notTailnetName
    case duplicate
}

/// Saved hosts, persisted as JSON in user defaults. Holds no secrets: names,
/// ports and the address pin are what the user typed or what Tailscale's DNS
/// answered.
final class HostStore: ObservableObject {
    @Published private(set) var hosts: [SavedHost] = []
    private let defaults: UserDefaults
    private let key: String
    private var directoryKey: String { key + ".directory.v1" }
    /// The name check (the Rust core's in the app; injectable for tests).
    private let isValidName: (String) -> Bool

    init(defaults: UserDefaults = .standard, key: String = "savedHosts.v1",
         isValidName: @escaping (String) -> Bool) {
        self.defaults = defaults
        self.key = key
        self.isValidName = isValidName
        if let data = defaults.data(forKey: key),
           let decoded = try? JSONDecoder().decode([SavedHost].self, from: data) {
            hosts = decoded.filter { isValidName($0.name) }
        }
    }

    /// Normalize what the user typed: trim, lowercase, drop a trailing dot
    /// and any scheme or port they pasted along with it.
    static func normalize(_ typed: String) -> String {
        var text = typed.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        for scheme in ["https://", "http://"] where text.hasPrefix(scheme) {
            text.removeFirst(scheme.count)
        }
        if let slash = text.firstIndex(of: "/") { text = String(text[..<slash]) }
        if let colon = text.firstIndex(of: ":") { text = String(text[..<colon]) }
        if text.hasSuffix(".") { text.removeLast() }
        return text
    }

    func problem(with typed: String, excluding id: UUID? = nil) -> HostNameProblem? {
        let name = Self.normalize(typed)
        if name.isEmpty { return .empty }
        if !isValidName(name) { return .notTailnetName }
        if hosts.contains(where: { $0.name == name && $0.id != id }) { return .duplicate }
        return nil
    }

    @discardableResult
    func add(_ typed: String, port: UInt16, nickname: String? = nil, linkAddress: String? = nil) -> SavedHost? {
        guard problem(with: typed) == nil, port != 0 else { return nil }
        let route = linkAddress.flatMap(MachineRoute.address)
        guard linkAddress == nil || route != nil else { return nil }
        let host = SavedHost(id: UUID(), name: Self.normalize(typed), port: port,
                             nickname: nickname?.isEmpty == true ? nil : nickname, linkAddress: route)
        hosts.append(host)
        save()
        return host
    }

    func savedHost(for link: MachineLink) -> SavedHost? {
        hosts.first { $0.name.caseInsensitiveCompare(link.name) == .orderedSame }
    }

    func prepareSetup(_ link: MachineLink, refreshRoute: Bool = false) -> MachineSetup? {
        let original = savedHost(for: link)
        var offered = original ?? SavedHost(id: UUID(), name: link.name, port: link.port)
        let permitted = link.routes.filter { offered.permitsRoute($0) }
        if link.address != nil {
            guard let address = permitted.first else { return nil }
            offered.linkAddress = address
        } else if refreshRoute {
            // The Mac emitted its current listener, so an old direct route
            // cannot override this code's choice to use the name.
            offered.linkAddress = nil
            offered.direct = nil
        }
        offered.port = link.port
        return MachineSetup(host: offered, original: original, alternateAddress: permitted.dropFirst().first)
    }

    /// Publish a setup only after the original connection verifies the selected
    /// endpoint. Edits or removal during a dial take precedence over the result.
    @discardableResult
    func finishSetup(_ setup: MachineSetup, verifiedPin: String) -> Bool {
        let offered = setup.host
        guard let observed = Self.pinAddresses(verifiedPin, name: offered.name),
              var saved = setup.verifiedHost(addresses: observed) else { return false }
        let index = hosts.firstIndex { $0.name == offered.name }
        if let original = setup.original {
            guard let index else { return false }
            let current = hosts[index]
            guard current.id == original.id, current.port == original.port, current.pin == original.pin,
                  current.linkAddress == original.linkAddress, current.direct == original.direct else { return false }
            saved.nickname = current.nickname
        } else if index != nil {
            return false
        }
        saved = Self.recordingPin(verifiedPin, addresses: observed, for: saved)
        if let index { hosts[index] = saved }
        else { hosts.append(saved) }
        save()
        return true
    }

    func update(_ host: SavedHost, reviewedRoute: Bool = false) {
        guard let index = hosts.firstIndex(where: { $0.id == host.id }),
              isValidName(host.name), host.port != 0 else { return }
        var updated = host
        // A changed name is a different machine: its old pin does not apply.
        if hosts[index].name != host.name {
            updated.pin = nil
            updated.direct = nil
            if !reviewedRoute { updated.linkAddress = nil }
        }
        if let address = updated.linkAddress, !updated.permitsRoute(address) { return }
        hosts[index] = updated
        save()
    }

    func remove(_ id: UUID) {
        hosts.removeAll { $0.id == id }
        save()
    }

    var cachedDirectory: DirectorySnapshot? {
        guard let data = defaults.data(forKey: directoryKey) else { return nil }
        return try? JSONDecoder().decode(DirectorySnapshot.self, from: data)
    }

    func rememberDirectory(_ snapshot: DirectorySnapshot) {
        guard let data = try? JSONEncoder().encode(snapshot) else { return }
        defaults.set(data, forKey: directoryKey)
    }

    /// Record the pin a session observed. Only a pin for this host's own
    /// name is stored: when none is stored yet, or when it keeps every saved
    /// address and adds a family the saved pin never held (the core admits a
    /// new family and pins it; frd refuses a pinned family that changed).
    /// Replacing an address is the user's explicit `forgetPin`.
    func recordPin(_ pin: String, for id: UUID) {
        guard let index = hosts.firstIndex(where: { $0.id == id }) else { return }
        guard let observed = Self.pinAddresses(pin, name: hosts[index].name) else { return }
        hosts[index] = Self.recordingPin(pin, addresses: observed, for: hosts[index])
        save()
    }

    private static func recordingPin(_ pin: String, addresses observed: Set<String>, for host: SavedHost) -> SavedHost {
        var updated = host
        if let saved = host.pin, let kept = pinAddresses(saved, name: host.name) {
            if kept.isSubset(of: observed) {
                updated.pin = pin
            } else if let route = host.linkAddress, observed == [route],
                      !kept.contains(route), host.permitsRoute(route) {
                // A direct dial reports only the exact address it reached.
                // Rust's canonical pin orders IPv4 before IPv6.
                if route.contains(":") {
                    updated.pin = saved + " " + route
                } else {
                    let prefix = "fr-pin-v1 \(host.name) "
                    updated.pin = prefix + route + " " + saved.dropFirst(prefix.count)
                }
            }
        } else if host.pin == nil {
            updated.pin = pin
        }
        updated.lastConnected = Date()
        return updated
    }

    /// The address fields of `fr-pin-v1 <name> <addresses>` for exactly
    /// `name`, else nil.
    static func pinAddresses(_ pin: String, name: String) -> Set<String>? {
        let fields = pin.split(separator: " ")
        guard fields.count >= 3, fields[0] == "fr-pin-v1", fields[1] == name else { return nil }
        return Set(fields.dropFirst(2).map(String.init))
    }

    func markConnected(_ id: UUID) {
        guard let index = hosts.firstIndex(where: { $0.id == id }) else { return }
        hosts[index].lastConnected = Date()
        save()
    }

    func forgetPin(_ id: UUID) {
        guard let index = hosts.firstIndex(where: { $0.id == id }) else { return }
        hosts[index].pin = nil
        hosts[index].direct = nil
        hosts[index].linkAddress = nil
        save()
    }

    func host(_ id: UUID) -> SavedHost? { hosts.first { $0.id == id } }

    private func save() {
        if let data = try? JSONEncoder().encode(hosts) {
            defaults.set(data, forKey: key)
        }
    }
}

/// A source of machines beyond the ones the user typed.
///
/// Tailscale's iOS app gives other apps no way to list the tailnet's
/// machines (no LocalAPI, no shared container). A FrankenRemote host can:
/// `frd run --directory` answers an admitted viewer with the host itself and
/// that viewer's own untagged machines, read from the host's Tailscale
/// (PROTOCOL_DIRECTORY.md). The app asks a machine the user already saved,
/// and never shows a made-up list.
protocol HostDirectory {
    func fetch(from host: SavedHost) async -> DirectoryResult
}

/// One machine a host listed.
struct DirectoryMachine: Identifiable, Equatable, Hashable, Codable {
    var id: String { nodeID }
    /// `<machine>.<tailnet>.ts.net`.
    var name: String
    /// Tailscale's stable node ID.
    var nodeID: String
    /// Tailscale's OS label (`macOS`, `linux`, `windows`, `iOS`...); may be empty.
    var os: String
    var online: Bool
    /// The host that answered.
    var serving: Bool
    var ipv4: String?
    var ipv6: String?
    /// `fr-pin-v1 <name> <listed addresses>`; nil when the app cannot dial it
    /// by name.
    var pin: String?

    enum CodingKeys: String, CodingKey {
        case name, nodeID = "node_id", os, online, serving, ipv4, ipv6, pin
    }

    /// The machine label of the name.
    var machine: String { String(name.split(separator: ".").first ?? Substring(name)) }

    /// A host to open a session to: the listed addresses, dialed directly,
    /// with TLS still checked for exactly this name. Nil without a pin. A
    /// machine the user already saved opens as saved instead
    /// (`AppModel.connect(_:control:)` for a directory machine).
    func host(port: UInt16) -> SavedHost? {
        guard let pin, port != 0 else { return nil }
        return SavedHost(id: UUID(), name: name, port: port, nickname: nil, pin: pin,
                         lastConnected: nil, direct: true)
    }
}

/// The last complete directory received from an authenticated host.
/// It can be shown after the source is removed or a new fetch fails.
struct DirectorySnapshot: Codable, Equatable {
    let via: String
    let machines: [DirectoryMachine]
    let truncated: Bool
    let receivedAt: Date
}

/// Why a host did not list its machines.
enum DirectoryRefusal: Equatable {
    /// The host does not serve a directory (`frd run --directory` is off).
    case disabled
    /// The host could not read its Tailscale status just now.
    case unavailable
    /// The host's FrankenRemote predates the directory.
    case unsupported
    /// The host's policy did not admit this device.
    case denied
    case other(String)

    init(reason: String) {
        switch reason {
        case "directory_disabled": self = .disabled
        case "directory_unavailable": self = .unavailable
        case "required_capability", "unsupported_version", "unsupported_profile": self = .unsupported
        case "permission_denied", "tailnet_membership_unverifiable": self = .denied
        default: self = .other(reason)
        }
    }

    func message(via host: String) -> String {
        switch self {
        case .disabled:
            return "\(host) doesn't list machines. Start FrankenRemote there with --directory to see your other machines here."
        case .unavailable:
            return "\(host) couldn't read its Tailscale status just now. Pull to refresh."
        case .unsupported:
            return "\(host) runs a FrankenRemote that can't list machines yet. Update it to see your other machines here."
        case .denied:
            return "\(host) didn't admit this device, so it listed nothing."
        case .other:
            return "\(host) refused to list machines."
        }
    }
}

/// One directory fetch's outcome, decoded from the Rust core's JSON
/// (`fr_directory_fetch`). Nothing is filled in that the host did not send.
enum DirectoryResult: Equatable {
    case listed(via: String, machines: [DirectoryMachine], truncated: Bool)
    case refused(via: String, DirectoryRefusal)
    /// `FR_END_*` and the typed failure's name.
    case failed(via: String, end: UInt32, detail: String)

    var via: String {
        switch self {
        case .listed(let via, _, _), .refused(let via, _), .failed(let via, _, _): return via
        }
    }

    private struct Document: Decodable {
        var status: String
        var via: String
        var truncated: Bool?
        var machines: [DirectoryMachine]?
        var reason: String?
        var end: UInt32?
        var detail: String?
    }

    /// Nil for anything but a complete, known document.
    static func parse(_ json: String) -> DirectoryResult? {
        guard let data = json.data(using: .utf8),
              let doc = try? JSONDecoder().decode(Document.self, from: data) else { return nil }
        switch doc.status {
        case "ok":
            guard let machines = doc.machines, let truncated = doc.truncated else { return nil }
            return .listed(via: doc.via, machines: machines, truncated: truncated)
        case "refused":
            guard let reason = doc.reason else { return nil }
            return .refused(via: doc.via, DirectoryRefusal(reason: reason))
        case "failed":
            guard let end = doc.end else { return nil }
            return .failed(via: doc.via, end: end, detail: doc.detail ?? "")
        default:
            return nil
        }
    }
}
