import CryptoKit
import Foundation

/// Two repeating optical frames carry the ordinary machine link. The digest
/// keeps fragments of different links apart and detects corrupted input.
enum MachineSetupCode {
    private static let prefix = "FRQR1"
    private static let digestBytes = 32
    private static let maxPartBytes = (MachineRoute.maximumLinkBytes + 1) / 2
    private static let maxFrameBytes = prefix.utf8.count + 4 + base64Length(digestBytes) + base64Length(maxPartBytes)

    static func frames(for link: String) -> [String]? {
        guard (2...MachineRoute.maximumLinkBytes).contains(link.utf8.count) else { return nil }
        let bytes = Data(link.utf8)
        let id = digest(of: bytes).base64EncodedString()
        let midpoint = bytes.count / 2
        return [bytes.prefix(midpoint), bytes.suffix(from: midpoint)].enumerated().map { offset, part in
            "\(prefix):\(offset + 1):\(id):\(part.base64EncodedString())"
        }
    }

    private static func digest(of data: Data) -> Data { Data(SHA256.hash(data: data)) }

    private static func base64Length(_ bytes: Int) -> Int { 4 * ((bytes + 2) / 3) }

    struct Collector {
        private static let assemblyLifetime: Duration = .seconds(3)
        private var id: Data?
        private var parts: [Substring: Data] = [:]
        private var firstSeen: ContinuousClock.Instant?
        var receivedCount: Int { parts.count }

        mutating func ingest(_ text: String, now: ContinuousClock.Instant = .now) -> String? {
            if let firstSeen, now >= firstSeen + Self.assemblyLifetime {
                self = Self()
            }
            guard text.utf8.count <= maxFrameBytes else { return nil }
            let fields = text.split(separator: ":", omittingEmptySubsequences: false)
            guard fields.count == 4, fields[0] == prefix, fields[1] == "1" || fields[1] == "2",
                  fields[2].utf8.count == base64Length(digestBytes),
                  let digest = Data(base64Encoded: String(fields[2])), digest.count == digestBytes,
                  id == nil || id == digest, parts[fields[1]] == nil,
                  let part = Data(base64Encoded: String(fields[3])), (1...maxPartBytes).contains(part.count) else { return nil }
            id = digest
            parts[fields[1]] = part
            if firstSeen == nil { firstSeen = now }
            guard let first = parts["1"], let second = parts["2"] else { return nil }

            self = Self()
            let combined = first + second
            guard combined.count <= MachineRoute.maximumLinkBytes,
                  first.count == combined.count / 2,
                  MachineSetupCode.digest(of: combined) == digest else { return nil }
            return String(data: combined, encoding: .utf8)
        }
    }
}
