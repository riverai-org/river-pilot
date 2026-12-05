import Foundation
import Testing

@testable import RiverPilotKit

struct PinningTests {
    /// A PEM certificate in `Resources`: `self-signed` is a P-256 one, like a
    /// River Pilot daemon's own.
    static func certificate(_ name: String) throws -> Data {
        let url = try #require(Bundle.module.url(forResource: name, withExtension: "pem", subdirectory: "Resources"))
        let pem = try String(contentsOf: url, encoding: .utf8)
        let body = pem.components(separatedBy: "\n")
            .filter { !$0.hasPrefix("-----") }
            .joined()
        return try #require(Data(base64Encoded: body))
    }

    @Test func spkiExtractionFindsTheKeyOfASelfSignedCertificate() throws {
        let der = try Self.certificate("self-signed")
        let spki = try #require(SPKI.extract(fromCertificateDER: der))
        #expect(spki.first == 0x30)
        #expect(spki.count == 91, "a P-256 SubjectPublicKeyInfo is 91 bytes")
    }
}
