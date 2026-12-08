import AppKit
import Darwin
import SwiftUI

private func helper(_ name: String) -> URL {
    Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers").appendingPathComponent(name)
}

// Probe IPv4 and IPv6 without enabling reuse or listening for packets. Only an
// actual address-in-use error selects another port. frd still checks the
// Tailscale interface, admission policy and bind result on the selected port.
private func portOccupied(_ port: UInt16) -> Bool {
    var hints = addrinfo()
    hints.ai_flags = AI_PASSIVE | AI_NUMERICSERV
    hints.ai_socktype = SOCK_DGRAM
    hints.ai_protocol = IPPROTO_UDP
    var addresses: UnsafeMutablePointer<addrinfo>?
    guard getaddrinfo(nil, String(port), &hints, &addresses) == 0 else { return false }
    defer { freeaddrinfo(addresses) }
    var item = addresses
    while let entry = item {
        let address = entry.pointee
        item = address.ai_next
        let fd = socket(address.ai_family, SOCK_DGRAM, IPPROTO_UDP)
        guard fd >= 0 else { continue }
        let result = Darwin.bind(fd, address.ai_addr, address.ai_addrlen)
        let occupied = result < 0 && errno == EADDRINUSE
        Darwin.close(fd)
        if occupied { return true }
    }
    return false
}

private func refusalMessage(_ code: String, port: UInt16) -> String {
    if code == "listener_failed" {
        if portOccupied(port) { return "Another service took the port. Start sharing again to use an available port." }
        return "The host could not open its listener. Check that Tailscale is connected and try again."
    }
    return "Sharing stopped ("+code+"). Check Tailscale and the Mac permissions shown above."
}

// The window owns one end of a pipe. Closing it (including on a crash) stops
// only the foreground host this companion launched. No login item is installed.
private func supervise(control: Bool, clipboard: Bool, port: UInt16) -> Int32 {
    let host = Process()
    host.executableURL = helper("frd")
    host.arguments = ["run", "--json", "--port", String(port), "--sharing", "own-user", "--approval", "none", "--directory",
                      "--encoder", "videotoolbox", "--fps", "30", "--bitrate", "8000000"]
    if !clipboard { host.arguments! += ["--no-clipboard"] }
    if control { host.arguments! += ["--input-agent", helper("fr-input-agent").path] }
    host.standardInput = FileHandle.nullDevice
    do { try host.run() } catch {
        FileHandle.standardError.write(Data("Could not launch the bundled host.\n".utf8))
        return 1
    }
    DispatchQueue.global().async {
        _ = FileHandle.standardInput.readData(ofLength: 1)
        if host.isRunning { host.terminate() }
    }
    host.waitUntilExit()
    return host.terminationStatus
}

@MainActor
private final class HostModel: ObservableObject {
    @Published var allowControl = false
    @Published var shareClipboard = false
    @Published var running = false
    @Published var stopping = false
    @Published var listeningPort: UInt16?
    @Published private var listeningAddresses: Set<String> = []
    @Published private(set) var identity: HostTailnetIdentity?
    @Published private(set) var background = BackgroundHost.unavailable
    @Published private(set) var checked = false
    @Published private(set) var checkingStart = false
    @Published private var startupProgress: HostStartupProgress?

    var endpoint: HostListeningEndpoint? {
        if running, let identity, let port = listeningPort, !stopping {
            return HostListeningEndpoint(addresses: listeningAddresses.intersection(identity.addresses), port: port)
        }
        if !running, case .listening(let endpoint) = background { return endpoint }
        return nil
    }

    @Published private var backgroundDetail = ""
    var detail: String { startupProgress?.detail ?? backgroundDetail }
    var waitingForScreenRecording: Bool { startupProgress == .awaitingScreenRecording }
    private var child: Process?
    private var lifeline: Pipe?
    private var startGeneration = UUID()

    func monitor() async {
        while !Task.isCancelled {
            let original = child
            let generation = startGeneration
            if !checkingStart {
                let snapshot = await readStatus(checkBackground: original == nil)
                if !Task.isCancelled, child === original, startGeneration == generation, !checkingStart {
                    apply(snapshot, includingBackground: original == nil)
                }
            }
            do { try await Task.sleep(for: .seconds(3)) } catch { return }
        }
    }

    func start() async {
        guard child == nil, !checkingStart else { return }
        startGeneration = UUID()
        checkingStart = true
        defer { checkingStart = false }
        startupProgress = nil
        backgroundDetail = ""
        let snapshot = await readStatus(checkBackground: true)
        apply(snapshot, includingBackground: true)
        guard identity != nil else { return }
        switch background {
        case .listening: return
        case .unavailable:
            backgroundDetail = "Couldn’t check the background host. Try again."
        case .installed:
            let started = await Task.detached { BackgroundHost.startInstalled() }.value
            backgroundDetail = started ? "Waiting for background sharing…" : "Couldn’t start the background host. Check its macOS sharing permissions."
        case .absent:
            launchCompanionHost()
        }
    }

    private func readStatus(checkBackground: Bool) async -> HostSetupStatus {
        let client = helper("fr")
        return await Task.detached(priority: .utility) {
            HostSetupStatus.read(client: client, checkBackground: checkBackground)
        }.value
    }

    private func apply(_ status: HostSetupStatus, includingBackground: Bool) {
        if identity != status.identity { identity = status.identity }
        if includingBackground && background != status.background {
            background = status.background
            if case .listening = background {
                startupProgress = nil
                backgroundDetail = ""
            }
        }
        if !checked { checked = true }
    }

    private func launchCompanionHost() {
        guard let executable = Bundle.main.executableURL else { return }
        guard let port = (UInt16(8443)...8452).first(where: { !portOccupied($0) }) else {
            startupProgress = .refused("Ports 8443 through 8452 are all in use. Close an unused host and try again.")
            return
        }
        let proc = Process(), pipe = Pipe(), output = Pipe()
        proc.executableURL = executable
        proc.arguments = [allowControl ? (shareClipboard ? "--supervise-control-clipboard" : "--supervise-control") : "--supervise-view", String(port)]
        proc.standardInput = pipe
        proc.standardOutput = output
        proc.standardError = output
        startupProgress = .preparing
        listeningAddresses.removeAll()
        do {
            try proc.run()
        } catch { startupProgress = .refused("Couldn’t start the bundled host. Reopen FrankenRemote Host and try again."); return }
        child = proc; lifeline = pipe; running = true
        // A single reader delivers complete JSON lines before reporting exit.
        // A short-lived refusal cannot race the process termination callback.
        Task.detached { [weak self] in
            do {
                for try await line in output.fileHandleForReading.bytes.lines {
                    guard let entry = try? JSONSerialization.jsonObject(with: Data(line.utf8)) as? [String: Any] else { continue }
                    let event = entry["event"] as? String
                    let address = entry["address"] as? String
                    let permission = entry["permission"] as? String
                    let refusal = entry["outcome"] as? String == "refusal" ? entry["code"] as? String : nil
                    await self?.receive(event: event, address: address, permission: permission, refusal: refusal, port: port, from: proc)
                }
            } catch { /* The exit status below also covers a closed output pipe. */ }
            proc.waitUntilExit()
            await self?.ended(proc)
        }
    }

    private func receive(event: String?, address: String?, permission: String?, refusal: String?, port: UInt16, from proc: Process) {
        guard child === proc, !stopping else { return }
        if event == "listening", let address, let socket = HostListeningEndpoint.socket(address[...]), socket.port == port {
            listeningAddresses.insert(socket.ip)
            listeningPort = port
            startupProgress = .listening
        } else if event == "awaiting_permission", permission == "screen_recording" {
            startupProgress = .awaitingScreenRecording
        } else if let refusal {
            listeningPort = nil
            startupProgress = .refused(refusalMessage(refusal, port: port))
        } else if event == "share_ended" {
            listeningPort = nil
            listeningAddresses.removeAll()
            startupProgress = startupProgress?.afterListenerClosed()
        } else if event == "obtaining_certificate" {
            listeningPort = nil
            listeningAddresses.removeAll()
            startupProgress = .obtainingCertificate
        }
    }

    private func ended(_ proc: Process) {
        guard child === proc else { return }
        startupProgress = (startupProgress ?? .preparing).afterExit(
            requested: stopping, successful: proc.terminationStatus == 0
        )
        listeningPort = nil; child = nil; lifeline = nil; running = false; stopping = false
    }

    func stop() {
        guard child != nil, !stopping else { return }
        stopping = true
        listeningPort = nil
        try? lifeline?.fileHandleForWriting.close()
    }
}

@MainActor
private final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

private struct HostWindow: View {
    @StateObject private var host = HostModel()
    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 14) {
                Image(nsImage: NSApp.applicationIconImage).resizable().frame(width: 64, height: 64)
                VStack(alignment: .leading) {
                    Text("Share this Mac").font(.title.bold())
                    Text("Use your Mac from FrankenRemote on iPhone or iPad.")
                }
            }
            Divider()
            if let identity = host.identity, let endpoint = host.endpoint,
               let link = endpoint.link(name: identity.name, includeAlternate: true),
               let shareLink = endpoint.link(name: identity.name) {
                HostSetupCodeView(link: link, shareLink: shareLink).id(link)
                if !host.running {
                    Label("Sharing in the background", systemImage: "checkmark.circle").foregroundStyle(.secondary)
                }
                DisclosureGroup("Connection details") {
                    LabeledContent("Machine name") { Text(identity.name).textSelection(.enabled) }
                    LabeledContent("Port", value: String(endpoint.port))
                    ForEach(endpoint.addresses.sorted(), id: \.self) { address in
                        LabeledContent("Tailscale address") { Text(address).textSelection(.enabled) }
                    }
                }
            } else if !host.checked || host.checkingStart {
                ProgressView("Checking this Mac…")
            } else if host.identity == nil {
                Text("Connect Tailscale on this Mac and sign in to the same account on your iPhone or iPad.")
                Button("Open Tailscale", action: openTailscale).buttonStyle(.borderedProminent)
            } else if host.running {
                Text(host.stopping ? "Stopping sharing…" : "Getting ready to share…")
            } else {
                if host.background == .absent {
                    Toggle("Allow pointer and keyboard control", isOn: $host.allowControl)
                    if host.allowControl {
                        Toggle("Share plain-text clipboard during control", isOn: $host.shareClipboard)
                        Link("Open Accessibility Settings", destination: URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")!)
                    }
                }
                Button("Start sharing") { Task { await host.start() } }.buttonStyle(.borderedProminent)
            }
            if !host.detail.isEmpty { Text(host.detail).foregroundStyle(.secondary) }
            if host.waitingForScreenRecording {
                Link("Open Screen Recording Settings", destination: URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")!)
            }
            if host.running {
                Button("Stop sharing") { host.stop() }.disabled(host.stopping)
            }
        }
        .padding(24).frame(width: 460).fixedSize(horizontal: false, vertical: true)
        .task { await host.monitor() }
    }

    private func openTailscale() {
        let app = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "io.tailscale.ipn.macsys")
            ?? NSWorkspace.shared.urlForApplication(withBundleIdentifier: "io.tailscale.ipn.macos")
        if let app { NSWorkspace.shared.open(app) }
        else if let download = URL(string: "https://tailscale.com/download/mac") { NSWorkspace.shared.open(download) }
    }
}

@main
private struct FrankenRemoteHostApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    init() {
        let arguments = Array(CommandLine.arguments.dropFirst())
        guard let mode = arguments.first, mode.hasPrefix("--supervise-") else { return }
        guard arguments.count == 2, let port = UInt16(arguments[1]), (8443...8452).contains(port) else { exit(2) }
        switch mode {
        case "--supervise-control-clipboard": exit(supervise(control: true, clipboard: true, port: port))
        case "--supervise-control": exit(supervise(control: true, clipboard: false, port: port))
        case "--supervise-view": exit(supervise(control: false, clipboard: false, port: port))
        default: exit(2)
        }
    }
    var body: some Scene {
        Window("FrankenRemote Host", id: "host") { HostWindow() }.windowResizability(.contentSize)
    }
}
