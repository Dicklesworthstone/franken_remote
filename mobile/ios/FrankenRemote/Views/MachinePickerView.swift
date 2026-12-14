import SwiftUI
import UIKit

/// The home screen: the user's saved machines, add-by-name, and the
/// reconnect offer after the app comes back to the foreground.
struct MachinePickerView: View {
    @Environment(\.scenePhase) private var scenePhase
    @EnvironmentObject private var model: AppModel
    @EnvironmentObject private var store: HostStore
    @EnvironmentObject private var settings: AppSettings
    @StateObject private var pictureWindow = PickerWindow()
    @State private var editing: HostEditor.Target?
    @State private var showSettings = false
    @State private var showSetup = false
    @Binding var showScanner: Bool
    @State private var scannedLink: MachineLink?
    @State private var showReceivedFiles = false
    @State private var confirmReceiving = false
    @State private var receiveHost: SavedHost?
    @State private var receiveMachine: DirectoryMachine?
    @State private var reviewState = MachineLinkReview()
    @AccessibilityFocusState private var reviewFocused: Bool
    @State private var linkError: String?

    var body: some View {
        NavigationStack {
            List {
                linkReview
                if let offer = model.reconnectOffer {
                    Section {
                        Button {
                            model.reconnect(offer)
                        } label: {
                            Label("Resume viewing \(offer.host.title)", systemImage: "arrow.clockwise")
                        }
                        .disabled(!model.online)
                        Button("Not now", role: .cancel) { model.reconnectOffer = nil }
                    } footer: {
                        Text("\(offer.reason) Resume opens a fresh view. Control requires another request.")
                    }
                }
                if let starting = model.starting {
                    Section {
                        HStack(spacing: 10) {
                            ProgressView()
                            Text("Connecting to \(starting.host.title)…")
                                .foregroundStyle(.secondary)
                        }
                        Button("Cancel", role: .cancel) { model.disconnect() }
                    }
                }
                if let error = model.startError {
                    Section {
                        Label(error, systemImage: "exclamationmark.triangle")
                            .foregroundStyle(.orange)
                    }
                }
                if !model.online {
                    Section {
                        Label("This device is offline.", systemImage: "wifi.slash")
                            .foregroundStyle(.secondary)
                    }
                }
                if !store.hosts.isEmpty || model.hasDirectoryMachines || model.startError != nil || model.reconnectOffer != nil {
                    Section {
                        ForEach(sortedHosts) { host in
                            HostRow(host: host) { control in
                                model.connect(host, control: control, windowPixels: pictureWindow.pixels)
                            } edit: {
                                editing = .edit(host)
                            } receiveFiles: {
                                receiveHost = host
                                receiveMachine = nil
                                confirmReceiving = true
                            }
                        }
                        .onDelete { offsets in
                            let hosts = sortedHosts
                            for index in offsets { store.remove(hosts[index].id) }
                        }
                        if store.hosts.isEmpty {
                            Button { showScanner = true } label: {
                                Label("Scan setup code", systemImage: "qrcode.viewfinder")
                            }
                        }
                        Button { editing = .add } label: {
                            Label("Add a machine", systemImage: "plus.circle")
                        }
                    } header: {
                        Text("Machines")
                    }
                }
                if !store.hosts.isEmpty || model.hasDirectoryMachines {
                    if model.starting == nil && model.reconnectOffer == nil {
                        Section {
                            Toggle("Share clipboard text for one connection", isOn: $model.shareClipboardOnce)
                        } footer: {
                            Text("After you take control, copied text can go both ways. iOS may ask before pasting. Leave this off to control the computer without sharing text.")
                        }
                    }
                    DirectorySection(listing: model.listing, snapshot: model.directorySnapshot,
                                     current: model.directoryIsCurrent, asking: model.listingFrom) { machine, control in
                        model.connect(machine, control: control, windowPixels: pictureWindow.pixels)
                    } receiveFiles: { machine in
                        receiveHost = nil
                        receiveMachine = machine
                        confirmReceiving = true
                    }
                }
            }
            .refreshable { await model.refreshDirectory() }
            .task(id: directoryRefreshNames) {
                if directoryRefreshNames != nil { await model.refreshDirectory() }
            }
            .navigationTitle("FrankenRemote")
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button { showReceivedFiles = true } label: {
                        Image(systemName: "tray.and.arrow.down")
                    }
                    .accessibilityLabel("Received files")
                }
                ToolbarItem(placement: .topBarTrailing) {
                    if !store.hosts.isEmpty {
                        Button { showScanner = true } label: {
                            Image(systemName: "qrcode.viewfinder")
                        }
                        .accessibilityLabel("Scan setup code")
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        showSettings = true
                    } label: {
                        Image(systemName: "gearshape")
                    }
                    .accessibilityLabel("Settings")
                }
            }
            .sheet(item: $editing, onDismiss: {
                if reviewState.current != nil { reviewFocused = true }
            }) { target in
                HostEditor(target: target, reviewLink: { review($0) })
                    .environmentObject(store)
                    .environmentObject(settings)
            }
            .sheet(isPresented: $showSettings) {
                SettingsView().environmentObject(settings)
            }
            .sheet(isPresented: $showSetup) {
                NavigationStack {
                    HostSetupView()
                        .toolbar {
                            ToolbarItem(placement: .confirmationAction) {
                                Button("Done") { showSetup = false }
                            }
                        }
                }
            }
            .sheet(isPresented: $showScanner, onDismiss: connectAfterScanning) {
                MachineCodeScanner { link in
                    scannedLink = link
                    showScanner = false
                }
            }
            .sheet(isPresented: $showReceivedFiles) { ReceivedFilesView() }
            .confirmationDialog("Allow files from \(receiveHost?.title ?? receiveMachine?.machine ?? "this host")?", isPresented: $confirmReceiving,
                                titleVisibility: .visible) {
                Button("Connect and allow receiving") {
                    if let host = receiveHost { model.connect(host, control: true, receiveFiles: true, windowPixels: pictureWindow.pixels) }
                    else if let machine = receiveMachine { model.connect(machine, control: true, receiveFiles: true, windowPixels: pictureWindow.pixels) }
                    receiveHost = nil
                    receiveMachine = nil
                }
                Button("Cancel", role: .cancel) {
                    receiveHost = nil
                    receiveMachine = nil
                }
            } message: {
                Text("Once you take control, this host can send selected files into FrankenRemote on this device: up to 256 MiB per file and 1 GiB for this session. Existing files are kept. Nothing opens automatically. This permission ends with the original connection; a reconnect needs a new choice.")
            }
            .overlay {
                if store.hosts.isEmpty && !model.hasDirectoryMachines && reviewState.current == nil && linkError == nil &&
                    model.startError == nil && model.reconnectOffer == nil && model.starting == nil {
                    ContentUnavailableView {
                        Label("No machines yet", systemImage: "desktopcomputer")
                    } description: {
                        Text("Start FrankenRemote Host on your Mac, then scan its setup code.")
                    } actions: {
                        Button("Scan setup code") { showScanner = true }
                            .buttonStyle(.borderedProminent)
                        Button("Add a machine manually") { editing = .add }
                        Button("Set up my computer") { showSetup = true }
                    }
                }
            }
        }
        .background(PickerWindowMarker(owner: pictureWindow))
        .onOpenURL { review(MachineLink($0)) }
        .onChange(of: model.session != nil || model.starting != nil) { _, busy in
            if busy {
                showScanner = false
                dismissLink()
            }
        }
    }

    @ViewBuilder
    private var linkReview: some View {
        if let item = reviewState.current {
            let link = item.link
            let saved = store.savedHost(for: link)
            Section {
                Text(verbatim: link.name)
                    .textSelection(.enabled)
                    .accessibilityFocused($reviewFocused)
                    .onAppear { reviewFocused = true }
                DisclosureGroup("Connection details") {
                    LabeledContent("Port", value: String(link.port))
                    MachineLinkRoutes(link: link)
                }
                if let saved, link.address != nil, !link.routes.contains(where: saved.permitsRoute) {
                    Text("This address conflicts with the saved machine. Check the address in Edit machine.")
                } else {
                    Button(saved == nil ? "Save and view only" : "View only") {
                        guard scenePhase == .active, model.online,
                              let accepted = reviewState.take(item.id) else { return }
                        model.connectSetup(accepted.link, scanned: accepted.scanned, windowPixels: pictureWindow.pixels)
                    }
                    .disabled(!model.online)
                }
                Button("Dismiss", role: .cancel) { _ = reviewState.take(item.id) }
            } header: {
                Text("Review machine")
            }
        } else if let linkError {
            Section {
                Label(linkError, systemImage: "exclamationmark.triangle")
                Button("Dismiss", role: .cancel) { dismissLink() }
            } header: {
                Text("Machine link")
            }
        }
    }

    private func connectAfterScanning() {
        guard let scannedLink else { return }
        self.scannedLink = nil
        guard model.session == nil, model.starting == nil else { return }
        if scenePhase == .active && model.online { model.connectSetup(scannedLink, scanned: true, windowPixels: pictureWindow.pixels) }
        else { review(scannedLink, scanned: true) }
    }

    private func review(_ link: MachineLink?, scanned: Bool = false) {
        guard model.session == nil, model.starting == nil else { return }
        scannedLink = nil
        showScanner = false
        reviewState.show(link, scanned: scanned)
        linkError = link == nil ? "This link needs a full MagicDNS machine name and an optional service port." : nil
    }

    private func dismissLink() {
        reviewState.show(nil)
        linkError = nil
    }

    private var sortedHosts: [SavedHost] {
        store.hosts.sorted {
            ($0.lastConnected ?? .distantPast, $1.title) > ($1.lastConnected ?? .distantPast, $0.title)
        }
    }

    private var directoryRefreshNames: [String]? {
        guard model.session == nil, model.starting == nil else { return nil }
        return store.hosts.map(\.name)
    }
}

/// The picker can be in a split view or on an external display. Read its own
/// window at the gesture, after any resize or rotation.
@MainActor
private final class PickerWindow: ObservableObject {
    weak var marker: UIView?
    var pixels: CGSize? { AppModel.windowPixels(marker?.window) }
}

private struct PickerWindowMarker: UIViewRepresentable {
    let owner: PickerWindow

    func makeUIView(context: Context) -> UIView {
        let view = UIView()
        view.isUserInteractionEnabled = false
        owner.marker = view
        return view
    }

    func updateUIView(_ uiView: UIView, context: Context) {}
}

/// The machines a saved host listed from its Tailscale (`frd run
/// --directory`): only what it sent, its refusal, or why it was unreachable.
private struct DirectorySection: View {
    let listing: DirectoryResult?
    let snapshot: DirectorySnapshot?
    let current: Bool
    let asking: String?
    let connect: (DirectoryMachine, Bool) -> Void
    let receiveFiles: (DirectoryMachine) -> Void

    var body: some View {
        Section {
            if let asking, listing == nil, snapshot == nil {
                HStack(spacing: 10) {
                    ProgressView()
                    Text("Asking \(label(asking)) for your machines…")
                        .foregroundStyle(.secondary)
                }
            }
            if let snapshot {
                ForEach(snapshot.machines) { machine in
                    DirectoryRow(machine: machine, current: current, connect: connect, receiveFiles: receiveFiles)
                }
            }
            switch listing {
            case .refused(let via, let refusal):
                Label(refusal.message(via: label(via)), systemImage: "list.bullet.rectangle")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            case .failed(let via, let end, _):
                Label("Couldn't ask \(label(via)) for your machines: \(SessionEnd(code: end).title.lowercased()).",
                      systemImage: "exclamationmark.triangle")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            case .listed, nil:
                EmptyView()
            }
        } header: {
            Text("Machines on your tailnet")
        } footer: {
            if let snapshot {
                if current {
                    Text(snapshot.truncated
                         ? "Listed by \(label(snapshot.via)). The list is incomplete."
                         : "Listed by \(label(snapshot.via)).")
                } else {
                    Text("Last listed by \(label(snapshot.via)) on \(snapshot.receivedAt.formatted(date: .abbreviated, time: .shortened)).")
                }
            } else if asking == nil, listing == nil {
                Text("A saved machine running FrankenRemote with --directory lists the rest of your machines here.")
            }
        }
    }

    private func label(_ name: String) -> String {
        String(name.split(separator: ".").first ?? Substring(name))
    }
}

private struct DirectoryRow: View {
    let machine: DirectoryMachine
    let current: Bool
    let connect: (DirectoryMachine, Bool) -> Void
    let receiveFiles: (DirectoryMachine) -> Void

    var body: some View {
        Button {
            connect(machine, true)
        } label: {
            HStack(spacing: 12) {
                Image(systemName: symbol)
                    .font(.title2)
                    .foregroundStyle(current && machine.online ? AnyShapeStyle(.tint) : AnyShapeStyle(.secondary))
                    .frame(width: 32)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(machine.machine).font(.headline)
                        if current && machine.serving {
                            Text("this host")
                                .font(.caption2)
                                .padding(.horizontal, 5)
                                .padding(.vertical, 1)
                                .background(.quaternary, in: Capsule())
                        }
                    }
                    Text(details).font(.caption).foregroundStyle(.secondary)
                        .lineLimit(1).truncationMode(.middle)
                    if let addresses {
                        Text(addresses).font(.caption2.monospaced()).foregroundStyle(.secondary)
                            .lineLimit(1).truncationMode(.middle)
                    }
                }
                Spacer()
                if current {
                    Circle()
                        .fill(machine.online ? Color.green : Color.secondary.opacity(0.4))
                        .frame(width: 8, height: 8)
                        .accessibilityLabel(machine.online ? "Online" : "Offline")
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .disabled(machine.pin == nil)
        .contextMenu {
            Button { connect(machine, true) } label: { Label("View and control", systemImage: "cursorarrow.rays") }
            Button { connect(machine, false) } label: { Label("View only", systemImage: "eye") }
            Button { receiveFiles(machine) } label: { Label("Connect and receive files…", systemImage: "tray.and.arrow.down") }
        }
    }

    private var symbol: String {
        switch machine.os.lowercased() {
        case "ios": return "iphone"
        case "android": return "smartphone"
        case "macos": return "desktopcomputer"
        case "windows", "linux": return "pc"
        default: return "server.rack"
        }
    }

    private var details: String {
        if !current { return machine.os.isEmpty ? machine.name : machine.os }
        let state = machine.online ? "online" : "offline"
        return machine.os.isEmpty ? "\(machine.name) · \(state)" : "\(machine.os) · \(state)"
    }

    private var addresses: String? {
        let listed = [machine.ipv4, machine.ipv6].compactMap { $0 }
        return listed.isEmpty ? nil : listed.joined(separator: "  ")
    }
}

private struct HostRow: View {
    let host: SavedHost
    let connect: (Bool) -> Void
    let edit: () -> Void
    let receiveFiles: () -> Void

    var body: some View {
        Button {
            connect(true)
        } label: {
            HStack(spacing: 12) {
                Image(systemName: "desktopcomputer")
                    .font(.title2)
                    .foregroundStyle(.tint)
                    .frame(width: 32)
                VStack(alignment: .leading, spacing: 2) {
                    Text(host.title).font(.headline)
                    Text(host.name).font(.caption).foregroundStyle(.secondary)
                        .lineLimit(1).truncationMode(.middle)
                }
                Spacer()
                if host.pin != nil {
                    Image(systemName: "lock.fill")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .accessibilityLabel("Address pinned")
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .contextMenu {
            Button { connect(true) } label: { Label("View and control", systemImage: "cursorarrow.rays") }
            Button { connect(false) } label: { Label("View only", systemImage: "eye") }
            Button(action: receiveFiles) { Label("Connect and receive files…", systemImage: "tray.and.arrow.down") }
            if let url = host.shareURL {
                ShareLink(item: url) { Label("Share machine link", systemImage: "square.and.arrow.up") }
            }
            Button { edit() } label: { Label("Edit", systemImage: "pencil") }
        }
        .swipeActions(edge: .leading) {
            Button { edit() } label: { Label("Edit", systemImage: "pencil") }.tint(.blue)
        }
    }
}

/// Add or edit a machine.
/// Each address has a distinct spoken label in the editor and in the review.
struct MachineLinkRoutes: View {
    let link: MachineLink

    static func label(for address: String) -> String {
        address.contains(":") ? "Tailscale IPv6 address" : "Tailscale IPv4 address"
    }

    var body: some View {
        ForEach(link.routes, id: \.self) { route in
            LabeledContent(Self.label(for: route)) { Text(verbatim: route) }
                .accessibilityElement(children: .combine)
        }
    }
}

struct HostEditor: View {
    enum Target: Identifiable {
        case add
        case edit(SavedHost)
        var id: String {
            switch self {
            case .add: return "add"
            case .edit(let host): return host.id.uuidString
            }
        }
    }

    let target: Target
    let reviewLink: (MachineLink) -> Void
    @EnvironmentObject private var store: HostStore
    @EnvironmentObject private var settings: AppSettings
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var nickname = ""
    @State private var port = ""
    @State private var route = ""
    @State private var showConnectionDetails = false
    @State private var loaded = false

    private var existing: SavedHost? {
        if case .edit(let host) = target { return store.host(host.id) }
        return nil
    }

    private var address: MachineAddressInput { MachineAddressInput(name, portField: port, addressField: route) }
    private var problem: HostNameProblem? { store.problem(with: address.name, excluding: existing?.id) }
    private var routeConflicts: Bool {
        guard let host = existing, host.name == address.name, let route = address.linkAddress else { return false }
        if let link = address.routedLink { return !link.routes.contains(where: host.permitsRoute) }
        return !host.permitsRoute(route)
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("machine.tailnet.ts.net", text: $name)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .keyboardType(.URL)
                        .textContentType(.URL)
                } header: {
                    Text("MagicDNS name or machine link")
                } footer: {
                    if address.routedLink != nil {
                        Text("Review the advertised addresses, then choose whether to open a view-only connection. The machine is saved after viewing begins.")
                    } else {
                        nameHelp
                    }
                }
                if address.routedLink == nil {
                    Section("Label (optional)") {
                        TextField("Studio Mac", text: $nickname)
                    }
                }
                Section {
                    DisclosureGroup("Connection details", isExpanded: $showConnectionDetails) {
                        Text("Port").font(.caption).foregroundStyle(.secondary)
                        if address.portFromLink || address.portFromName {
                            if let port = address.port {
                                LabeledContent(address.portFromLink ? "Port from link" : "Port from name", value: String(port))
                            } else {
                                Text("Enter a port from 1 to 65535 in the machine name.").foregroundStyle(.orange)
                            }
                        } else {
                            TextField("8443", text: $port).keyboardType(.numberPad)
                        }
                        Text("Tailscale address (optional)").font(.caption).foregroundStyle(.secondary)
                        if let link = address.routedLink {
                            MachineLinkRoutes(link: link)
                        } else {
                            TextField("Tailscale IPv4 or IPv6 address", text: $route)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                                .keyboardType(.URL)
                        }
                        if address.invalidAddress {
                            Text("Enter a Tailscale IPv4 or IPv6 address.").foregroundStyle(.orange)
                        } else if routeConflicts {
                            Text("This address conflicts with the saved address pin.").foregroundStyle(.orange)
                        } else if address.port == nil && !address.portFromName {
                            Text("Enter a port from 1 to 65535.").foregroundStyle(.orange)
                        } else {
                            Text("The default port is 8443. FrankenRemote Host shows its port and address under Connection details.")
                                .font(.footnote).foregroundStyle(.secondary)
                        }
                    }
                }
                if address.routedLink == nil, let host = existing, host.pin != nil {
                    Section {
                        Button("Forget the saved address pin", role: .destructive) {
                            store.forgetPin(host.id)
                            route = ""
                        }
                    } footer: {
                        Text("The pin records the tailnet addresses this name had when you first connected. Forget it only if you re-created this machine in Tailscale.")
                    }
                }
            }
            .navigationTitle(existing == nil ? "Add a machine" : "Edit machine")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    if let link = address.routedLink {
                        Button("Review machine") {
                            reviewLink(link)
                            dismiss()
                        }
                        .accessibilityHint("Shows the machine and its connection details before opening a view.")
                    } else {
                        Button("Save") { save() }.disabled(problem != nil || address.port == nil || address.invalidAddress || routeConflicts)
                    }
                }
            }
            .onAppear(perform: load)
            .onChange(of: address.port == nil || address.invalidAddress || routeConflicts) { _, problem in
                if loaded, problem { showConnectionDetails = true }
            }
            .onChange(of: address.name) { previous, current in
                if let host = existing, previous == host.name, current != host.name, route == host.linkAddress {
                    route = ""
                }
            }
        }
    }

    @ViewBuilder
    private var nameHelp: some View {
        switch problem {
        case .some(.notTailnetName) where !name.isEmpty:
            Text("Enter a full MagicDNS name or paste a machine link from FrankenRemote.")
                .foregroundStyle(.orange)
        case .some(.duplicate):
            Text("This machine is already saved.").foregroundStyle(.orange)
        default:
            Text("FrankenRemote checks the machine's certificate for exactly this name.")
        }
    }

    private func load() {
        guard !loaded else { return }
        loaded = true
        if let host = existing {
            name = host.name
            nickname = host.nickname ?? ""
            port = String(host.port)
            route = host.linkAddress ?? ""
        } else {
            port = String(settings.defaultPort)
        }
    }

    private func save() {
        let endpoint = address
        guard endpoint.routedLink == nil, problem == nil, !endpoint.invalidAddress, !routeConflicts, let port = endpoint.port else { return }
        let label = nickname.trimmingCharacters(in: .whitespaces)
        if var host = existing {
            host.name = endpoint.name
            host.nickname = label.isEmpty ? nil : label
            host.port = port
            host.linkAddress = endpoint.linkAddress
            store.update(host, reviewedRoute: true)
        } else {
            store.add(endpoint.name, port: port, nickname: label, linkAddress: endpoint.linkAddress)
        }
        dismiss()
    }
}
