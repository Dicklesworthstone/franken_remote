import SwiftUI

@main
struct FrankenRemoteApp: App {
    @StateObject private var model = AppModel()
    @Environment(\.scenePhase) private var scenePhase

    #if DEBUG
    @State private var appliedLaunchArguments = false
    #endif

    var body: some Scene {
        WindowGroup {
            MachinePickerView()
                .environmentObject(model)
                .environmentObject(model.store)
                .environmentObject(model.settings)
                .fullScreenCover(item: Binding(
                    get: { model.session.map(ActiveSession.init) },
                    set: { [original = model.session] value in
                        if value == nil, let original { model.disconnect(original) }
                    })
                ) { active in
                    SessionScreen(session: active.session)
                        .id(active.session.handle)
                        .environmentObject(model)
                        .environmentObject(model.settings)
                }
        }
        .onChange(of: scenePhase, initial: true) { _, phase in
            model.scenePhaseChanged(phase)
            #if DEBUG
            if phase == .active, !appliedLaunchArguments {
                appliedLaunchArguments = true
                model.applyDebugLaunchArguments(ProcessInfo.processInfo.arguments)
            }
            #endif
        }
    }
}

/// Identifies the presented session for `fullScreenCover`.
struct ActiveSession: Identifiable {
    let session: RemoteSession
    var id: ObjectIdentifier { ObjectIdentifier(session) }
}
