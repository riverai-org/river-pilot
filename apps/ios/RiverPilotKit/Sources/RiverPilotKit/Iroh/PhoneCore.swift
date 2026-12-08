import Darwin
import Foundation

// The Iroh side of the phone as `river-pilot-mobile-ffi` offers it
// (`crates/phone-client`). These types follow the library's objects and
// records one for one, so the app is written, and tested, against
// in-memory fakes; `MobileCore.swift` maps the generated binding onto
// them. Every long call on an object ends early only through that object's
// own `cancel()` or `shutdown()`: the generated Swift binding does not pass a
// task's cancellation on to the library, so callers wrap each await in
// `withTaskCancellationHandler` and cancel there.

/// How the phone finds the daemon's endpoint beyond the addresses it holds.
public enum IrohLookup: Sendable, Equatable, Codable {
    /// n0's public DNS lookup.
    case `public`
    case none
    /// The user's own lookup server.
    case custom(URL)
}

/// Where the paired daemon is: its endpoint id, which the handshake
/// authenticates, and how to reach it.
public struct IrohDaemonAddress: Sendable, Equatable, Codable {
    public var endpointId: String
    /// `https://` relays the daemon uses.
    public var relays: [URL]
    public var lookup: IrohLookup
    /// `ip:port` addresses the daemon listens on, dialled directly.
    public var addrs: [String]

    public init(endpointId: String, relays: [URL], lookup: IrohLookup, addrs: [String]) {
        self.endpointId = endpointId
        self.relays = relays
        self.lookup = lookup
        self.addrs = addrs
    }

    private enum CodingKeys: String, CodingKey {
        case endpointId, relays, lookup, addrs
    }

    private struct LossyRelay: Decodable {
        let url: URL?

        init(from decoder: any Decoder) throws {
            if let text = try? decoder.singleValueContainer().decode(String.self) {
                url = IrohDaemonAddress.httpsURL(text)
            } else if let decoded = try? URL(from: decoder) {
                url = IrohDaemonAddress.httpsURL(decoded.absoluteString)
            } else {
                url = nil
            }
        }
    }

    private struct LossyAddr: Decodable {
        let addr: String?

        init(from decoder: any Decoder) throws {
            addr = try? decoder.singleValueContainer().decode(String.self)
        }
    }

    /// Reads a saved address leniently: malformed or duplicate relays, bad
    /// direct addresses and unreadable custom lookups are dropped rather than
    /// losing the pairing or poisoning the next Iroh dial.
    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        endpointId = try container.decode(String.self, forKey: .endpointId)
        let rawRelays = (try? container.decodeIfPresent([LossyRelay].self, forKey: .relays))?.compactMap(\.url) ?? []
        relays = Self.sanitize(relays: rawRelays)
        let rawLookup = (try? container.decodeIfPresent(IrohLookup.self, forKey: .lookup)) ?? .none
        lookup = Self.sanitize(lookup: rawLookup)
        let rawAddrs = (try? container.decodeIfPresent([LossyAddr].self, forKey: .addrs))?.compactMap(\.addr) ?? []
        addrs = Self.sanitize(addrs: rawAddrs)
    }

    /// This address with malformed or duplicate relays, bad direct addresses,
    /// and non-https custom lookups removed, matching the library's rules.
    public var sanitized: IrohDaemonAddress {
        IrohDaemonAddress(
            endpointId: endpointId,
            relays: Self.sanitize(relays: relays),
            lookup: Self.sanitize(lookup: lookup),
            addrs: Self.sanitize(addrs: addrs))
    }

    /// `text` as an `https://` URL with a valid host and port, as the library
    /// requires for relays and custom lookups.
    public static func httpsURL(_ text: String) -> URL? {
        validHttps(text)?.url
    }

    /// Keeps only valid `https://` relay URLs and drops duplicates under
    /// canonical URL identity (case-insensitive host, default port `:443`,
    /// empty path as `/`, canonical IPv6 literal), preserving first-seen order.
    public static func sanitize(relays: [URL]) -> [URL] {
        var seen: Set<String> = []
        var kept: [URL] = []
        for candidate in relays {
            guard let parsed = validHttps(candidate.absoluteString), seen.insert(parsed.key).inserted else {
                continue
            }
            kept.append(parsed.url)
        }
        return kept
    }

    /// Keeps only valid `ip:port` socket addresses (IPv4 or bracketed IPv6,
    /// matching Rust's `SocketAddr::from_str`) and drops duplicates.
    public static func sanitize(addrs: [String]) -> [String] {
        var seen: Set<String> = []
        var kept: [String] = []
        for candidate in addrs where isSocketAddress(candidate) && seen.insert(candidate).inserted {
            kept.append(candidate)
        }
        return kept
    }

    /// Keeps `.custom` only when its URL is a valid `https://` URL; anything
    /// else becomes `.none` (never falling back to `.public`).
    public static func sanitize(lookup: IrohLookup) -> IrohLookup {
        switch lookup {
        case .public: .public
        case .none: .none
        case .custom(let url): httpsURL(url.absoluteString).map(IrohLookup.custom) ?? .none
        }
    }

    /// Whether `text` parses as a strict `ip:port` socket address: dotted-quad
    /// IPv4 (`192.0.2.1:7842`) or bracketed IPv6 (`[fd7a::1]:7842`) with an
    /// ASCII decimal port in `0...65535` and no leading zeros or zone ids.
    public static func isSocketAddress(_ text: String) -> Bool {
        guard !text.isEmpty, text.utf8.allSatisfy({ $0 >= 0x21 && $0 <= 0x7E }) else { return false }
        let ip: String
        let portText: Substring
        let isIPv6: Bool
        if text.hasPrefix("[") {
            guard let close = text.firstIndex(of: "]") else { return false }
            let after = text.index(after: close)
            guard after < text.endIndex, text[after] == ":" else { return false }
            ip = String(text[text.index(after: text.startIndex)..<close])
            portText = text[text.index(after: after)...]
            isIPv6 = true
        } else {
            guard let colon = text.firstIndex(of: ":"), colon == text.lastIndex(of: ":") else { return false }
            ip = String(text[..<colon])
            portText = text[text.index(after: colon)...]
            isIPv6 = false
        }
        guard !portText.isEmpty,
            portText.count == 1 || !portText.hasPrefix("0"),
            portText.utf8.allSatisfy({ $0 >= UInt8(ascii: "0") && $0 <= UInt8(ascii: "9") }),
            UInt16(portText) != nil
        else { return false }
        if isIPv6 {
            guard !ip.contains("%") else { return false }
            var addr = in6_addr()
            return ip.withCString { inet_pton(AF_INET6, $0, &addr) == 1 }
        }
        let octets = ip.split(separator: ".", omittingEmptySubsequences: false)
        guard octets.count == 4, octets.allSatisfy({ !$0.isEmpty && ($0.count == 1 || !$0.hasPrefix("0")) }) else {
            return false
        }
        var addr = in_addr()
        return ip.withCString { inet_pton(AF_INET, $0, &addr) == 1 }
    }

    private static func validHttps(_ text: String) -> (url: URL, key: String)? {
        guard !text.isEmpty, text.utf8.allSatisfy({ $0 >= 0x21 && $0 <= 0x7E }) else { return nil }
        guard let components = URLComponents(string: text),
            components.scheme?.lowercased() == "https",
            let url = components.url,
            let rawHost = components.percentEncodedHost, !rawHost.isEmpty
        else { return nil }
        if let port = components.port {
            guard (0...65535).contains(port) else { return nil }
        }
        let canonicalHost: String
        let unbracketed = rawHost.hasPrefix("[") && rawHost.hasSuffix("]") ? String(rawHost.dropFirst().dropLast()) : rawHost
        if unbracketed.contains(":") {
            guard !unbracketed.contains("%") else { return nil }
            var addr = in6_addr()
            guard unbracketed.withCString({ inet_pton(AF_INET6, $0, &addr) == 1 }) else { return nil }
            var buf = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
            guard inet_ntop(AF_INET6, &addr, &buf, socklen_t(INET6_ADDRSTRLEN)) != nil else { return nil }
            let canonical = String(decoding: buf.prefix(while: { $0 != 0 }).map(UInt8.init(bitPattern:)), as: UTF8.self)
            canonicalHost = "[\(canonical)]"
        } else {
            guard rawHost.utf8.allSatisfy({ byte in
                switch byte {
                case UInt8(ascii: "%"), UInt8(ascii: "#"), UInt8(ascii: "/"), UInt8(ascii: ":"),
                    UInt8(ascii: "<"), UInt8(ascii: ">"), UInt8(ascii: "?"), UInt8(ascii: "@"),
                    UInt8(ascii: "["), UInt8(ascii: "\\"), UInt8(ascii: "]"), UInt8(ascii: "^"),
                    UInt8(ascii: "|"):
                    false
                default:
                    true
                }
            }) else { return nil }
            canonicalHost = rawHost.lowercased()
        }
        let port = components.port == 443 ? nil : components.port
        let path = components.percentEncodedPath.isEmpty ? "/" : components.percentEncodedPath
        let user = components.percentEncodedUser ?? ""
        let password = components.percentEncodedPassword ?? ""
        let query = components.percentEncodedQuery.map { "?\($0)" } ?? ""
        let fragment = components.percentEncodedFragment.map { "#\($0)" } ?? ""
        let portPart = port.map { ":\($0)" } ?? ""
        let key = "\(user):\(password)@\(canonicalHost)\(portPart)\(path)\(query)\(fragment)"
        return (url, key)
    }
}

/// The older path's details, which an Iroh welcome carries while the
/// daemon still serves it.
public struct WssDetails: Sendable, Equatable, Codable {
    public var url: URL
    /// SHA-256 of the daemon certificate's SubjectPublicKeyInfo.
    public var pin: Data

    public init(url: URL, pin: Data) {
        self.url = url
        self.pin = pin
    }

    /// Whether it is a pinned `wss://` address: a `wss` URL with a host, and
    /// a 32-byte pin.
    public var isPinnedWss: Bool { url.scheme == "wss" && url.host != nil && pin.count == Direct.pinBytes }
}

/// The daemon admitted this phone. Its relays, lookup and direct
/// addresses are the ones the phone dials with from then on; a QR code's
/// are hints until the first welcome.
public struct IrohWelcome: Sendable, Equatable {
    public var device: String
    public var hostId: String
    public var hostName: String
    public var relays: [URL]
    public var lookup: IrohLookup
    /// `ip:port` addresses the daemon listens on now, so a direct-only
    /// computer stays reachable when its LAN or Tailscale address changes.
    public var addrs: [String]
    /// Where the computer serves `wss://` now, if it does.
    public var wss: WssDetails?
    /// Where a build of it from before Iroh would serve `wss://` after a
    /// rollback, if it provisioned that; not served now.
    public var fallback: WssDetails?

    public init(
        device: String, hostId: String, hostName: String, relays: [URL], lookup: IrohLookup, addrs: [String], wss: WssDetails?,
        fallback: WssDetails? = nil
    ) {
        self.device = device
        self.hostId = hostId
        self.hostName = hostName
        self.relays = relays
        self.lookup = lookup
        self.addrs = addrs
        self.wss = wss
        self.fallback = fallback
    }
}

public enum IrohPathKind: Sendable, Equatable {
    case direct
    case relayed
    case none
}

/// The path a session takes now: `remote` is the address it reaches
/// directly, or the relay it goes through.
public struct IrohPath: Sendable, Equatable {
    public var kind: IrohPathKind
    public var remote: String

    public init(kind: IrohPathKind, remote: String) {
        self.kind = kind
        self.remote = remote
    }
}

public enum IrohSessionEvent: Sendable {
    /// One client frame (`RelayToClient`) as JSON text.
    case frame(String)
    case pathChanged(IrohPath)
    /// The daemon's relays, lookup or direct addresses changed; relays and
    /// lookup before it switches to them.
    case settingsChanged(relays: [URL], lookup: IrohLookup, addrs: [String])
}

public enum IrohDialEvent: Sendable {
    /// The computer waits for Allow, showing these six digits. It comes
    /// again, with new digits, after a dial that reattached.
    case awaitingApproval(digits: String)
    case welcomed(session: any IrohSession, welcome: IrohWelcome)
}

public enum IrohRaceOutcome: Sendable {
    case kept
    case replaced(session: any IrohSession, welcome: IrohWelcome)
}

/// What a phone pairing for the first time adds to its hello.
public struct IrohClaim: Sendable, Equatable, CustomStringConvertible {
    public var code: String
    public var name: String

    public init(code: String, name: String) {
        self.code = code
        self.name = name
    }

    /// Leaves the code out, so logging a claim never spends it for someone else.
    public var description: String { "IrohClaim(name: \(name))" }
}

extension IrohClaim: CustomDebugStringConvertible, CustomReflectable {
    public var debugDescription: String { description }
    public var customMirror: Mirror { Mirror(self, children: ["name": name], displayStyle: .struct) }
}

/// What the daemon's devices list shows for this phone, sent with every hello.
public struct PhoneDeviceInfo: Sendable, Equatable {
    /// `"ios"`.
    public var platform: String
    /// Such as "iPhone 17 Pro".
    public var model: String
    /// Such as "iOS 27.1".
    public var os: String
    /// Such as "1.4 (812)".
    public var appVersion: String

    public init(platform: String, model: String, os: String, appVersion: String) {
        self.platform = platform
        self.model = model
        self.os = os
        self.appVersion = appVersion
    }
}

/// How a call into the library failed. No reason holds a code, key,
/// exporter value or signature.
public enum PhoneCoreError: Error, Equatable, LocalizedError {
    /// The daemon closed the connection, at the hello or later: a close code
    /// and its reason token, as `DirectRefusal` words them.
    case closed(code: Int, reason: String)
    /// No path reached the daemon, or the connection went silent past QUIC's
    /// idle timeout.
    case unreachable(String)
    case cancelled
    /// A frame or a version this app does not understand.
    case protocolError(String)
    /// The device key could not sign.
    case signer(String)
    case invalidInput(String)

    public var errorDescription: String? {
        switch self {
        case .closed(let code, let reason): DirectRefusal(code: code, reason: reason).errorDescription
        case .unreachable(let reason): "Can’t reach River Pilot: \(reason)"
        case .cancelled: "Cancelled"
        case .protocolError(let reason): reason
        case .signer(let reason): "This phone’s key could not sign: \(reason)"
        case .invalidInput(let reason): reason
        }
    }

    /// The error the rest of the app handles: a close is a `DirectRefusal`,
    /// as on the older path, and a cancellation a `CancellationError`.
    public static func lifted(_ error: any Error) -> any Error {
        switch error as? PhoneCoreError {
        case .closed(let code, let reason): DirectRefusal(code: code, reason: reason)
        case .cancelled: CancellationError()
        default: error
        }
    }
}

/// One admitted connection to the daemon.
public protocol IrohSession: AnyObject, Sendable {
    func recv() async throws -> IrohSessionEvent
    func send(_ text: String) async throws
    /// The `river-pilot/phone/1` ping: returns once the daemon answered.
    func ping() async throws
    var path: IrohPath { get }
    /// Whether the connection has ended, by either side, read without
    /// waiting or reading (the library's `is_closed`).
    var hasEnded: Bool { get }
    /// Seals the session so no new frames are read from the network while letting `recv()` drain
    /// frames already accepted into the inbox.
    func seal()
    /// Ends the session; pending and later calls end with `closed` or
    /// `cancelled`. (`shutdown`, not `close`, so Kotlin's `AutoCloseable`
    /// keeps its own.)
    func shutdown()
}

public extension IrohSession {
    func seal() { shutdown() }
}

/// One dial to the daemon, from the hello to its welcome.
public protocol IrohDial: AnyObject, Sendable {
    func next() async throws -> IrohDialEvent
    /// Ends the dial: nothing more is signed or sent for it.
    func cancel()
}

/// Coming back to the front: a ping on the old session raced against a
/// fresh dial on the same endpoint.
public protocol IrohRace: AnyObject, Sendable {
    func outcome() async throws -> IrohRaceOutcome
    func cancel()
}

/// What the endpoint can say about itself for a support request: no
/// secret, only public ids, a relay and the last error.
public struct IrohDiagnostics: Sendable, Equatable {
    /// This phone's transport id, the public half of its transport key.
    public var transportId: String
    public var homeRelay: String?
    public var lastError: String?

    public init(transportId: String, homeRelay: String?, lastError: String?) {
        self.transportId = transportId
        self.homeRelay = homeRelay
        self.lastError = lastError
    }
}

/// The phone's endpoint, one per transport key.
public protocol IrohClient: AnyObject, Sendable {
    var transportId: String { get }
    func diagnostics() -> IrohDiagnostics
    func connect(_ daemon: IrohDaemonAddress, claim: IrohClaim?) -> any IrohDial
    func resume(_ session: any IrohSession, daemon: IrohDaemonAddress) -> any IrohRace
    /// The phone's network changed; never blocks, from any thread.
    func networkChange()
    /// Ends every dial, race and session of this endpoint.
    func shutdown()
}

/// A `river-pilot://pair?v=2…` link: the daemon's endpoint, with relay and address
/// hints for the first dial, and the one-time code.
public struct IrohPairingLink: Sendable, Equatable {
    public var daemon: IrohDaemonAddress
    public var code: String
    public var host: String
    public var name: String

    public init(daemon: IrohDaemonAddress, code: String, host: String, name: String) {
        self.daemon = daemon
        self.code = code
        self.host = host
        self.name = name
    }
}

/// A pairing link of either version: `v1` names a `wss://` address and its
/// pin, `v2` an Iroh endpoint. Both are taken until the cleanup.
public enum AnyPairingLink: Sendable, Equatable {
    case v1(PairingLink)
    case v2(IrohPairingLink)

    /// Strips Unicode control (`Cc`), format (`Cf`, including bidi overrides
    /// and isolates), and line/paragraph separator (`Zl`, `Zp`) scalars from
    /// untrusted link text before displaying it in a prompt.
    public static func sanitizedPromptName(_ text: String) -> String {
        String(
            text.unicodeScalars.filter { scalar in
                switch scalar.properties.generalCategory {
                case .control, .format, .lineSeparator, .paragraphSeparator:
                    false
                default:
                    true
                }
            }
        ).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// The link's computer name sanitized for display, empty if nothing
    /// readable remains.
    public var promptName: String {
        Self.sanitizedPromptName(name)
    }

    /// Title for the external `river-pilot://pair` confirmation prompt.
    public var confirmationTitle: String {
        let safe = promptName
        return "Pair with \(safe.isEmpty ? "this River Pilot" : safe)?"
    }

    /// The River Pilot's name, for "Connecting to …".
    public var displayName: String {
        let safe = promptName
        switch self {
        case .v1(let link): return safe.isEmpty ? link.url.host() ?? "River Pilot" : safe
        case .v2: return safe.isEmpty ? "River Pilot" : safe
        }
    }

    /// The name the link gives its River Pilot, which may be empty.
    public var name: String {
        switch self {
        case .v1(let link): link.name
        case .v2(let link): link.name
        }
    }

    /// Where the phone would connect, for the user to confirm a link another
    /// app opened: the address, or the start of the endpoint id the
    /// handshake will hold the computer to.
    public var destination: String {
        switch self {
        case .v1(let link):
            "\(link.url.host() ?? "it")\(link.url.port.map { ":\($0)" } ?? "")"
        case .v2(let link):
            "the computer whose id starts \(link.daemon.endpointId.prefix(10))"
        }
    }

    public var code: String {
        switch self {
        case .v1(let link): link.code
        case .v2(let link): link.code
        }
    }
}

/// The library's entry points the app uses besides a client, as values a
/// test replaces.
public struct PhoneCore: Sendable {
    public var parseLink: @Sendable (String) throws -> AnyPairingLink
    /// 32 bytes from the system's random source: a new transport key.
    public var newTransportSecret: @Sendable () -> Data
    /// The endpoint for `transportSecret`, whose hellos `key` signs.
    public var makeClient: @Sendable (_ transportSecret: Data, _ key: any DeviceKey, _ device: PhoneDeviceInfo) throws -> any IrohClient

    public init(
        parseLink: @escaping @Sendable (String) throws -> AnyPairingLink,
        newTransportSecret: @escaping @Sendable () -> Data,
        makeClient: @escaping @Sendable (Data, any DeviceKey, PhoneDeviceInfo) throws -> any IrohClient
    ) {
        self.parseLink = parseLink
        self.newTransportSecret = newTransportSecret
        self.makeClient = makeClient
    }
}

// A link's description, debug description and mirror leave its code out,
// so printing, logging or dumping one never spends the code for someone
// else.

extension IrohPairingLink: CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    public var description: String { "IrohPairingLink(daemon: \(daemon), host: \(host), name: \(name))" }
    public var debugDescription: String { description }
    public var customMirror: Mirror {
        Mirror(self, children: ["daemon": daemon, "host": host, "name": name], displayStyle: .struct)
    }
}

extension AnyPairingLink: CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    public var description: String {
        switch self {
        case .v1(let link): "v1(\(link))"
        case .v2(let link): "v2(\(link))"
        }
    }
    public var debugDescription: String { description }
    public var customMirror: Mirror {
        switch self {
        case .v1(let link): Mirror(self, children: ["v1": link], displayStyle: .enum)
        case .v2(let link): Mirror(self, children: ["v2": link], displayStyle: .enum)
        }
    }
}
