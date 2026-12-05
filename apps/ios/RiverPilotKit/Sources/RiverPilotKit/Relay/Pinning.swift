import CryptoKit
import Foundation
import Security

/// Minimal DER reading: enough to find the SubjectPublicKeyInfo inside an
/// X.509 certificate without an ASN.1 library.
public enum SPKI {
    public static func sha256Base64(_ spki: Data) -> String {
        Data(SHA256.hash(data: spki)).base64EncodedString()
    }

    /// `Certificate → tbsCertificate → subjectPublicKeyInfo`, as DER bytes
    /// including its SEQUENCE header.
    public static func extract(fromCertificateDER der: Data) -> Data? {
        guard let certificate = element(in: der, at: der.startIndex), certificate.tag == 0x30,
            let tbs = element(in: der, at: certificate.contentStart), tbs.tag == 0x30
        else { return nil }
        var cursor = tbs.contentStart
        let end = tbs.contentEnd
        var fields: [Element] = []
        while cursor < end, let field = element(in: der, at: cursor) {
            fields.append(field)
            cursor = field.contentEnd
        }
        // tbsCertificate: [0] version?, serialNumber, signature, issuer, validity, subject, subjectPublicKeyInfo
        let offset = fields.first?.tag == 0xA0 ? 1 : 0
        guard fields.count > offset + 5 else { return nil }
        let spki = fields[offset + 5]
        guard spki.tag == 0x30 else { return nil }
        return der[spki.start..<spki.contentEnd]
    }

    struct Element {
        let tag: UInt8
        let start: Int
        let contentStart: Int
        let contentEnd: Int
    }

    static func element(in data: Data, at start: Int) -> Element? {
        guard start + 2 <= data.endIndex else { return nil }
        let tag = data[start]
        var cursor = start + 1
        var length = Int(data[cursor])
        cursor += 1
        if length & 0x80 != 0 {
            let count = length & 0x7F
            guard count > 0, count <= 4, cursor + count <= data.endIndex else { return nil }
            length = 0
            for _ in 0..<count {
                length = (length << 8) | Int(data[cursor])
                cursor += 1
            }
        }
        guard cursor + length <= data.endIndex else { return nil }
        return Element(tag: tag, start: start, contentStart: cursor, contentEnd: cursor + length)
    }
}

/// How a socket's TLS server is trusted.
public enum ServerTrust: Sendable, Equatable {
    /// A River Pilot daemon's own self-signed certificate: exactly the key whose
    /// SubjectPublicKeyInfo hashes to `pin`, whatever names and dates the
    /// certificate carries, with no other trust and no fallback.
    case certificate(pin: Data)

    /// Why `trust` is refused, or `nil` when it is trusted.
    public func evaluate(_ trust: SecTrust) -> String? {
        switch self {
        case .certificate(let pin):
            guard let chain = SecTrustCopyCertificateChain(trust) as? [SecCertificate], let leaf = chain.first else {
                return "no certificate"
            }
            guard let leafPin = certificatePin(der: SecCertificateCopyData(leaf) as Data) else {
                return "the certificate's key could not be read"
            }
            guard leafPin == pin else {
                return "this isn't the River Pilot this phone paired with: its certificate changed"
            }
            return nil
        }
    }
}
