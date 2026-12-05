import RiverPilotKit
import Foundation

// In-memory stand-ins for `river-pilot-mobile-ffi`'s phone client, as the
// generated binding's adapter presents it: the test scripts each dial,
// session and race.

/// A session: frames and events the test delivers, frames the phone sent.
nonisolated final class FakeSession: IrohSession, @unchecked Sendable {
    private let lock = NSLock()
    private var queue: [IrohSessionEvent] = []
    private var waiters: [CheckedContinuation<IrohSessionEvent, any Error>] = []
    private var ending: PhoneCoreError?
    private(set) var sent: [String] = []
    private(set) var pings = 0
    var responder: (@Sendable (JSONValue) -> JSONValue?)?
    var path = IrohPath(kind: .direct, remote: "192.168.1.20:7842")

    var isClosed: Bool { lock.withLock { ending != nil } }
    var hasEnded: Bool { isClosed }

    func recv() async throws -> IrohSessionEvent {
        try await withCheckedThrowingContinuation { continuation in
            let ready: Result<IrohSessionEvent, any Error>? = lock.withLock {
                if !queue.isEmpty { return .success(queue.removeFirst()) }
                if let ending { return .failure(ending) }
                waiters.append(continuation)
                return nil
            }
            if let ready { continuation.resume(with: ready) }
        }
    }

    func send(_ text: String) async throws {
        let reply: String? = try lock.withLock {
            if let ending { throw ending }
            sent.append(text)
            guard let responder, let frame = try? JSONCoding.decoder.decode(JSONValue.self, from: Data(text.utf8)),
                let answer = responder(frame)
            else { return nil }
            return String(decoding: try JSONCoding.encoder.encode(answer), as: UTF8.self)
        }
        if let reply { deliver(.frame(reply)) }
    }

    func ping() async throws {
        try lock.withLock {
            pings += 1
            if let ending { throw ending }
        }
    }

    func shutdown() { end(.cancelled) }

    /// Ends the session as the library would: every receive under way, and
    /// later, throws `error`.
    func end(_ error: PhoneCoreError) {
        let waiting: [CheckedContinuation<IrohSessionEvent, any Error>] = lock.withLock {
            if ending == nil { ending = error }
            defer { waiters = [] }
            return waiters
        }
        for waiter in waiting { waiter.resume(throwing: error) }
    }

    func deliver(_ event: IrohSessionEvent) {
        let waiter: CheckedContinuation<IrohSessionEvent, any Error>? = lock.withLock {
            if waiters.isEmpty {
                queue.append(event)
                return nil
            }
            return waiters.removeFirst()
        }
        waiter?.resume(returning: event)
    }

    var sentFrames: [JSONValue] {
        lock.withLock { sent.compactMap { try? JSONCoding.decoder.decode(JSONValue.self, from: Data($0.utf8)) } }
    }
}

/// A dial whose events the test gives one by one; it ends when cancelled,
/// as the library's does, with `cancelled`.
nonisolated final class FakeDial: IrohDial, @unchecked Sendable {
    let daemon: IrohDaemonAddress
    let claim: IrohClaim?
    private let lock = NSLock()
    private var queue: [Result<IrohDialEvent, PhoneCoreError>] = []
    private var waiter: CheckedContinuation<IrohDialEvent, any Error>?
    private var cancelled = false

    init(daemon: IrohDaemonAddress, claim: IrohClaim?) {
        self.daemon = daemon
        self.claim = claim
    }

    var isCancelled: Bool { lock.withLock { cancelled } }

    func next() async throws -> IrohDialEvent {
        try await withCheckedThrowingContinuation { continuation in
            let ready: Result<IrohDialEvent, any Error>? = lock.withLock {
                if cancelled { return .failure(PhoneCoreError.cancelled) }
                if !queue.isEmpty { return queue.removeFirst().mapError { $0 } }
                waiter = continuation
                return nil
            }
            if let ready { continuation.resume(with: ready) }
        }
    }

    func cancel() {
        let waiting: CheckedContinuation<IrohDialEvent, any Error>? = lock.withLock {
            cancelled = true
            defer { waiter = nil }
            return waiter
        }
        waiting?.resume(throwing: PhoneCoreError.cancelled)
    }

    func give(_ event: IrohDialEvent) { answer(.success(event)) }
    func fail(_ error: PhoneCoreError) { answer(.failure(error)) }

    private func answer(_ result: Result<IrohDialEvent, PhoneCoreError>) {
        let waiting: CheckedContinuation<IrohDialEvent, any Error>? = lock.withLock {
            guard let waiter else {
                queue.append(result)
                return nil
            }
            self.waiter = nil
            return waiter
        }
        waiting?.resume(with: result.mapError { $0 })
    }
}

nonisolated final class FakeRace: IrohRace, @unchecked Sendable {
    let session: any IrohSession
    /// The daemon its fresh dial goes to.
    let daemon: IrohDaemonAddress?
    private let lock = NSLock()
    private var waiter: CheckedContinuation<IrohRaceOutcome, any Error>?
    private var answer: Result<IrohRaceOutcome, PhoneCoreError>?
    private var cancelled = false

    init(session: any IrohSession, daemon: IrohDaemonAddress? = nil) {
        self.session = session
        self.daemon = daemon
    }

    var isCancelled: Bool { lock.withLock { cancelled } }

    func outcome() async throws -> IrohRaceOutcome {
        try await withCheckedThrowingContinuation { continuation in
            let ready: Result<IrohRaceOutcome, PhoneCoreError>? = lock.withLock {
                if cancelled { return .failure(.cancelled) }
                if let answer { return answer }
                waiter = continuation
                return nil
            }
            if let ready { continuation.resume(with: ready.mapError { $0 }) }
        }
    }

    func cancel() { settle(.failure(.cancelled), cancelling: true) }
    func settle(_ result: Result<IrohRaceOutcome, PhoneCoreError>) { settle(result, cancelling: false) }

    private func settle(_ result: Result<IrohRaceOutcome, PhoneCoreError>, cancelling: Bool) {
        let waiting: CheckedContinuation<IrohRaceOutcome, any Error>? = lock.withLock {
            if cancelling { cancelled = true }
            guard answer == nil else { return nil }
            answer = result
            defer { waiter = nil }
            return waiter
        }
        waiting?.resume(with: result.mapError { $0 })
    }
}

/// An endpoint: each `connect` makes a `FakeDial` the test picks up from
/// `dials`, each `resume` a `FakeRace` from `races`.
nonisolated final class FakeClient: IrohClient, @unchecked Sendable {
    let transportId = "fake-transport-id"
    let dials: AsyncStream<FakeDial>
    let races: AsyncStream<FakeRace>
    private let dialed: AsyncStream<FakeDial>.Continuation
    private let raced: AsyncStream<FakeRace>.Continuation
    private let lock = NSLock()
    private var changes = 0
    private var closed = false
    private var made: [FakeDial] = []
    private var raced_ = 0

    init() {
        (dials, dialed) = AsyncStream.makeStream()
        (races, raced) = AsyncStream.makeStream()
    }

    var networkChanges: Int { lock.withLock { changes } }
    var isClosed: Bool { lock.withLock { closed } }
    var allDials: [FakeDial] { lock.withLock { made } }

    func connect(_ daemon: IrohDaemonAddress, claim: IrohClaim?) -> any IrohDial {
        let dial = FakeDial(daemon: daemon, claim: claim)
        lock.withLock { made.append(dial) }
        dialed.yield(dial)
        return dial
    }

    func resume(_ session: any IrohSession, daemon: IrohDaemonAddress) -> any IrohRace {
        let race = FakeRace(session: session, daemon: daemon)
        lock.withLock { raced_ += 1 }
        raced.yield(race)
        return race
    }

    /// How many races, coming back to the front, this endpoint ran.
    var raceCount: Int { lock.withLock { raced_ } }

    func networkChange() { lock.withLock { changes += 1 } }

    func diagnostics() -> IrohDiagnostics {
        IrohDiagnostics(transportId: transportId, homeRelay: "https://euc1-1.relay.n0.iroh.link", lastError: nil)
    }

    func shutdown() {
        let dials: [FakeDial] = lock.withLock {
            closed = true
            return made
        }
        for dial in dials { dial.cancel() }
    }
}

nonisolated let fakeDaemon = IrohDaemonAddress(
    endpointId: "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6",
    relays: [URL(string: "https://euc1-1.relay.n0.iroh.link")!], lookup: .public, addrs: ["192.168.1.20:7842"])

nonisolated func fakeWelcome(
    relays: [URL] = [URL(string: "https://euc1-1.relay.n0.iroh.link")!], addrs: [String] = ["192.168.1.20:7842"], wss: WssDetails? = nil,
    fallback: WssDetails? = nil, host: String = "h1", device: String = "d1"
) -> IrohWelcome {
    IrohWelcome(
        device: device, hostId: host, hostName: "Ada's Mac", relays: relays, lookup: .public, addrs: addrs, wss: wss,
        fallback: fallback)
}
