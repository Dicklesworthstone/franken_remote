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
        if portOccupied(port) { return "Another service took port "+String(port)+". Choose Start host to try the next available port." }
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
    @Published private(set) var listeningAddresses: Set<String> = []

    var machineLink: URL? {
        guard let port = listeningPort, !machineName.isEmpty, !listeningAddresses.isEmpty else { return nil }
        let route = listeningAddresses.count == 1 ? listeningAddresses.first : nil
        return URL(string: "fr://"+machineName+":"+String(port)+(route.map { "?via="+$0 } ?? ""))
    }
    @Published var detail = ""
    @Published var machineName = ""
    private var child: Process?
    private var lifeline: Pipe?

    func refreshName(for original: Process? = nil) async {
        let result = await Task.detached { () -> String in
            let proc = Process(), output = Pipe()
            proc.executableURL = helper("fr")
            proc.arguments = ["status", "--json"]
            proc.standardOutput = output
            proc.standardError = FileHandle.nullDevice
            do { try proc.run() } catch { return "" }
            let bytes = output.fileHandleForReading.readDataToEndOfFile()
            proc.waitUntilExit()
            guard proc.terminationStatus == 0,
                  let json = try? JSONSerialization.jsonObject(with: bytes) as? [String: Any],
                  let data = json["data"] as? [String: Any], data["tailnet_connected"] as? Bool == true,
                  let raw = data["local_node_name"] as? String else { return "" }
            let name = raw.trimmingCharacters(in: CharacterSet(charactersIn: ".")).lowercased()
            guard name.hasSuffix(".ts.net"), name.utf8.count <= 253,
                  name.range(of: #"^[a-z0-9-]+(\.[a-z0-9-]+)*\.ts\.net$"#, options: .regularExpression) != nil else { return "" }
            return name
        }.value
        if let original, child !== original || stopping { return }
        machineName = result
    }

    func start() {
        guard child == nil, let executable = Bundle.main.executableURL else { return }
        guard let port = (UInt16(8443)...8452).first(where: { !portOccupied($0) }) else {
            detail = "Ports 8443 through 8452 are all in use. Close an unused host and try again."
            return
        }
        let proc = Process(), pipe = Pipe(), output = Pipe()
        proc.executableURL = executable
        proc.arguments = [allowControl ? (shareClipboard ? "--supervise-control-clipboard" : "--supervise-control") : "--supervise-view", String(port)]
        proc.standardInput = pipe
        proc.standardOutput = output
        proc.standardError = output
        detail = ""
        listeningAddresses.removeAll()
        do {
            try proc.run()
        } catch { detail = error.localizedDescription; return }
        child = proc; lifeline = pipe; running = true
        // A single reader delivers complete JSON lines before reporting exit.
        // A short-lived refusal cannot race the process termination callback.
        Task.detached { [weak self] in
            do {
                for try await line in output.fileHandleForReading.bytes.lines {
                    guard let entry = try? JSONSerialization.jsonObject(with: Data(line.utf8)) as? [String: Any] else { continue }
                    let event = entry["event"] as? String
                    let address = entry["address"] as? String
                    let refusal = entry["outcome"] as? String == "refusal" ? entry["code"] as? String : nil
                    await self?.receive(event: event, address: address, refusal: refusal, port: port, from: proc)
                }
            } catch { /* The exit status below also covers a closed output pipe. */ }
            proc.waitUntilExit()
            await self?.ended(proc)
        }
    }

    private func receive(event: String?, address: String?, refusal: String?, port: UInt16, from proc: Process) {
        guard child === proc, !stopping else { return }
        if event == "listening", let address, address.hasSuffix(":"+String(port)) {
            let ip = String(address.dropLast(String(port).count + 1)).trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
            guard let route = MachineRoute.address(ip) else { return }
            if listeningPort == nil, machineName.isEmpty {
                Task { await refreshName(for: proc) }
            }
            listeningAddresses.insert(route)
            listeningPort = port
            detail = port == 8443 ? "" : "Port 8443 was in use. Send the link below to connect on port "+String(port)+"."
        } else if let refusal {
            listeningPort = nil
            detail = refusalMessage(refusal, port: port)
        } else if event == "share_ended" {
            listeningPort = nil
            listeningAddresses.removeAll()
            detail = "Waiting for the host listener…"
        } else if event == "obtaining_certificate" {
            listeningPort = nil
            listeningAddresses.removeAll()
            detail = "Getting this Mac’s Tailscale certificate…"
        }
    }

    private func ended(_ proc: Process) {
        guard child === proc else { return }
        if stopping || proc.terminationStatus == 0 { detail = "Sharing stopped." }
        else if detail.isEmpty || listeningPort != nil || detail.hasPrefix("Getting this Mac") {
            detail = "The host stopped. Check Tailscale and the Mac permissions shown above, then try again."
        }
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
    @State private var showSetupCode = false
    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 14) {
                Image(nsImage: NSApp.applicationIconImage).resizable().frame(width: 64, height: 64)
                VStack(alignment: .leading) {
                    Text("Share this Mac").font(.title.bold())
                    Text("Connect from FrankenRemote on iPhone or iPad.")
                }
            }
            Divider()
            Text("Connect both devices to the same Tailscale account. Closing this app ends its host session.")
            HStack {
                Link("Get Tailscale", destination: URL(string: "https://tailscale.com/download/mac")!)
                Spacer()
                Button("Refresh machine name") { Task { await host.refreshName() } }
            }
            if !host.machineName.isEmpty {
                LabeledContent("Machine name") { Text(host.machineName).textSelection(.enabled) }
            } else {
                Text("In the iOS app, add the full .ts.net name shown in Tailscale for this Mac.").foregroundStyle(.secondary)
            }
            Divider()
            Toggle("Allow pointer and keyboard control", isOn: $host.allowControl).disabled(host.running)
            if host.allowControl {
                Toggle("Share plain-text clipboard during control", isOn: $host.shareClipboard).disabled(host.running)
            }
            Text("Allow Screen Recording on the Mac. To control it, also allow Accessibility.").font(.callout)
            HStack {
                Link("Screen Recording", destination: URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")!)
                Link("Accessibility", destination: URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")!)
            }
            HStack {
                Button(host.running ? "Stop host" : "Start host") { if host.running { host.stop() } else { host.start() } }
                    .buttonStyle(.borderedProminent).disabled(host.stopping)
                Text(host.stopping ? "Stopping…" : host.listeningPort.map { "Listening on port "+String($0) } ?? (host.running ? "Starting host…" : "This host is off"))
            }
            if !host.detail.isEmpty { Text(host.detail).font(.caption).textSelection(.enabled).lineLimit(4) }
            if let url = host.machineLink {
                ForEach(host.listeningAddresses.sorted(), id: \.self) { address in
                    LabeledContent("Tailscale address") { Text(address).textSelection(.enabled) }
                }
                HStack {
                    Button { showSetupCode = true } label: { Label("Show setup code", systemImage: "qrcode") }
                        .buttonStyle(.borderedProminent)
                    ShareLink(item: url) { Label("Send machine link", systemImage: "square.and.arrow.up") }
                }
            }
        }
        .padding(24).frame(width: 490).fixedSize(horizontal: false, vertical: true)
        .task { await host.refreshName() }
        .sheet(isPresented: $showSetupCode) {
            if let link = host.machineLink { HostSetupCodeView(link: link) }
        }
        .onChange(of: host.machineLink) { _, _ in showSetupCode = false }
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
