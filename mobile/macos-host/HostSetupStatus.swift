import Darwin
import Foundation

enum HostStartupProgress: Equatable {
    case preparing, obtainingCertificate, awaitingScreenRecording, waitingForListener, listening
    case refused(String)
    case stopped, failed

    var detail: String {
        switch self {
        case .preparing, .listening: return ""
        case .obtainingCertificate: return "Getting this Mac’s Tailscale certificate…"
        case .awaitingScreenRecording: return "Allow Screen Recording to start sharing this Mac."
        case .waitingForListener: return "Waiting for the host listener…"
        case .refused(let message): return message
        case .stopped: return "Sharing stopped."
        case .failed: return "The host stopped. Check Tailscale and the Mac permissions shown above, then try again."
        }
    }

    func afterListenerClosed() -> Self {
        if case .refused = self { return self }
        return .waitingForListener
    }

    func afterExit(requested: Bool, successful: Bool) -> Self {
        if requested || successful { return .stopped }
        switch self {
        case .awaitingScreenRecording, .refused: return self
        default: return .failed
        }
    }
}

struct HostListeningEndpoint: Equatable {
    let port: UInt16
    let addresses: Set<String>

    init?(addresses: Set<String>, port: UInt16) {
        guard port != 0, !addresses.isEmpty else { return nil }
        self.port = port
        self.addresses = addresses
    }

    func link(name: String, includeAlternate: Bool = false) -> URL? {
        let ordered = addresses.sorted()
        let ipv6 = ordered.first { $0.contains(":") }
        let ipv4 = ordered.first { !$0.contains(":") }
        guard let primary = ipv6 ?? ipv4 else { return nil }
        let alternate = includeAlternate && ipv6 != nil ? ipv4 : nil
        return URL(string: "fr://\(name):\(port)?via=\(primary)" + (alternate.map { "&alternate=\($0)" } ?? ""))
    }

    static func socket(_ text: Substring) -> (ip: String, port: UInt16)? {
        guard let colon = text.lastIndex(of: ":"), let port = UInt16(text[text.index(after: colon)...]),
              port != 0 else { return nil }
        let host = text[..<colon]
        let address = host.hasPrefix("[") && host.hasSuffix("]") ? host.dropFirst().dropLast() : host
        guard let ip = MachineRoute.address(String(address)) else { return nil }
        return (ip, port)
    }
}

struct HostTailnetIdentity: Equatable {
    let name: String
    let addresses: Set<String>

    init?(status: Data) {
        guard let root = try? JSONSerialization.jsonObject(with: status) as? [String: Any],
              root["outcome"] as? String == "success",
              let data = root["data"] as? [String: Any], data["tailnet_connected"] as? Bool == true,
              let raw = data["local_node_name"] as? String else { return nil }
        let name = raw.hasSuffix(".") ? String(raw.dropLast()).lowercased() : raw.lowercased()
        let labels = name.split(separator: ".", omittingEmptySubsequences: false)
        guard labels.count == 4, labels[2] == "ts", labels[3] == "net",
              labels.prefix(2).allSatisfy({ label in
                  (1...63).contains(label.utf8.count) && !label.hasPrefix("-") && !label.hasSuffix("-")
                      && label.utf8.allSatisfy { $0 == 45 || (48...57).contains($0) || (97...122).contains($0) }
              }) else { return nil }
        let registered = data["local_ips"] as? [String] ?? [data["local_ip"] as? String ?? ""]
        let addresses = Set(registered.compactMap(MachineRoute.address))
        guard !addresses.isEmpty else { return nil }
        self.name = name
        self.addresses = addresses
    }
}

/// Read-only identification of our per-user LaunchAgent. A matching process
/// must own a UDP socket on an address from the installed Tailscale LocalAPI.
enum BackgroundHost: Equatable {
    case absent
    case installed
    case listening(HostListeningEndpoint)
    case unavailable

    private static let label = "com.frankenremote.frd"

    static func read(identity: HostTailnetIdentity?) -> Self {
        guard let first = HostSetupStatus.run("/bin/launchctl", ["list", label]) else { return .unavailable }
        if first.status == 113 { return .absent }
        guard first.status == 0, let job = Job(first.output) else { return .unavailable }
        guard let identity, let pid = job.pid,
              // Socket fields come from the kernel and do not need blocking filesystem lookups.
              let sockets = HostSetupStatus.run("/usr/sbin/lsof", ["-b", "-w", "-a", "-p", String(pid), "-iUDP", "-nP", "-Fpcfn"]),
              sockets.status == 0,
              let endpoint = endpoint(sockets.output, pid: pid, addresses: identity.addresses),
              let second = HostSetupStatus.run("/bin/launchctl", ["list", label]), second.status == 0,
              Job(second.output) == job else { return .installed }
        return .listening(endpoint)
    }

    /// `launchctl list <label>` emits a textual property list with one
    /// top-level field per line. Only the label, program and process ID matter.
    struct Job: Equatable {
        let program: String
        let pid: Int32?

        init?(_ data: Data) {
            var fields: [String: String] = [:]
            for line in String(decoding: data, as: UTF8.self).split(separator: "\n") {
                let parts = line.split(separator: "=", maxSplits: 1)
                guard parts.count == 2 else { continue }
                let key = parts[0].trimmingCharacters(in: .whitespaces)
                let value = parts[1].trimmingCharacters(in: .whitespaces)
                guard ["\"Label\"", "\"Program\"", "\"PID\""].contains(key), value.hasSuffix(";") else { continue }
                guard fields.updateValue(String(value.dropLast()), forKey: key) == nil else { return nil }
            }
            guard fields["\"Label\""] == "\"\(BackgroundHost.label)\"", let raw = fields["\"Program\""],
                  raw.hasPrefix("\"/"), raw.hasSuffix("/frd\"") else { return nil }
            program = String(raw.dropFirst().dropLast())
            if let rawPID = fields["\"PID\""] {
                guard let pid = Int32(rawPID), pid > 0 else { return nil }
                self.pid = pid
            } else { pid = nil }
        }
    }

    /// lsof field output: only the selected frd process and its exact local
    /// Tailscale endpoints count. An ambiguous service port is refused.
    static func endpoint(_ data: Data, pid: Int32, addresses: Set<String>) -> HostListeningEndpoint? {
        let fields = String(decoding: data, as: UTF8.self).split(separator: "\n")
        guard fields.filter({ $0.hasPrefix("p") }) == ["p\(pid)"],
              fields.filter({ $0.hasPrefix("c") }) == ["cfrd"] else { return nil }
        let listeners = fields.compactMap { field in
            field.hasPrefix("n") ? HostListeningEndpoint.socket(field.dropFirst()) : nil
        }.filter { addresses.contains($0.ip) }
        guard let port = listeners.first?.port, listeners.allSatisfy({ $0.port == port }) else { return nil }
        return HostListeningEndpoint(addresses: Set(listeners.map(\.ip)), port: port)
    }

    static func startInstalled() -> Bool {
        HostSetupStatus.run("/bin/launchctl", ["kickstart", "gui/\(getuid())/\(label)"])?.status == 0
    }
}

struct HostSetupStatus {
    let identity: HostTailnetIdentity?
    let background: BackgroundHost

    static func read(client: URL, checkBackground: Bool) -> Self {
        let identity = run(client.path, ["status", "--json"]).flatMap { result in
            result.status == 0 ? HostTailnetIdentity(status: result.output) : nil
        }
        return Self(identity: identity, background: checkBackground ? BackgroundHost.read(identity: identity) : .absent)
    }

    fileprivate static func run(_ executable: String, _ arguments: [String]) -> (status: Int32, output: Data)? {
        let proc = Process()
        let output = Pipe()
        proc.executableURL = URL(fileURLWithPath: executable)
        proc.arguments = arguments
        proc.standardInput = FileHandle.nullDevice
        proc.standardOutput = output
        proc.standardError = FileHandle.nullDevice
        do { try proc.run() } catch { return nil }

        let timeout = DispatchWorkItem { if proc.isRunning { proc.terminate() } }
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + .seconds(3), execute: timeout)
        let reader = output.fileHandleForReading
        defer {
            timeout.cancel()
            if proc.isRunning { proc.terminate() }
            try? reader.close()
        }
        var bytes = Data()
        let limit = 64 * 1024
        do {
            while let chunk = try reader.read(upToCount: 4096), !chunk.isEmpty {
                guard bytes.count + chunk.count <= limit else { return nil }
                bytes.append(chunk)
            }
        } catch { return nil }
        proc.waitUntilExit()
        guard proc.terminationReason == .exit else { return nil }
        return (proc.terminationStatus, bytes)
    }
}
