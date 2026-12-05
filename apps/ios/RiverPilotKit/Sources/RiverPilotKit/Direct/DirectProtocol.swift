import CryptoKit
import Foundation

/// A phone connected straight to a River Pilot daemon
/// (`crates/relay-protocol/src/direct.rs`, which this mirrors).
///
/// The daemon serves `wss://<address>:<port>/client` with its own
/// self-signed certificate. A pairing link, shown on the desktop as a QR
/// code, gives the phone that URL, the SHA-256 of the certificate's
/// SubjectPublicKeyInfo (the pin) and a one-time code. After the socket
/// opens, the daemon sends a challenge; the phone answers with its device
/// key and a signature over the challenge's nonce and the pin; the daemon
/// welcomes it, and the client frames (`Frames.swift`) follow.
public enum Direct {
    /// Bumped when a phone or a daemon must change to keep working.
    public static let protocolVersion = 1
    /// What every signature starts with.
    public static let signedContext = Data("river-pilot-direct-v1".utf8)
    public static let nonceBytes = 32
    public static let pinBytes = 32
    public static let codeBytes = 32

    /// The phone is not paired with this daemon, or was removed from it.
    public static let closeNotPaired = 4001
    /// The pairing code was unknown, expired or already spent.
    public static let closeCodeRefused = 4002
    /// The hello was malformed, its signature did not verify, or it was late.
    public static let closeBadHello = 4003
    /// This River Pilot stopped taking phones, or moved to another address.
    public static let closeOff = 4004
    /// The computer refused this phone at Allow, or two phones presented
    /// its pairing code.
    public static let closeDenied = 4005
    /// The River Pilot is restarting or updating: the phone redials at once.
    public static let closeRestarting = 4006
    /// Not a close code: the River Pilot answered with a certificate other than
    /// the pinned one, so this phone stops and asks to pair again.
    public static let certificateChanged = 1

    /// The reason a River Pilot gives with a close, as a token the phone puts in
    /// its own words. A River Pilot from before tokens gives a sentence instead.
    public enum Reason {
        /// 4002: the code's ten minutes passed.
        public static let expired = "expired"
        /// 4002: another phone spent the code.
        public static let used = "used"
        /// 4002: the River Pilot knows no such code.
        public static let unknown = "unknown"
        /// 4005: Deny on the computer, or its approval sheet closed.
        public static let denied = "denied"
        /// 4005: two phones presented the code while it waited for Allow.
        public static let leaked = "leaked"
        /// 4001: the phone was removed on the computer.
        public static let revoked = "revoked"
        /// 4001: the computer reset its connection key, unpairing every phone.
        public static let reset = "reset"
        /// 4001: the computer has no such phone, as a revoked phone's later
        /// dials read: it keeps nothing of a phone it removed.
        public static let notPaired = "not paired"
    }

    /// The bytes a hello signs: the context, a zero byte, the nonce and the
    /// pin of the certificate the phone accepted.
    public static func signedMessage(nonce: Data, pin: Data) -> Data {
        var message = signedContext
        message.append(0)
        message.append(nonce)
        message.append(pin)
        return message
    }
}

/// What a `river-pilot://pair?…` link carries.
public struct PairingLink: Sendable, Equatable {
    public static let prefix = "river-pilot://pair?"

    /// `wss://<address>:<port>/client`.
    public var url: URL
    /// SHA-256 of the daemon certificate's SubjectPublicKeyInfo.
    public var pin: Data
    /// The one-time code, as the link carries it (base64url).
    public var code: String
    /// The daemon's host id.
    public var host: String
    /// The daemon's display name.
    public var name: String

    public init(url: URL, pin: Data, code: String, host: String, name: String) {
        self.url = url
        self.pin = pin
        self.code = code
        self.host = host
        self.name = name
    }

    /// Reads a version 1 link, with the library's reader (`MobileCore`):
    /// the one every phone uses, for links of both versions.
    public init(parsing text: String) throws {
        guard case .v1(let link) = try MobileCore.parseLink(text) else { throw PairingLinkProblem.notVersion1 }
        self = link
    }
}

/// What a `wss://` welcome says about the daemon's Iroh endpoint.
public enum IrohOffer: Sendable, Equatable {
    /// No `iroh` field: a daemon from before Iroh, or one rolled back to
    /// before it. The pairing comes back to `wss://` first.
    case absent
    /// A field this app cannot read: neither an offer nor a rollback, so a
    /// change of format never rolls a pairing back.
    case unreadable
    /// The daemon's endpoint. It comes only inside the pinned TLS, after
    /// this phone's signed hello, so no one on the path can offer another.
    case endpoint(IrohDaemonAddress)
}

/// Daemon to phone, before the phone is admitted.
public enum DaemonFrame: Decodable, Sendable, Equatable {
    case challenge(protocolVersion: Int, nonce: Data)
    case welcome(device: String, host: HostInfo, iroh: IrohOffer = .absent)

    private enum Keys: String, CodingKey {
        case type, `protocol`, nonce, device, host, iroh
    }

    /// The `iroh` field of a welcome: `{"endpoint", "relays": [url],
    /// "lookup": "public" | "none" | url, "addrs": ["ip:port"]}`.
    private struct Offer: Decodable {
        let endpoint: String
        let relays: [String]
        let lookup: String
        let addrs: [String]

        /// `nil` when a value is not one this app can use, or the library
        /// would not dial (`MobileCore.dialable`).
        var address: IrohDaemonAddress? {
            guard !endpoint.isEmpty else { return nil }
            let lookup: IrohLookup
            switch self.lookup {
            case "public": lookup = .public
            case "none": lookup = .none
            default:
                guard let url = URL(string: self.lookup), url.scheme == "https" else { return nil }
                lookup = .custom(url)
            }
            var urls: [URL] = []
            for relay in relays {
                guard let url = URL(string: relay), url.scheme == "https" else { return nil }
                urls.append(url)
            }
            let address = IrohDaemonAddress(endpointId: endpoint, relays: urls, lookup: lookup, addrs: addrs)
            return MobileCore.dialable(address) ? address : nil
        }
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: Keys.self)
        switch try container.decode(String.self, forKey: .type) {
        case "challenge":
            let nonce = try container.decode(String.self, forKey: .nonce)
            guard let bytes = Data(base64URL: nonce), bytes.count == Direct.nonceBytes else {
                throw DecodingError.dataCorruptedError(forKey: .nonce, in: container, debugDescription: "a nonce of another length")
            }
            self = .challenge(protocolVersion: try container.decode(Int.self, forKey: .protocol), nonce: bytes)
        case "welcome":
            let offer: IrohOffer
            if !container.contains(.iroh) || (try? container.decodeNil(forKey: .iroh)) == true {
                offer = .absent
            } else if let address = (try? container.decode(Offer.self, forKey: .iroh))?.address {
                offer = .endpoint(address)
            } else {
                offer = .unreadable
            }
            self = .welcome(
                device: try container.decode(String.self, forKey: .device),
                host: try container.decode(HostInfo.self, forKey: .host),
                iroh: offer)
        case let other:
            throw DecodingError.dataCorruptedError(forKey: .type, in: container, debugDescription: "unknown frame \(other)")
        }
    }
}

/// What a phone pairing for the first time adds to its hello.
public struct PairingClaim: Encodable, Sendable, Equatable, CustomStringConvertible {
    public var code: String
    public var name: String
    public var platform = "ios"

    public init(code: String, name: String) {
        self.code = code
        self.name = name
    }

    /// Leaves the code out, so logging a claim never spends it for someone else.
    public var description: String { "PairingClaim(name: \(name), platform: \(platform))" }
}

extension PairingClaim: CustomDebugStringConvertible, CustomReflectable {
    public var debugDescription: String { description }
    public var customMirror: Mirror { Mirror(self, children: ["name": name, "platform": platform], displayStyle: .struct) }
}

/// Phone to daemon: the answer to a challenge.
public struct Hello: Encodable, Sendable, Equatable {
    public var publicKey: Data
    public var signature: Data
    public var pairing: PairingClaim?

    private enum Keys: String, CodingKey {
        case type, publicKey, signature, pairing
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: Keys.self)
        try container.encode("hello", forKey: .type)
        try container.encode(publicKey.base64URL, forKey: .publicKey)
        try container.encode(signature.base64URL, forKey: .signature)
        try container.encodeIfPresent(pairing, forKey: .pairing)
    }
}

extension Data {
    /// Base64url without padding, as the direct protocol writes binary values.
    public var base64URL: String {
        base64EncodedString().replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    public init?(base64URL text: String) {
        guard text.allSatisfy({ $0.isLetter && $0.isASCII || $0.isNumber && $0.isASCII || $0 == "-" || $0 == "_" }) else {
            return nil
        }
        var base64 = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        base64 += String(repeating: "=", count: (4 - base64.count % 4) % 4)
        self.init(base64Encoded: base64)
    }
}

/// SHA-256 of `der`'s SubjectPublicKeyInfo: the pin a pairing link carries.
public func certificatePin(der: Data) -> Data? {
    SPKI.extract(fromCertificateDER: der).map { Data(SHA256.hash(data: $0)) }
}

/// A link's description, debug description and mirror leave its code out,
/// so printing, logging or dumping one never spends the code for someone
/// else.
extension PairingLink: CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    public var description: String { "PairingLink(url: \(url.absoluteString), host: \(host), name: \(name))" }
    public var debugDescription: String { description }
    public var customMirror: Mirror {
        Mirror(self, children: ["url": url, "host": host, "name": name], displayStyle: .struct)
    }
}
