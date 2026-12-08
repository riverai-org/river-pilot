import Foundation

/// A session on the Iroh path, as `RelayClient` reads it. The path it
/// starts on, once it is served, then path and settings changes, go to
/// `events`; a close the daemon sends later (the phone removed, phones
/// turned off) reads as the refusal it is, reported once to `refused`, as
/// on the older path.
final class IrohConnection: RiverPilotConnection, @unchecked Sendable {
    let session: any IrohSession
    private let events: @Sendable (IrohSessionEvent) -> Void
    private let refused: @Sendable (DirectRefusal) -> Void
    private let lock = NSLock()
    private var reported = false
    private var served = false

    init(
        _ session: any IrohSession, events: @escaping @Sendable (IrohSessionEvent) -> Void,
        refused: @escaping @Sendable (DirectRefusal) -> Void
    ) {
        self.session = session
        self.events = events
        self.refused = refused
    }

    var liveness: Liveness { .transport }

    var hasEnded: Bool { session.hasEnded }

    func send(_ text: String) async throws {
        do {
            try await session.send(text)
        } catch {
            throw lift(error)
        }
    }

    func receive() async throws -> String {
        // The library tells only changes: the path it starts on is read once
        // it is served, which a connection waiting to be adopted never is.
        let first = lock.withLock {
            defer { served = true }
            return !served
        }
        if first {
            let path = session.path
            if path.kind != .none { events(.pathChanged(path)) }
        }
        while true {
            let event: IrohSessionEvent
            do {
                event = try await withTaskCancellationHandler {
                    try await session.recv()
                } onCancel: { [session] in
                    session.shutdown()
                }
            } catch {
                throw lift(error)
            }
            switch event {
            case .frame(let text): return text
            case .pathChanged, .settingsChanged: events(event)
            }
        }
    }

    func ping() async throws {
        do {
            try await withTaskCancellationHandler {
                try await session.ping()
            } onCancel: { [session] in
                session.shutdown()
            }
        } catch {
            throw lift(error)
        }
    }

    func seal() { session.seal() }

    func close() { session.shutdown() }

    private func lift(_ error: any Error) -> any Error {
        let lifted = PhoneCoreError.lifted(error)
        if let refusal = lifted as? DirectRefusal, refusal.stopsRetrying {
            let first = lock.withLock {
                defer { reported = true }
                return !reported
            }
            if first { refused(refusal) }
        }
        return lifted
    }
}

/// An Iroh welcome for another computer or another device than the
/// pairing's. Its session is closed, and nothing dials Iroh again before
/// the next network change, coming to the front or launch: a dial that
/// cannot succeed never loops.
public struct IrohWelcomeMismatch: Error, LocalizedError, Equatable {
    public init() {}

    public var errorDescription: String? {
        "River Pilot answered for another computer or another phone. It is tried again when the network changes."
    }
}

/// Dials the paired daemon over Iroh with this phone's key alone, so that
/// `RelayClient` gets a connection that carries the client frames. Its
/// dials and connections are bounded by QUIC's idle timeout (confirmed by
/// the maintainer, 2026-11-28), never by a deadline of the app's; coming
/// back to the front resumes a connection through the library's race.
public final class IrohConnector: RiverPilotConnector {
    private let client: any IrohClient
    private let daemon: @Sendable () -> IrohDaemonAddress
    private let accepts: @Sendable (IrohWelcome) -> Bool
    private let welcomed: @Sendable (IrohWelcome) -> Void
    private let refused: @Sendable (DirectRefusal) -> Void
    private let events: @Sendable (IrohSessionEvent) -> Void

    /// `daemon` is asked on each dial: the daemon's latest relays and
    /// lookup. A welcome `accepts` turns down (another computer or device
    /// than the pairing's) closes its session and ends the dial with
    /// `IrohWelcomeMismatch`. `welcomed` and `refused` say how each dial
    /// ended; `events` hears each connection's path and settings changes.
    public init(
        client: any IrohClient,
        daemon: @escaping @Sendable () -> IrohDaemonAddress,
        accepts: @escaping @Sendable (IrohWelcome) -> Bool = { _ in true },
        welcomed: @escaping @Sendable (IrohWelcome) -> Void = { _ in },
        refused: @escaping @Sendable (DirectRefusal) -> Void = { _ in },
        events: @escaping @Sendable (IrohSessionEvent) -> Void = { _ in }
    ) {
        self.client = client
        self.daemon = daemon
        self.accepts = accepts
        self.welcomed = welcomed
        self.refused = refused
        self.events = events
    }

    public var liveness: Liveness { .transport }

    public func connect() async throws -> any RiverPilotConnection {
        try await dial().connection
    }

    /// One dial with the key alone, and the welcome it got: the move from
    /// `wss://` checks it names the paired computer and device.
    public func dial() async throws -> (connection: any RiverPilotConnection, welcome: IrohWelcome) {
        let dial = client.connect(daemon(), claim: nil)
        do {
            let event = try await withTaskCancellationHandler {
                try await dial.next()
            } onCancel: {
                dial.cancel()
            }
            switch event {
            case .awaitingApproval:
                dial.cancel()
                throw PhoneCoreError.protocolError("River Pilot asked to approve this phone again; pair it again.")
            case .welcomed(let session, let welcome):
                guard accepts(welcome) else {
                    session.shutdown()
                    throw IrohWelcomeMismatch()
                }
                welcomed(welcome)
                return (connection(session), welcome)
            }
        } catch {
            throw report(error)
        }
    }

    public func resume(_ connection: any RiverPilotConnection) async throws -> (any RiverPilotConnection)? {
        guard let iroh = connection as? IrohConnection else {
            try await connection.ping()
            return nil
        }
        let race = client.resume(iroh.session, daemon: daemon())
        do {
            let outcome = try await withTaskCancellationHandler {
                try await race.outcome()
            } onCancel: {
                race.cancel()
            }
            switch outcome {
            case .kept:
                return nil
            case .replaced(let session, let welcome):
                guard accepts(welcome) else {
                    session.shutdown()
                    throw IrohWelcomeMismatch()
                }
                welcomed(welcome)
                return self.connection(session)
            }
        } catch {
            throw report(error)
        }
    }

    private func connection(_ session: any IrohSession) -> IrohConnection {
        IrohConnection(session, events: events, refused: refused)
    }

    private func report(_ error: any Error) -> any Error {
        let lifted = PhoneCoreError.lifted(error)
        if let refusal = lifted as? DirectRefusal { refused(refusal) }
        return lifted
    }
}
