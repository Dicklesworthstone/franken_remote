import AppKit
import SwiftUI

private func helper(_ name: String) -> URL {
    Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers").appendingPathComponent(name)
}

// The window owns one end of a pipe. Closing it (including on a crash) stops
// only the foreground host this companion launched. No login item is installed.
private func supervise(control: Bool, clipboard: Bool) -> Int32 {
    let host = Process()
    host.executableURL = helper("frd")
    host.arguments = ["run", "--sharing", "own-user", "--approval", "none", "--directory",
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
    @Published var detail = ""
    @Published var machineName = ""
    private var child: Process?
    private var lifeline: Pipe?

    func refreshName() async {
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
        machineName = result
    }

    func start() {
        guard child == nil, let executable = Bundle.main.executableURL else { return }
        let proc = Process(), pipe = Pipe(), output = Pipe()
        proc.executableURL = executable
        proc.arguments = [allowControl ? (shareClipboard ? "--supervise-control-clipboard" : "--supervise-control") : "--supervise-view"]
        proc.standardInput = pipe
        proc.standardOutput = output
        proc.standardError = output
        output.fileHandleForReading.readabilityHandler = { [weak self] reader in
            let bytes = reader.availableData
            if bytes.isEmpty { reader.readabilityHandler = nil; return }
            let line = String(decoding: bytes.suffix(1024), as: UTF8.self)
                .split(whereSeparator: \.isNewline).last.map(String.init) ?? ""
            Task { @MainActor in
                guard let self, self.child === proc, !self.stopping, !line.isEmpty else { return }
                self.detail = line
            }
        }
        proc.terminationHandler = { [weak self] finished in
            Task { @MainActor in
                guard let self, self.child === finished else { return }
                if self.stopping { self.detail = "Sharing stopped." }
                else if self.detail.isEmpty { self.detail = "Host exited (\(finished.terminationStatus)). Check Tailscale and Mac permissions." }
                self.child = nil; self.lifeline = nil; self.running = false; self.stopping = false
            }
        }
        detail = ""
        do {
            try proc.run()
            child = proc; lifeline = pipe; running = true
        } catch { detail = error.localizedDescription }
    }

    func stop() {
        guard child != nil, !stopping else { return }
        stopping = true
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
                if let url = URL(string: "fr://" + host.machineName + ":8443") {
                    ShareLink(item: url.absoluteString) { Label("Send machine link to iPhone or iPad", systemImage: "square.and.arrow.up") }
                }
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
                Text(host.stopping ? "Stopping…" : host.running ? "Host process is running" : "Host is off")
            }
            if !host.detail.isEmpty { Text(host.detail).font(.caption).textSelection(.enabled).lineLimit(4) }
        }
        .padding(24).frame(width: 490).fixedSize(horizontal: false, vertical: true)
        .task { await host.refreshName() }
    }
}

@main
private struct FrankenRemoteHostApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    init() {
        switch CommandLine.arguments.dropFirst().first {
        case "--supervise-control-clipboard": exit(supervise(control: true, clipboard: true))
        case "--supervise-control": exit(supervise(control: true, clipboard: false))
        case "--supervise-view": exit(supervise(control: false, clipboard: false))
        default: break
        }
    }
    var body: some Scene {
        Window("FrankenRemote Host", id: "host") { HostWindow() }.windowResizability(.contentSize)
    }
}
