@_exported import RiverPilotSync
import Foundation

// `river-pilot-mobile-ffi`'s phone client, as the generated binding offers it,
// mapped onto the types the app is written against (`PhoneCore.swift`).
// Every type here only translates: what a dial, session or race does is
// the library's. Two names collide with RiverPilotKit's own (`PairingLink`,
// `PairingClaim`), so the library's are written `RiverPilotSync.…`.

extension PhoneCore {
    /// The library's phone client: pairing links of both versions, and the
    /// Iroh endpoint.
    public static let live = PhoneCore(
        parseLink: { try MobileCore.parseLink($0) },
        newTransportSecret: { RiverPilotSync.newTransportSecret() },
        makeClient: { secret, key, device in try MobileClient(secret: secret, key: key, device: device) })
}

enum MobileCore {
    /// Reads a pairing link of either version with the library's reader.
    /// A version 1 link's address is one the library checked: `wss://`,
    /// with a host and the path `/client`.
    static func parseLink(_ text: String) throws -> AnyPairingLink {
        // The library refuses this too; the app's words say what to do.
        guard text.trimmingCharacters(in: .whitespacesAndNewlines).lowercased().hasPrefix(RiverPilotKit.PairingLink.prefix)
        else { throw PairingLinkProblem.notALink }
        let link: RiverPilotSync.PairingLink
        do {
            link = try parsePairingLink(text: text)
        } catch RiverPilotSync.PhoneError.InvalidInput(let reason) {
            throw PairingLinkProblem.refused(reason)
        } catch {
            throw mapped(error)
        }
        switch link {
        case .v1(let url, let pin, let code, let host, let name):
            guard let address = URL(string: url) else { throw PairingLinkProblem.refused("the link's address does not read") }
            return .v1(RiverPilotKit.PairingLink(url: address, pin: pin, code: code, host: host, name: name))
        case .v2(let daemon, let code, let host, let name):
            return .v2(IrohPairingLink(daemon: IrohDaemonAddress(daemon), code: code, host: host, name: name))
        }
    }

    /// Whether the library would dial `daemon`: the check it makes of every
    /// address before a first dial (`DaemonAddress::check`): an endpoint id
    /// that is a key, https relays named once each, a lookup it reads, and
    /// `ip:port` addresses. It is asked through the library's reader of a
    /// version 2 link, which makes that check, so the rules are the
    /// library's own. An offer that fails it is one this app cannot read.
    static func dialable(_ daemon: IrohDaemonAddress) -> Bool {
        var fields = ["v=2", "node=\(escaped(daemon.endpointId))"]
        fields += daemon.relays.map { "relay=\(escaped($0.absoluteString))" }
        switch daemon.lookup {
        case .public: fields.append("lookup=public")
        case .none: break
        case .custom(let url): fields.append("lookup=\(escaped(url.absoluteString))")
        }
        fields += daemon.addrs.map { "addr=\(escaped($0))" }
        fields += ["code=c", "host=h", "name=n"]
        guard case .v2? = try? parsePairingLink(text: RiverPilotKit.PairingLink.prefix + fields.joined(separator: "&")) else {
            return false
        }
        return true
    }

    /// `text` with every byte but the unreserved ones escaped.
    private static func escaped(_ text: String) -> String {
        text.addingPercentEncoding(withAllowedCharacters: unreserved) ?? ""
    }

    private static let unreserved = CharacterSet(
        charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~")

    /// The library's error as the app's. Anything else the binding throws
    /// (a broken call into the library) reads as a protocol error.
    static func mapped(_ error: any Error) -> PhoneCoreError {
        switch error {
        case RiverPilotSync.PhoneError.Closed(let code, let reason): .closed(code: Int(code), reason: reason)
        case RiverPilotSync.PhoneError.Unreachable(let reason): .unreachable(reason)
        case RiverPilotSync.PhoneError.Cancelled: .cancelled
        case RiverPilotSync.PhoneError.Protocol(let reason): .protocolError(reason)
        case RiverPilotSync.PhoneError.Signer(let reason): .signer(reason)
        case RiverPilotSync.PhoneError.InvalidInput(let reason): .invalidInput(reason)
        default: .protocolError(String(describing: error))
        }
    }
}

/// Why a pairing link was refused. No case holds the link's code.
public enum PairingLinkProblem: Error, LocalizedError, Equatable {
    /// Not a `river-pilot://pair?` link at all.
    case notALink
    /// The library's reader refused it, for `reason`.
    case refused(String)
    /// A version 2 link where only version 1 is taken.
    case notVersion1

    public var errorDescription: String? {
        switch self {
        case .notALink: "That isn’t a River Pilot pairing link. Scan the code in River Pilot’s Settings → Phones."
        case .refused(let reason):
            Self.saying(reason)
        case .notVersion1: "This pairing link is for a newer River Pilot."
        }
    }

    /// The library's reason as a sentence, and what to do about it: a new
    /// code, unless the reason already says what to do (a link from a newer
    /// River Pilot asks for the app to be updated).
    private static func saying(_ reason: String) -> String {
        let sentence = reason.first.map { $0.uppercased() + reason.dropFirst() + "." } ?? "The pairing link can’t be read."
        if reason.contains("update the River Pilot app") { return sentence }
        return sentence + " Make a new code in River Pilot’s Settings → Phones."
    }
}

// MARK: - Records

extension IrohLookup {
    init(_ lookup: RiverPilotSync.Lookup) {
        switch lookup {
        case .public: self = .public
        case .none: self = .none
        // A lookup that does not read as an https URL is not used: the
        // phone then dials with its relays and addresses alone, and never
        // falls back to the public lookup.
        case .custom(let url): self = IrohDaemonAddress.httpsURL(url).map(IrohLookup.custom) ?? IrohLookup.none
        }
    }

    var library: RiverPilotSync.Lookup {
        switch self {
        case .public: .public
        case .none: .none
        case .custom(let url): .custom(url: url.absoluteString)
        }
    }
}

/// Relays as the library gives them: non-https entries and duplicates are
/// dropped so a welcome or settings update can never poison a saved pairing.
private func relayURLs(_ relays: [String]) -> [URL] {
    IrohDaemonAddress.sanitize(relays: relays.compactMap(IrohDaemonAddress.httpsURL))
}

/// Direct addresses as the library gives them: malformed entries and
/// duplicates are dropped so a welcome or settings update can never cause the
/// next dial to fail `DaemonAddress::check`.
private func socketAddrs(_ addrs: [String]) -> [String] {
    IrohDaemonAddress.sanitize(addrs: addrs)
}

extension IrohDaemonAddress {
    init(_ daemon: RiverPilotSync.DaemonAddress) {
        self.init(
            endpointId: daemon.endpointId, relays: relayURLs(daemon.relays), lookup: IrohLookup(daemon.lookup),
            addrs: socketAddrs(daemon.addrs))
    }

    var library: RiverPilotSync.DaemonAddress {
        RiverPilotSync.DaemonAddress(
            endpointId: endpointId, relays: relays.map(\.absoluteString), lookup: lookup.library, addrs: addrs)
    }
}

extension IrohWelcome {
    init(_ welcome: RiverPilotSync.Welcome) {
        self.init(
            device: welcome.device, hostId: welcome.hostId, hostName: welcome.hostName,
            relays: relayURLs(welcome.relays), lookup: IrohLookup(welcome.lookup), addrs: socketAddrs(welcome.addrs),
            wss: welcome.wss.flatMap(WssDetails.init), fallback: welcome.fallback.flatMap(WssDetails.init))
    }
}

extension WssDetails {
    /// `nil` unless the address reads as a `wss://` URL and the pin is a
    /// SHA-256, so a rollback never dials what it could not pin.
    init?(_ wss: RiverPilotSync.WssAddress) {
        guard let url = URL(string: wss.url), url.scheme == "wss", url.host != nil, wss.pin.count == Direct.pinBytes
        else { return nil }
        self.init(url: url, pin: wss.pin)
    }
}

extension IrohPath {
    init(_ path: RiverPilotSync.PathInfo) {
        let kind: IrohPathKind =
            switch path.kind {
            case .direct: .direct
            case .relayed: .relayed
            case .none: .none
            }
        self.init(kind: kind, remote: path.remote)
    }
}

extension IrohSessionEvent {
    init(_ event: RiverPilotSync.SessionEvent) {
        switch event {
        case .frame(let text): self = .frame(text)
        case .pathChanged(let path): self = .pathChanged(IrohPath(path))
        case .settingsChanged(let relays, let lookup, let addrs):
            self = .settingsChanged(relays: relayURLs(relays), lookup: IrohLookup(lookup), addrs: socketAddrs(addrs))
        }
    }
}

// MARK: - Records that hold a code

// The generated records describe every field, the pairing code included;
// these say everything but the code, so printing, logging or dumping one
// never spends it for someone else.

extension RiverPilotSync.PairingClaim: @retroactive CustomStringConvertible, @retroactive CustomDebugStringConvertible,
    @retroactive CustomReflectable
{
    public var description: String { "PairingClaim(name: \(name))" }
    public var debugDescription: String { description }
    public var customMirror: Mirror { Mirror(self, children: ["name": name], displayStyle: .struct) }
}

extension RiverPilotSync.PairingLink: @retroactive CustomStringConvertible, @retroactive CustomDebugStringConvertible,
    @retroactive CustomReflectable
{
    public var description: String {
        switch self {
        case .v1(let url, _, _, let host, let name): "PairingLink.v1(url: \(url), host: \(host), name: \(name))"
        case .v2(let daemon, _, let host, let name): "PairingLink.v2(daemon: \(daemon), host: \(host), name: \(name))"
        }
    }
    public var debugDescription: String { description }
    public var customMirror: Mirror {
        switch self {
        case .v1(let url, _, _, let host, let name):
            Mirror(self, children: ["url": url, "host": host, "name": name], displayStyle: .enum)
        case .v2(let daemon, _, let host, let name):
            Mirror(self, children: ["daemon": daemon, "host": host, "name": name], displayStyle: .enum)
        }
    }
}

// MARK: - The device key

/// The device key as the library asks it, once per hello, on one of the
/// library's threads.
final class MobileSigner: DeviceSigner {
    private let key: any DeviceKey

    init(_ key: any DeviceKey) {
        self.key = key
    }

    func publicKey() throws -> Data {
        key.publicKey
    }

    func sign(message: Data) throws -> Data {
        do {
            return try key.sign(message)
        } catch {
            // The error's type names what failed; it holds no key material.
            throw SignerError.Failed(reason: String(describing: type(of: error)))
        }
    }
}

// MARK: - Objects

/// The phone's endpoint for one transport key.
final class MobileClient: IrohClient {
    private let client: PhoneClient

    init(secret: Data, key: any DeviceKey, device: PhoneDeviceInfo) throws {
        do {
            client = try PhoneClient(
                transportSecret: secret, signer: MobileSigner(key),
                device: DeviceInfo(
                    platform: device.platform == "android" ? .android : .ios, model: device.model, os: device.os,
                    appVersion: device.appVersion),
                // Port mapping on, as on Android. SECURITY.md says what a
                // device still has to confirm about its UPnP discovery.
                config: EndpointConfig(portMapping: true))
        } catch {
            throw MobileCore.mapped(error)
        }
    }

    var transportId: String { client.transportId() }

    func diagnostics() -> IrohDiagnostics {
        let diagnostics = client.diagnostics()
        return IrohDiagnostics(
            transportId: diagnostics.transportId, homeRelay: diagnostics.homeRelay, lastError: diagnostics.lastError)
    }

    func connect(_ daemon: IrohDaemonAddress, claim: IrohClaim?) -> any IrohDial {
        MobileDial(
            client.connect(
                daemon: daemon.library, claim: claim.map { RiverPilotSync.PairingClaim(code: $0.code, name: $0.name) }))
    }

    func resume(_ session: any IrohSession, daemon: IrohDaemonAddress) -> any IrohRace {
        guard let session = session as? MobileSession else {
            // Only this binding's sessions reach here; another is a bug,
            // which the race reports instead of the app stopping.
            return RefusedRace()
        }
        return MobileRace(client.resume(session: session.session, daemon: daemon.library))
    }

    func networkChange() { client.networkChange() }

    func shutdown() { client.shutdown() }
}

final class MobileDial: IrohDial {
    private let dial: Dial

    init(_ dial: Dial) {
        self.dial = dial
    }

    func next() async throws -> IrohDialEvent {
        let event: DialEvent
        do {
            event = try await dial.next()
        } catch {
            throw MobileCore.mapped(error)
        }
        switch event {
        case .awaitingApproval(let digits): return .awaitingApproval(digits: digits)
        case .welcomed(let session, let welcome):
            return .welcomed(session: MobileSession(session), welcome: IrohWelcome(welcome))
        }
    }

    func cancel() { dial.cancel() }
}

final class MobileSession: IrohSession {
    let session: Session

    init(_ session: Session) {
        self.session = session
    }

    func recv() async throws -> IrohSessionEvent {
        do {
            return IrohSessionEvent(try await session.recv())
        } catch {
            throw MobileCore.mapped(error)
        }
    }

    func send(_ text: String) async throws {
        do {
            try await session.send(text: text)
        } catch {
            throw MobileCore.mapped(error)
        }
    }

    func ping() async throws {
        do {
            try await session.ping()
        } catch {
            throw MobileCore.mapped(error)
        }
    }

    var path: IrohPath { IrohPath(session.path()) }

    var hasEnded: Bool { session.isClosed() }

    func seal() { session.seal() }

    func shutdown() { session.shutdown() }
}

final class MobileRace: IrohRace {
    private let race: Race

    init(_ race: Race) {
        self.race = race
    }

    func outcome() async throws -> IrohRaceOutcome {
        let outcome: RaceOutcome
        do {
            outcome = try await race.outcome()
        } catch {
            throw MobileCore.mapped(error)
        }
        switch outcome {
        case .kept: return .kept
        case .replaced(let session, let welcome):
            return .replaced(session: MobileSession(session), welcome: IrohWelcome(welcome))
        }
    }

    func cancel() { race.cancel() }
}

/// A race asked for a session this binding did not make.
final class RefusedRace: IrohRace {
    func outcome() async throws -> IrohRaceOutcome {
        throw PhoneCoreError.invalidInput("That session is not this endpoint’s.")
    }

    func cancel() {}
}
