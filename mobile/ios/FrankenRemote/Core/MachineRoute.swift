import Foundation
import Network

/// An optional network destination. The TLS server name and the host's
/// independent Tailscale identity checks are the same as for a DNS lookup.
enum MachineRoute {
    // An IPv4 alternate is at most 15 bytes, an IPv6 one at most 39.
    static let maximumLinkBytes = 309 + 11 + 39

    static func address(_ text: String) -> String? {
        guard !text.isEmpty, text.utf8.count <= 39,
              text.utf8.allSatisfy({ "0123456789abcdefABCDEF:.".utf8.contains($0) }) else { return nil }
        if let ip = IPv6Address(text) {
            let bytes = Array(ip.rawValue)
            guard bytes.starts(with: [0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0]),
                  Array(bytes[6...7]) != [0x0b, 0x1a],
                  ip != IPv6Address("fd7a:115c:a1e0::53") else { return nil }
            return ip.debugDescription
        }
        if let ip = IPv4Address(text) {
            let b = Array(ip.rawValue)
            guard b[0] == 100, (64...127).contains(b[1]),
                  !(b[1] == 100 && b[2] == 100),
                  !(b[1] == 115 && (92...93).contains(b[2])),
                  text == b.map(String.init).joined(separator: ".") else { return nil }
            return text
        }
        return nil
    }
}
