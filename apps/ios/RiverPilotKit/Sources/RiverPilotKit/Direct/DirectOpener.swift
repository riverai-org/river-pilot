import Foundation

/// Why a daemon would not admit this phone, or ended its connection: the
/// close it sent, on either path.
public struct DirectRefusal: Error, LocalizedError, Equatable, Sendable {
    public let code: Int
    /// A token the phone words itself (`Direct.Reason`), or the sentence of
    /// a River Pilot from before tokens.
    public let reason: String

    public init(code: Int, reason: String) {
        self.code = code
        self.reason = reason
    }

    /// Retrying cannot help: the phone was removed, phones were turned off
    /// on the desktop, the computer refused it, or the River Pilot's certificate
    /// is not the pinned one. Connecting again waits for the user.
    public var stopsRetrying: Bool {
        code == Direct.closeNotPaired || code == Direct.closeOff || code == Direct.closeDenied
            || code == Direct.certificateChanged
    }

    /// The River Pilot is restarting or updating: the phone redials at once.
    public var isRestart: Bool { code == Direct.closeRestarting }

    /// Whether `reason` is a token rather than an older River Pilot's sentence.
    private var reasonIsToken: Bool {
        !reason.isEmpty && reason.allSatisfy { $0.isASCII && ($0.isLowercase || $0 == "-" || $0 == "_") }
    }

    public var errorDescription: String? {
        switch (code, reason) {
        case (Direct.closeNotPaired, Direct.Reason.reset):
            return "This River Pilot reset its connection key. Pair again."
        case (Direct.closeNotPaired, Direct.Reason.notPaired):
            return "This phone isn’t paired with this River Pilot. Pair it again."
        case (Direct.closeCodeRefused, Direct.Reason.expired):
            return "This code expired; make a new one in River Pilot’s Settings → Phones."
        case (Direct.closeCodeRefused, Direct.Reason.used):
            return "This code was already used; make a new one in River Pilot’s Settings → Phones."
        case (Direct.closeDenied, Direct.Reason.denied):
            return "Refused on the computer."
        case (Direct.closeDenied, Direct.Reason.leaked):
            return "Someone else used this code; make a new one."
        default:
            break
        }
        // A token this app does not know shows the code's own words.
        if !reason.isEmpty && !reasonIsToken { return reason }
        switch code {
        case Direct.closeNotPaired: return "This phone isn’t paired with this River Pilot. Pair it again."
        case Direct.closeCodeRefused: return "The pairing code expired or was already used. Make a new one in River Pilot’s Settings → Phones."
        case Direct.closeOff: return "Phones were turned off on this River Pilot."
        case Direct.closeDenied: return "The computer refused this phone."
        case Direct.closeRestarting: return "River Pilot is restarting or updating."
        case Direct.certificateChanged:
            return "This isn’t the River Pilot this phone paired with: its certificate changed. If phone access was reset on the computer, pair again."
        default: return "River Pilot closed the connection (\(code))."
        }
    }
}

/// A WebSocket that ended with a close frame, as the transport reports it.
public struct WebSocketClosed: Error, Equatable, Sendable {
    public let code: Int
    public let reason: String

    public init(code: Int, reason: String) {
        self.code = code
        self.reason = reason
    }
}

/// The handshake on a socket that just opened: the daemon's challenge, this
/// phone's hello, and the daemon's welcome or refusal.
public enum DirectHandshake {
    public struct Welcome: Equatable, Sendable {
        public let device: String
        public let host: HostInfo
        /// What the welcome says about the daemon's Iroh endpoint.
        public let iroh: IrohOffer

        public init(device: String, host: HostInfo, iroh: IrohOffer = .absent) {
            self.device = device
            self.host = host
            self.iroh = iroh
        }
    }

    /// Cancelling the task closes the socket: nothing is signed or sent after it.
    public static func run(
        on connection: any WebSocketConnection, key: any DeviceKey, pin: Data, claim: PairingClaim?
    ) async throws -> Welcome {
        try await withTaskCancellationHandler {
            try await exchange(on: connection, key: key, pin: pin, claim: claim)
        } onCancel: {
            connection.close()
        }
    }

    private static func exchange(
        on connection: any WebSocketConnection, key: any DeviceKey, pin: Data, claim: PairingClaim?
    ) async throws -> Welcome {
        do {
            let challenge = try JSONCoding.decoder.decode(DaemonFrame.self, from: Data(try await connection.receive().utf8))
            guard case .challenge(let version, let nonce) = challenge else {
                throw DirectRefusal(code: Direct.closeBadHello, reason: "River Pilot sent no challenge.")
            }
            guard version == Direct.protocolVersion else {
                throw DirectRefusal(
                    code: Direct.closeBadHello,
                    reason: "This River Pilot speaks phone protocol \(version), and this app \(Direct.protocolVersion). Update the older one.")
            }
            try Task.checkCancellation()
            let hello = Hello(
                publicKey: key.publicKey,
                signature: try key.sign(Direct.signedMessage(nonce: nonce, pin: pin)),
                pairing: claim)
            try await connection.send(String(decoding: try JSONCoding.encoder.encode(hello), as: UTF8.self))
            let answer = try JSONCoding.decoder.decode(DaemonFrame.self, from: Data(try await connection.receive().utf8))
            guard case .welcome(let device, let host, let iroh) = answer else {
                throw DirectRefusal(code: Direct.closeBadHello, reason: "River Pilot answered the hello with another challenge.")
            }
            try Task.checkCancellation()
            return Welcome(device: device, host: host, iroh: iroh)
        } catch let closed as WebSocketClosed {
            throw DirectRefusal(code: closed.code, reason: closed.reason)
        }
    }
}

/// Opens a socket to a paired River Pilot at `url` and admits this phone on it,
/// so that `RelayClient` gets a connection that carries the client frames:
/// the `wss://` path.
public final class DirectOpener: RiverPilotConnector {
    public let url: URL
    private let transport: any WebSocketOpener
    private let key: any DeviceKey
    private let pin: Data
    private let claim: @Sendable () -> PairingClaim?
    private let welcomed: @Sendable (DirectHandshake.Welcome) -> Void
    private let refused: @Sendable (DirectRefusal) -> Void

    /// Refuses any URL but `wss://`. `claim` is asked on each connect: a
    /// pairing code the phone still has to spend. `welcomed` and `refused`
    /// say how each handshake ended.
    public init(
        url: URL,
        transport: any WebSocketOpener,
        key: any DeviceKey,
        pin: Data,
        claim: @escaping @Sendable () -> PairingClaim? = { nil },
        welcomed: @escaping @Sendable (DirectHandshake.Welcome) -> Void = { _ in },
        refused: @escaping @Sendable (DirectRefusal) -> Void = { _ in }
    ) throws {
        guard url.scheme == "wss" else { throw RelayError.insecureURL(url) }
        self.url = url
        self.transport = transport
        self.key = key
        self.pin = pin
        self.claim = claim
        self.welcomed = welcomed
        self.refused = refused
    }

    public func connect() async throws -> any RiverPilotConnection {
        // No Origin: the daemon refuses a request with one, which only a web page sends.
        let request = URLRequest(url: url)
        let connection: any WebSocketConnection
        do {
            connection = try await transport.open(request)
        } catch RelayError.certificateRejected {
            let refusal = DirectRefusal(code: Direct.certificateChanged, reason: "")
            refused(refusal)
            throw refusal
        }
        do {
            let welcome = try await DirectHandshake.run(on: connection, key: key, pin: pin, claim: claim())
            welcomed(welcome)
            return DirectConnection(connection, refused: refused)
        } catch {
            connection.close()
            if let refusal = error as? DirectRefusal { refused(refusal) }
            throw error
        }
    }
}

/// An admitted socket: a close the River Pilot sends later (the phone removed,
/// phones turned off) reads as the refusal it is, as it would at the hello.
final class DirectConnection: RiverPilotConnection, @unchecked Sendable {
    private let connection: any WebSocketConnection
    private let refused: @Sendable (DirectRefusal) -> Void
    private let lock = NSLock()
    /// A ping and a receive can both see the one close; it is reported once.
    private var reported = false

    init(_ connection: any WebSocketConnection, refused: @escaping @Sendable (DirectRefusal) -> Void) {
        self.connection = connection
        self.refused = refused
    }

    func send(_ text: String) async throws { try await connection.send(text) }

    func receive() async throws -> String {
        do {
            return try await connection.receive()
        } catch let closed as WebSocketClosed {
            throw refusal(closed)
        }
    }

    func ping() async throws {
        do {
            try await connection.ping()
        } catch let closed as WebSocketClosed {
            throw refusal(closed)
        }
    }

    func close() { connection.close() }

    private func refusal(_ closed: WebSocketClosed) -> DirectRefusal {
        let refusal = DirectRefusal(code: closed.code, reason: closed.reason)
        let first = lock.withLock {
            defer { reported = true }
            return !reported
        }
        if refusal.stopsRetrying && first { refused(refusal) }
        return refusal
    }
}
