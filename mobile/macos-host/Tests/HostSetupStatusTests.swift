import Darwin
import Foundation

@main
struct HostSetupStatusTests {
    static func main() {
        let status = Data(#"{"outcome":"success","data":{"tailnet_connected":true,"local_node_name":"Studio.tailtest.ts.net.","local_ip":"100.64.0.2","local_ips":["100.64.0.2","fd7a:115c:a1e0::2"]}}"#.utf8)
        let identity = HostTailnetIdentity(status: status)!
        precondition(identity.name == "studio.tailtest.ts.net")
        precondition(identity.addresses == ["100.64.0.2", "fd7a:115c:a1e0::2"])

        let jobText = """
        {
            "Label" = "com.frankenremote.frd";
            "Program" = "/Users/example/Library/Application Support/FrankenRemote/bin/frd";
            "PID" = 16;
            "ProgramArguments" = (
                "/Users/example/Library/Application Support/FrankenRemote/bin/frd";
                "run";
            );
        };
        """
        precondition(BackgroundHost.Job(Data(jobText.utf8))?.pid == 16)
        let impostor = jobText.replacingOccurrences(of: "/bin/frd", with: "/bin/other")
        precondition(BackgroundHost.Job(Data(impostor.utf8)) == nil)

        let ipv6Only = "p16\ncfrd\nf3\nn[fd7a:115c:a1e0::2]:8444\nf8\nn127.0.0.1:8443\nf9\nn100.64.0.3:8445\n"
        let endpoint = BackgroundHost.endpoint(Data(ipv6Only.utf8), pid: 16, addresses: identity.addresses)
        precondition(endpoint?.link(name: identity.name)?.absoluteString == "fr://studio.tailtest.ts.net:8444?via=fd7a:115c:a1e0::2")
        precondition(BackgroundHost.endpoint(Data(ipv6Only.utf8), pid: 17, addresses: identity.addresses) == nil)
        let ambiguous = ipv6Only + "f11\nn100.64.0.2:8443\n"
        precondition(BackgroundHost.endpoint(Data(ambiguous.utf8), pid: 16, addresses: identity.addresses) == nil)
        let dual = ipv6Only + "f11\nn100.64.0.2:8444\n"
        let both = BackgroundHost.endpoint(Data(dual.utf8), pid: 16, addresses: identity.addresses)
        precondition(both?.addresses == identity.addresses)
        precondition(both?.link(name: identity.name)?.absoluteString == "fr://studio.tailtest.ts.net:8444?via=fd7a:115c:a1e0::2")
        precondition(both?.link(name: identity.name, includeAlternate: true)?.absoluteString ==
                     "fr://studio.tailtest.ts.net:8444?via=fd7a:115c:a1e0::2&alternate=100.64.0.2")

        let lostListener = HostStartupProgress.listening.afterListenerClosed()
        precondition(lostListener == .waitingForListener)
        precondition(lostListener.afterExit(requested: false, successful: false) == .failed)
        precondition(lostListener.afterExit(requested: true, successful: false) == .stopped)
        let refusal = HostStartupProgress.refused("Check the network.")
        precondition(refusal.afterListenerClosed().afterExit(requested: false, successful: false) == refusal)
        precondition(HostStartupProgress.awaitingScreenRecording.afterExit(requested: false, successful: false) == .awaitingScreenRecording)
        print("Mac setup status tests passed")

        if CommandLine.arguments.count == 3, CommandLine.arguments[1] == "--live" {
            let client = URL(fileURLWithPath: CommandLine.arguments[2])
            let current = HostSetupStatus.read(client: client, checkBackground: true)
            guard let identity = current.identity, case .listening(let endpoint) = current.background,
                  endpoint.link(name: identity.name) != nil else {
                print("The local LaunchAgent did not report a live tailnet listener")
                exit(1)
            }
            print("Verified the live LaunchAgent listener for setup")
        }
    }
}
