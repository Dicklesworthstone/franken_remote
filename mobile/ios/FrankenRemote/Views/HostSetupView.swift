import SwiftUI

struct HostSetupView: View {
    private let hostGuide = URL(string: "https://github.com/Dicklesworthstone/franken_remote/blob/host-macos-v1.0.0/docs/macos-host.md")!
    private let networkGuide = URL(string: "https://tailscale.com/docs/how-to/set-up-https-certificates")!
    private let macInstaller = URL(string: "https://github.com/Dicklesworthstone/franken_remote/releases/download/host-macos-v1.0.0/FrankenRemote-Host-macOS.dmg")!
    private let releases = URL(string: "https://github.com/Dicklesworthstone/franken_remote/releases/tag/v0.1.0")!
    private let tailscale = URL(string: "https://tailscale.com/download")!

    var body: some View {
        List {
            Section("Connect both devices") {
                Text("Install Tailscale on this device and your computer. Sign in to the same account on both. Check that Tailscale says Connected on this device before opening the machine link.")
                Link("Get Tailscale", destination: tailscale)
                Text("On the Mac, download the standalone Tailscale app from its website. Your Tailscale network needs MagicDNS and HTTPS certificates turned on.")
                Link("Check the network settings", destination: networkGuide)
            }
            Section("Set up the computer") {
                Text("On an Apple silicon Mac with macOS 14 or later, open the included disk image, drag FrankenRemote Host to Applications, then open it and choose Start host.")
                ShareLink(item: macInstaller) { Label("Send the free Mac installer", systemImage: "square.and.arrow.up") }
                Text("Allow Screen Recording to share the display. Allow Accessibility if you turn on pointer and keyboard control.")
                Link("Open the Mac host guide", destination: hostGuide)
                Link("Windows and Linux host downloads", destination: releases)
            }
            Section("Open your desktop") {
                Text("Start sharing on the Mac. When its setup code appears, tap Scan setup code here and point the camera at the Mac. FrankenRemote opens the desktop once it verifies the connection.")
                Text("You can also choose Send machine link on the Mac and open it on this device. For manual setup, enter the full .ts.net name, listening port, and an optional Tailscale address in Add a machine.")
                Text("Tap the saved machine to view the screen. Choose Control when you want to interact and your host allows it.")
            }
        }
        .navigationTitle("Set up a computer")
        .navigationBarTitleDisplayMode(.inline)
    }
}
