import Foundation
import os

/// One connection to a River Pilot that carries the client frames, whatever
/// carries it: a WebSocket on the older `wss://` path, an Iroh stream on
/// the new one. Each comes from a `RiverPilotConnector` already admitted (the
/// River Pilot's welcome received).
public protocol RiverPilotConnection: AnyObject, Sendable {
    /// How `RelayClient` tells whether this connection still works.
    var liveness: Liveness { get }
    func send(_ text: String) async throws
    /// The next frame. Throws when the connection ends.
    func receive() async throws -> String
    /// Asks the River Pilot for an answer and returns when it comes.
    func ping() async throws
    /// Seals the connection so no new network frames arrive while allowing already-accepted
    /// inbox frames to drain through `receive()` before closing.
    func seal()
    func close()
    /// Whether the connection has ended, read without waiting and without
    /// reading from it: asked of a connection waiting to be adopted.
    var hasEnded: Bool { get }
    /// The ID of the computer whose welcome admitted this connection, where
    /// the connection knows it: the one `away_hosts` is asked of.
    var welcomedBy: String? { get }
}

extension RiverPilotConnection {
    public var liveness: Liveness { .pinged }
    public func seal() { close() }
    /// A connection that cannot tell ends where it is read.
    public var hasEnded: Bool { false }
    public var welcomedBy: String? { nil }
}

/// How an offer to `RelayClient.adopt` ended.
public enum AdoptOutcome: Sendable, Equatable {
    /// The client moved onto it.
    case adopted
    /// It waited for the calls in flight, and had ended by the time they
    /// settled: discarded, unserved. Not a failure of its path: a computer
    /// may close a connection nobody reads.
    case endedWhileWaiting
    /// Not moved onto: the client closed, the phone was refused, another
    /// connection was offered after it, its caller gave up, or it had
    /// ended before it ever waited.
    case notAdopted
}

/// How a connection is known to work, and who bounds a dial.
public enum Liveness: Sendable, Equatable {
    /// `RelayClient` bounds each dial with `RelayTiming.connectTimeout`,
    /// pings an open connection every `pingEvery`, and drops one whose
    /// answer takes longer than `pongTimeout`: the WebSocket path.
    case pinged
    /// The transport bounds a dial and notices a dead connection itself
    /// (QUIC's keep-alive and idle timeout): `RelayClient` adds no deadline
    /// and no ping of its own. Coming back to the front, or a network
    /// change, asks the connector to `resume` the connection instead.
    case transport
}

/// Opens connections to the paired River Pilot, each admitted and ready for the
/// client frames. Cancelling `connect` or `resume` must end the dial and
/// release what it holds.
public protocol RiverPilotConnector: Sendable {
    /// Whether `RelayClient` bounds `connect` (`.pinged`), or the
    /// connector bounds it itself (`.transport`).
    var liveness: Liveness { get }
    func connect() async throws -> any RiverPilotConnection
    /// For a `.transport` connection, after the app came back to the front
    /// or the network changed: checks `connection` against a fresh dial,
    /// and returns as soon as either gets through. `nil` keeps
    /// `connection`; a connection returned has replaced it, and the
    /// connector has closed the one that lost. Throws when neither gets
    /// through.
    func resume(_ connection: any RiverPilotConnection) async throws -> (any RiverPilotConnection)?
}

extension RiverPilotConnector {
    public var liveness: Liveness { .pinged }

    public func resume(_ connection: any RiverPilotConnection) async throws -> (any RiverPilotConnection)? {
        try await connection.ping()
        return nil
    }
}

/// One open WebSocket. Network framework's in the app
/// (`NetworkWebSocketOpener`); a scripted stub in tests.
public protocol WebSocketConnection: RiverPilotConnection {}

/// Opens WebSockets; returns once the WebSocket handshake completed.
/// Cancellation must abort the handshake and release its transport.
public protocol WebSocketOpener: Sendable {
    func open(_ request: URLRequest) async throws -> any WebSocketConnection
}

public enum RelayError: Error, LocalizedError, Equatable {
    case insecureURL(URL)
    case notConnected(call: String, host: String)
    case connectionLost(call: String, host: String)
    case hostError(call: String, host: String, message: String)
    case connectTimedOut(seconds: Int)
    case certificateRejected(String)
    case closed

    public var errorDescription: String? {
        switch self {
        case .insecureURL(let url): "Refusing to connect to \(url.absoluteString): River Pilot must be reached over wss://"
        case .notConnected(let call, let host): "Not connected to River Pilot; cannot send \(call) to host \(host)"
        case .connectionLost(let call, let host): "Lost connection to River Pilot before host \(host) answered \(call)"
        case .hostError(let call, let host, let message): "\(call) on host \(host) failed: \(message)"
        case .connectTimedOut(let seconds): "Connecting to River Pilot timed out after \(seconds) seconds"
        case .certificateRejected(let reason): "River Pilot’s certificate was rejected: \(reason)"
        case .closed: "The connection to River Pilot closed"
        }
    }
}

public enum ConnectionState: Sendable, Hashable {
    case connecting
    case open
    case offline(String)
}

/// What River Pilot tells the app, in order, on one stream.
public enum RelayUpdate: Sendable, Equatable {
    case state(ConnectionState)
    case hosts([HostInfo])
    case event(host: String, event: String, payload: JSONValue)

    fileprivate var isState: Bool {
        if case .state = self { return true }
        return false
    }
}

/// Timing knobs, shortened by tests. None limits a call (see `RelayClient`).
/// `connectTimeout`, `pingEvery` and `pongTimeout` apply to `.pinged`
/// connections only, the `wss://` path; a `.transport` connection is bounded
/// by its transport (QUIC's idle timeout, confirmed by the maintainer,
/// 2026-11-28).
public struct RelayTiming: Sendable {
    public var connectTimeout: Duration = .seconds(15)
    public var firstBackoff: Duration = .milliseconds(500)
    public var maxBackoff: Duration = .seconds(10)
    public var pingEvery: Duration = .seconds(20)
    public var pongTimeout: Duration = .seconds(10)
    public var stableConnection: Duration = .seconds(30)

    public init() {}
}

/// The phone's end of the client frames, on a River Pilot daemon (through a
/// `RiverPilotConnector`). Keeps one connection open with exponential backoff,
/// matches `result`/`error` frames to calls by id, and publishes everything
/// else on `updates`. A call waits for its answer however long the host
/// takes; it fails only when its connection drops: a `.pinged` one that
/// stops answering pings does within `pingEvery` and `pongTimeout`, a
/// `.transport` one when its transport gives up on it.
public actor RelayClient: RelayTransport {
    /// Decoded updates waiting for the store. While full, the client stops
    /// reading the connection until the store takes one, so no update is
    /// dropped and backpressure propagates to the transport (matching Android's
    /// capacity 8).
    public static let updateCapacity = 8

    public nonisolated let updates: AsyncStream<RelayUpdate>
    private let channel: UpdateChannel
    private let connector: any RiverPilotConnector
    private let timing: RelayTiming
    private let sleep: @Sendable (Duration) async throws -> Void
    private let now: @Sendable () -> ContinuousClock.Instant
    private let jitter: @Sendable () -> Double

    private var socket: (any RiverPilotConnection)?
    private var generation = 0
    private var failures = 0
    private var openedAt: ContinuousClock.Instant?
    private var nextId: UInt64 = 1
    private var pending: [UInt64: Pending] = [:]
    private var retry: Task<Void, Never>?
    private var session: Task<Void, Never>?
    /// The ping probing a `.pinged` connection, or the connector resuming a
    /// `.transport` one; one at a time, for the connection of its generation.
    private var probe: Task<Void, Never>?
    /// Whether `probe` is a resume, whose outcome decides what the end of
    /// the connection it checks means: the dial that won replaces it.
    private var resuming = false
    /// How the connection under a resume ended while the resume ran.
    private var endedWhileResuming: (any Error)?
    private var stopped = false
    private var draining = false
    private var drainTask: Task<Void, Never>?
    /// A connection already admitted, waiting to take the current one's
    /// place once no call is in flight (`adopt`).
    /// The connection offered to `adopt`, until it is moved onto or let go;
    /// `waited` once calls in flight held it back.
    private var standby: (connection: any RiverPilotConnection, waiter: CheckedContinuation<AdoptOutcome, Never>, waited: Bool)?
    /// Calls to `waitUntilConnected` waiting for the connection to open.
    private var openWaiters: [UUID: CheckedContinuation<Void, any Error>] = [:]
    public private(set) var state: ConnectionState = .connecting
    public private(set) var hosts: [HostInfo] = []

    private static let log = Logger(subsystem: "ai.river.pilot", category: "relay")

    private struct Pending {
        let host: String
        let call: String
        let continuation: CheckedContinuation<JSONValue, any Error>
    }

    public init(
        connector: any RiverPilotConnector,
        timing: RelayTiming = RelayTiming(),
        sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) },
        now: @escaping @Sendable () -> ContinuousClock.Instant = { .now },
        jitter: @escaping @Sendable () -> Double = { Double.random(in: 0.75...1.25) }
    ) {
        self.connector = connector
        self.timing = timing
        self.sleep = sleep
        self.now = now
        self.jitter = jitter
        let channel = UpdateChannel(capacity: Self.updateCapacity)
        self.channel = channel
        self.updates = AsyncStream(unfolding: { await channel.next() })
    }

    deinit {
        channel.finish()
    }

    /// How many updates sit buffered awaiting the consumer, for tests.
    nonisolated var bufferedUpdateCount: Int { channel.bufferedCount }

    /// Whether a reconnect is waiting out its backoff, for tests.
    var isRetryScheduled: Bool { retry != nil }

    /// Whether the end of the connection under a resume waits for the
    /// resume's outcome, for tests.
    var holdsAnEndForTheResume: Bool { endedWhileResuming != nil }

    /// The generation a swap moves to, from `replace` until its connection
    /// is served or the swap ends without it: a call made meanwhile waits
    /// for it (`swapWaiters`) rather than being turned away.
    private var swapping: Int?
    private var swapWaiters: [CheckedContinuation<Void, Never>] = []
    /// For tests: awaited before a swap's connection is served.
    private var beforeServingASwap: (@Sendable () async -> Void)?

    /// Holds every swap until `gate` returns, for tests.
    func holdSwaps(until gate: @escaping @Sendable () async -> Void) { beforeServingASwap = gate }

    /// How many calls wait for a swap, for tests.
    var callsWaitingForTheSwap: Int { swapWaiters.count }

    /// How many calls await an answer, for tests.
    var pendingCallCount: Int { pending.count }

    /// The swap to generation `next` is served, or ended without it: the
    /// calls that waited for it go on, onto its connection if it is open.
    private func swapEnded(_ next: Int?) {
        guard next == nil || swapping == next else { return }
        swapping = nil
        let waiting = swapWaiters
        swapWaiters = []
        for waiter in waiting { waiter.resume() }
    }

    public func start() {
        guard session == nil, retry == nil, !stopped else { return }
        connect()
    }

    public func close() {
        stopped = true
        endWaiting(throwing: RelayError.closed)
        swapEnded(nil)
        dropStandby()
        retry?.cancel()
        session?.cancel()
        clearProbe()
        let stale = socket
        socket = nil
        hosts = []
        rejectAll(.closed)
        stale?.close()
        channel.finish()
    }

    /// Seals any open or retiring connection so no new network frames are read, waits for
    /// already-received frames (such as deletion events blocked on channel backpressure) to
    /// enqueue into `updates`, and then closes the client and finishes `updates`.
    public func drainAndClose() async {
        if let existing = drainTask {
            await existing.value
            return
        }
        let task = Task {
            await self.performDrainAndClose()
        }
        drainTask = task
        await task.value
    }

    private func performDrainAndClose() async {
        stopped = true
        draining = true
        endWaiting(throwing: RelayError.closed)
        swapEnded(nil)
        dropStandby()
        retry?.cancel()
        retry = nil
        clearProbe()
        let activeSession = session
        let stale = socket
        socket = nil
        hosts = []
        if let stale {
            // Seal the underlying connection without cancelling `activeSession`: any frame already
            // accepted into the native inbox or suspended in `channel.sendData` finishes draining
            // before `receive()` returns end-of-stream and exits cleanly.
            stale.seal()
            await activeSession?.value
            stale.close()
        } else {
            // Not yet serving an open socket (mid-connect or mid-swap before serve).
            activeSession?.cancel()
            await activeSession?.value
        }
        draining = false
        session = nil
        rejectAll(.closed)
        channel.finish()
    }

    /// Checks an open connection, or reconnects a closed one, on foreground
    /// and network path changes. A `.pinged` connection is pinged; a
    /// `.transport` one is resumed by its connector, which races it against
    /// a fresh dial. An opening handshake stays in flight.
    public func reconnectNow() {
        guard !stopped else { return }
        if let socket {
            probeConnection(socket, generation: generation)
            return
        }
        guard session == nil else { return }
        retry?.cancel()
        retry = nil
        connect()
    }

    /// Waits until the connection is open, for at most `connectTimeout` on the
    /// client's own clock (its `sleep`). It waits for the state to change
    /// rather than polling it.
    public func waitUntilConnected() async throws {
        guard !stopped else { throw RelayError.closed }
        start()
        guard state != .open else { return }
        try await withTimeout(timing.connectTimeout) { try await self.opened() }
    }

    /// Returns once the connection is open; throws `closed` once the client is.
    private func opened() async throws {
        guard !stopped else { throw RelayError.closed }
        guard state != .open else { return }
        try Task.checkCancellation()
        let id = UUID()
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                openWaiters[id] = continuation
            }
        } onCancel: {
            Task { await self.endWaiting(id, throwing: CancellationError()) }
        }
    }

    /// Moves the client onto `connection`, already admitted, once no call is
    /// in flight: at once when none is pending, otherwise when the last
    /// pending call settles, or when the current connection drops. Nothing
    /// in flight is failed or sent again, and nothing waits on a clock: while
    /// calls keep coming, the current connection stays. It moves as a
    /// reconnect does (`.connecting`, then `.open`), so the store reads again.
    /// Returns how it ended (`AdoptOutcome`); `connection` is closed
    /// whenever it was not moved onto. One that ended while it waited is
    /// never moved onto: the client stays on the connection it has.
    public func adopt(_ connection: any RiverPilotConnection) async -> AdoptOutcome {
        // One that has already ended never waits, with or without a call in
        // flight: it is no session held back, and says so.
        guard !stopped, !connection.hasEnded else {
            connection.close()
            return .notAdopted
        }
        return await withTaskCancellationHandler {
            await withCheckedContinuation { waiter in
                dropStandby()
                standby = (connection, waiter, false)
                adoptIfIdle()
                // Still waiting: calls in flight hold it back.
                if let waiting = standby, waiting.connection === connection { standby?.waited = true }
            }
        } onCancel: {
            Task { await self.withdraw(connection) }
        }
    }

    /// The caller of `adopt` was cancelled: its connection stops waiting.
    private func withdraw(_ connection: any RiverPilotConnection) {
        guard let waiting = standby, waiting.connection === connection else { return }
        dropStandby()
    }

    /// Whether a connection waits to be adopted, for tests.
    var hasStandby: Bool { standby != nil }

    /// Moves onto the connection waiting, if no call is in flight and it has
    /// not ended meanwhile. Returns whether it moved.
    @discardableResult
    private func adoptIfIdle() -> Bool {
        guard let next = standby, pending.isEmpty, !stopped else { return false }
        standby = nil
        // Never moved onto once it has ended: the client stays where it is.
        guard !next.connection.hasEnded else {
            next.connection.close()
            next.waiter.resume(returning: next.waited ? .endedWhileWaiting : .notAdopted)
            return false
        }
        retry?.cancel()
        retry = nil
        replace(generation: generation, with: next.connection)
        next.waiter.resume(returning: .adopted)
        return true
    }

    private func dropStandby() {
        guard let previous = standby else { return }
        standby = nil
        previous.connection.close()
        previous.waiter.resume(returning: .notAdopted)
    }

    private func endWaiting(_ id: UUID, throwing error: any Error) {
        openWaiters.removeValue(forKey: id)?.resume(throwing: error)
    }

    /// Ends every wait for the connection to open: with `error`, or as opened.
    private func endWaiting(throwing error: (any Error)?) {
        let waiters = openWaiters.values
        openWaiters = [:]
        for waiter in waiters {
            if let error { waiter.resume(throwing: error) } else { waiter.resume() }
        }
    }

    public func call(host: String, _ name: String, args: JSONValue = [:]) async throws -> JSONValue {
        try Task.checkCancellation()
        // Moving onto a connection already admitted (the move from
        // `wss://`, a resume's winner): the call waits for it, with no
        // clock, and is turned away only if the swap ends without it.
        while swapping != nil, socket == nil || state != .open {
            await withCheckedContinuation { swapWaiters.append($0) }
        }
        try Task.checkCancellation()
        guard let socket, state == .open else {
            throw RelayError.notConnected(call: name, host: host)
        }
        let id = nextId
        nextId += 1
        let frame = ClientCall(host: host, id: id, call: name, args: args)
        let text = String(decoding: try JSONCoding.encoder.encode(frame), as: UTF8.self)
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                if Task.isCancelled {
                    continuation.resume(throwing: CancellationError())
                    return
                }
                pending[id] = Pending(host: host, call: name, continuation: continuation)
                Task {
                    do {
                        try await socket.send(text)
                    } catch {
                        await self.expire(id, error: RelayError.connectionLost(call: name, host: host))
                    }
                }
            }
        } onCancel: {
            Task { await self.expire(id, error: CancellationError()) }
        }
    }

    private func expire(_ id: UInt64, error: any Error) {
        guard let entry = pending.removeValue(forKey: id) else { return }
        entry.continuation.resume(throwing: error)
        adoptIfIdle()
    }

    private func rejectAll(_ error: RelayError) {
        for (id, entry) in pending {
            switch error {
            case .closed: entry.continuation.resume(throwing: RelayError.closed)
            default: entry.continuation.resume(throwing: RelayError.connectionLost(call: entry.call, host: entry.host))
            }
            pending[id] = nil
        }
    }

    private func set(state next: ConnectionState) {
        guard state != next else { return }
        state = next
        channel.sendState(next)
        if next == .open { endWaiting(throwing: nil) }
    }

    private func connect() {
        guard session == nil, !stopped else { return }
        retry = nil
        generation += 1
        let current = generation
        set(state: .connecting)
        session = Task {
            await self.run(generation: current)
        }
    }

    private func run(generation current: Int) async {
        let connection: any RiverPilotConnection
        do {
            switch connector.liveness {
            case .pinged:
                connection = try await withTimeout(timing.connectTimeout) { [connector] in
                    try await connector.connect()
                }
            case .transport:
                // Bounded by the transport itself, or cancelled with the session.
                connection = try await connector.connect()
            }
        } catch {
            guard generation == current, !stopped, !Task.isCancelled else { return }
            session = nil
            failures += 1
            set(state: .offline(describe(error)))
            // Removed from the River Pilot, or phones turned off there: trying
            // again cannot help until the user acts, which reconnects.
            if let refusal = error as? DirectRefusal, refusal.stopsRetrying { return }
            // Iroh welcomed this phone as another computer's or device's:
            // the next network change or coming to the front reconnects,
            // never the backoff.
            if error is IrohWelcomeMismatch { return }
            scheduleRetry()
            return
        }
        guard generation == current, !stopped, !Task.isCancelled else {
            connection.close()
            return
        }
        await serve(connection, generation: current)
    }

    /// Reads `connection`, the open one of generation `current`, until it
    /// drops; a `.pinged` one is pinged meanwhile.
    private func serve(_ connection: any RiverPilotConnection, generation current: Int) async {
        socket = connection
        openedAt = now()
        set(state: .open)
        swapEnded(current)
        askForAwayHosts(connection)
        let pinger: Task<Void, Never>? =
            connection.liveness == .pinged
            ? Task { [timing, sleep] in
                while !Task.isCancelled {
                    try? await sleep(timing.pingEvery)
                    guard !Task.isCancelled, generation == current else { return }
                    await probeConnection(connection, generation: current).value
                }
            } : nil
        defer { pinger?.cancel() }
        while !Task.isCancelled {
            do {
                let text = try await connection.receive()
                guard current == self.generation, (!stopped || draining) else { return }
                await receive(text)
                guard current == self.generation, (!stopped || draining) else { return }
            } catch {
                ended(generation: current, by: error)
                return
            }
        }
    }

    /// The call a computer is asked on each connection, once it has welcomed
    /// the phone, to list the computers it links that are away too
    /// (`remote_control.rs`, `AWAY_HOSTS`).
    static let awayHosts = "away_hosts"

    /// Asks the computer that welcomed `connection` to name the computers
    /// that are away in its `hosts` frames, which it does for a connection
    /// only once asked: the copy it keeps of one is read from that list. A
    /// River Pilot from before the call refuses it, and lists only the
    /// computers connected now, as before.
    private func askForAwayHosts(_ connection: any RiverPilotConnection) {
        guard let host = connection.welcomedBy else { return }
        Task {
            do {
                _ = try await self.call(host: host, Self.awayHosts)
            } catch {
                Self.log.debug("away hosts not listed by \(host, privacy: .public): \(String(describing: error), privacy: .public)")
            }
        }
    }

    /// Connection `current` ended with `error`: a close from the River Pilot, a
    /// failed ping or resume, or a dropped transport.
    private func ended(generation current: Int, by error: any Error) {
        // The connector closes the connection a fresh dial beat: its end
        // waits for the resume's outcome, which carries the winner.
        if resuming, generation == current {
            if endedWhileResuming == nil { endedWhileResuming = error }
            return
        }
        let refusal = error as? DirectRefusal
        // Removed, or phones turned off, after this phone was admitted; or a
        // resume's fresh dial welcomed as another computer's or device's.
        let stops = refusal?.stopsRetrying == true || error is IrohWelcomeMismatch
        if stops { refusedAfterDrop(generation: current, reason: describe(error)) }
        dropped(generation: current, reason: describe(error), retry: !stops, restarting: refusal?.isRestart == true)
    }

    @discardableResult
    private func probeConnection(_ connection: any RiverPilotConnection, generation current: Int) -> Task<Void, Never> {
        if let probe { return probe }
        let task: Task<Void, Never>
        switch connection.liveness {
        case .pinged:
            task = Task {
                do {
                    try await withTimeout(timing.pongTimeout) {
                        try await withTaskCancellationHandler {
                            try await connection.ping()
                        } onCancel: {
                            connection.close()
                        }
                    }
                } catch let refusal as DirectRefusal {
                    // The close reached the ping first: it is the same refusal.
                    ended(generation: current, by: refusal)
                } catch {
                    dropped(generation: current, reason: "River Pilot stopped answering pings")
                }
                if generation == current { probe = nil }
            }
        case .transport:
            resuming = true
            endedWhileResuming = nil
            task = Task { [connector] in
                let outcome: Result<(any RiverPilotConnection)?, any Error>
                do {
                    outcome = .success(try await connector.resume(connection))
                } catch {
                    outcome = .failure(error)
                }
                resumed(outcome, of: connection, generation: current)
            }
        }
        probe = task
        return task
    }

    /// How the connector's resume of connection `current` ended. A fresh
    /// connection that won replaces it as a reconnect would: the old one is
    /// gone, so its calls fail as on any drop, and the store reads again. A
    /// result for a connection already replaced, dropped or closed is
    /// discarded, so it can never close the connection that won.
    private func resumed(_ outcome: Result<(any RiverPilotConnection)?, any Error>, of connection: any RiverPilotConnection, generation current: Int) {
        let live = generation == current && !stopped && socket === connection
        let endedMeanwhile = live ? endedWhileResuming : nil
        if generation == current {
            probe = nil
            resuming = false
            endedWhileResuming = nil
        }
        switch outcome {
        case .success(nil):
            if let endedMeanwhile { ended(generation: current, by: endedMeanwhile) }
        case .success(let fresh?):
            guard live else {
                fresh.close()
                return
            }
            replace(generation: current, with: fresh)
        case .failure(let error):
            guard live, !(error is CancellationError) else { return }
            ended(generation: current, by: error)
        }
    }

    /// Replaces connection `current` with `fresh`, already admitted.
    private func replace(generation current: Int, with fresh: any RiverPilotConnection) {
        generation += 1
        let next = generation
        session?.cancel()
        clearProbe()
        let stale = socket
        socket = nil
        stale?.close()
        rejectAll(.connectionLost(call: "", host: ""))
        swapping = next
        set(state: .connecting)
        session = Task {
            if let hold = self.beforeServingASwap { await hold() }
            guard self.generation == next, !self.stopped else {
                fresh.close()
                self.swapEnded(next)
                return
            }
            await self.serve(fresh, generation: next)
        }
    }

    private func clearProbe() {
        probe?.cancel()
        probe = nil
        resuming = false
        endedWhileResuming = nil
    }

    /// A terminal refusal from connection `current` that arrives after that
    /// connection was already dropped for another reason (a failed ping, say):
    /// the retry that drop scheduled is called off, since only the user
    /// reconnects now. A newer connection already under way is left alone.
    private func refusedAfterDrop(generation current: Int, reason: String) {
        guard generation == current + 1, session == nil, socket == nil, !stopped else { return }
        retry?.cancel()
        retry = nil
        set(state: .offline(reason))
    }

    private func dropped(generation current: Int, reason: String, retry: Bool = true, restarting: Bool = false) {
        guard generation == current, !stopped else { return }
        generation += 1
        session?.cancel()
        session = nil
        clearProbe()
        if let openedAt, openedAt.duration(to: now()) >= timing.stableConnection {
            failures = 0
        }
        openedAt = nil
        failures += 1
        let stale = socket
        socket = nil
        stale?.close()
        rejectAll(.connectionLost(call: "", host: ""))
        set(state: .offline(reason))
        guard retry else {
            // Refused (removed, phones off): a connection waiting to be
            // adopted goes too.
            dropStandby()
            return
        }
        // The connection waiting to be adopted takes the dropped one's place,
        // unless it has ended too.
        if standby != nil, adoptIfIdle() { return }
        // A River Pilot restarting or updating said so as it closed: the first
        // redial goes at once (it waits its backoff if it fails). One that
        // keeps closing that way soon after admitting this phone meets the
        // backoff, as any short-lived connection does.
        if restarting, failures == 1 {
            connect()
        } else {
            scheduleRetry()
        }
    }

    private func scheduleRetry() {
        let exponent = min(max(failures - 1, 0), 10)
        let base = min(timing.maxBackoff, timing.firstBackoff * (1 << exponent))
        let delay = min(timing.maxBackoff, base * jitter())
        let current = generation
        retry = Task { [sleep] in
            try? await sleep(delay)
            guard !Task.isCancelled, generation == current, !stopped else { return }
            self.connect()
        }
    }

    private func receive(_ text: String) async {
        let frame: RelayToClient
        do {
            frame = try JSONCoding.decoder.decode(RelayToClient.self, from: Data(text.utf8))
        } catch {
            return
        }
        switch frame {
        case .hosts(let list):
            hosts = list
            await channel.sendData(.hosts(list))
        case .event(let host, let event, let payload):
            await channel.sendData(.event(host: host, event: event, payload: payload))
        case .result(_, let id, let result):
            guard let entry = pending.removeValue(forKey: id) else { return }
            entry.continuation.resume(returning: result)
            adoptIfIdle()
        case .error(_, let id, let message):
            guard let entry = pending.removeValue(forKey: id) else { return }
            entry.continuation.resume(throwing: RelayError.hostError(call: entry.call, host: entry.host, message: message))
            adoptIfIdle()
        }
    }

    private func withTimeout<T: Sendable>(_ limit: Duration, _ work: @escaping @Sendable () async throws -> T) async throws -> T {
        try await withThrowingTaskGroup(of: T.self) { group in
            defer { group.cancelAll() }
            group.addTask { try await work() }
            group.addTask { [sleep] in
                try await sleep(limit)
                throw RelayError.connectTimedOut(seconds: Int(limit.components.seconds))
            }
            return try await group.next()!
        }
    }

    private func describe(_ error: any Error) -> String {
        if let relay = error as? RelayError { return relay.errorDescription ?? "\(relay)" }
        let ns = error as NSError
        if ns.domain == NSURLErrorDomain {
            switch ns.code {
            case NSURLErrorServerCertificateUntrusted, NSURLErrorSecureConnectionFailed:
                return "River Pilot’s certificate was rejected"
            case NSURLErrorNotConnectedToInternet, NSURLErrorCannotFindHost, NSURLErrorCannotConnectToHost,
                NSURLErrorTimedOut, NSURLErrorNetworkConnectionLost, NSURLErrorDNSLookupFailed:
                return "Can’t reach River Pilot. Is this phone on its network: the same Wi-Fi, Tailscale or WireGuard?"
            default:
                break
            }
        }
        return error.localizedDescription
    }
}

/// Bounded FIFO between `RelayClient` and its single `AsyncStream` consumer.
/// Data updates (`.hosts`, `.event`) suspend the reader loop once `capacity`
/// updates are unread, propagating backpressure to `RiverPilotConnection.receive()`
/// (including Iroh `Session.recv()`). State updates never suspend the client
/// actor: when only stale state updates occupy the buffer they collapse to at
/// most two entries, and when data frames occupy the buffer at most two
/// coalesced trailing states wait behind the data before any later data frame.
internal final class UpdateChannel: @unchecked Sendable {
    let capacity: Int
    private let lock = NSLock()
    private var buffer: [RelayUpdate] = []
    private var trailingStates: [ConnectionState] = []
    private var finished = false
    private var consumer: (id: UUID, continuation: CheckedContinuation<RelayUpdate?, Never>)?
    private var senders: [(id: UUID, update: RelayUpdate, continuation: CheckedContinuation<Bool, Never>)] = []
    private var hasConsumer = false
    private var dataEnqueued: UInt64 = 0
    private var dataDequeued: UInt64 = 0
    private var dataCompleted: UInt64 = 0
    private var drainWaiters: [(target: UInt64, continuation: CheckedContinuation<Void, Never>)] = []

    private enum SendAction {
        case resumeNow
        case discardNow
        case deliver(CheckedContinuation<RelayUpdate?, Never>)
        case wait
    }

    private enum NextAction {
        case immediate(RelayUpdate?, [CheckedContinuation<Bool, Never>], [CheckedContinuation<Void, Never>])
        case wait([CheckedContinuation<Void, Never>])
    }

    init(capacity: Int) {
        self.capacity = max(1, capacity)
    }

    var bufferedCount: Int {
        lock.withLock { buffer.count + trailingStates.count }
    }

    func sendState(_ next: ConnectionState) {
        let toWake: CheckedContinuation<RelayUpdate?, Never>? = lock.withLock {
            guard !finished else { return nil }
            if let waiter = consumer {
                consumer = nil
                return waiter.continuation
            }
            if trailingStates.isEmpty, buffer.count < capacity {
                buffer.append(.state(next))
                return nil
            }
            if trailingStates.isEmpty, buffer.allSatisfy(\.isState) {
                buffer.removeAll(keepingCapacity: true)
                if next == .open { buffer.append(.state(.connecting)) }
                buffer.append(.state(next))
                return nil
            }
            appendTrailingStateLocked(next)
            return nil
        }
        toWake?.resume(returning: .state(next))
    }

    @discardableResult
    func sendData(_ update: RelayUpdate) async -> Bool {
        let id = UUID()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<Bool, Never>) in
                let action: SendAction = lock.withLock {
                    if finished || Task.isCancelled { return .discardNow }
                    if let waiter = consumer {
                        consumer = nil
                        dataEnqueued += 1
                        dataDequeued += 1
                        return .deliver(waiter.continuation)
                    }
                    if trailingStates.isEmpty, buffer.count < capacity {
                        dataEnqueued += 1
                        buffer.append(update)
                        return .resumeNow
                    }
                    senders.append((id: id, update: update, continuation: continuation))
                    return .wait
                }
                switch action {
                case .resumeNow:
                    continuation.resume(returning: true)
                case .discardNow:
                    continuation.resume(returning: false)
                case .deliver(let waiter):
                    waiter.resume(returning: update)
                    continuation.resume(returning: true)
                case .wait:
                    break
                }
            }
        } onCancel: { [weak self] in
            guard let self else { return }
            let cancelled: CheckedContinuation<Bool, Never>? = self.lock.withLock {
                guard let index = self.senders.firstIndex(where: { $0.id == id }) else { return nil }
                return self.senders.remove(at: index).continuation
            }
            cancelled?.resume(returning: false)
        }
    }

    func next() async -> RelayUpdate? {
        let id = UUID()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<RelayUpdate?, Never>) in
                let action: NextAction = lock.withLock {
                    hasConsumer = true
                    dataCompleted = dataDequeued
                    let readyDrains = collectReadyDrainWaitersLocked()
                    if let item = popLocked() {
                        if !item.isState { dataDequeued += 1 }
                        let woken = flushLocked()
                        return .immediate(item, woken, readyDrains)
                    }
                    if finished || Task.isCancelled {
                        return .immediate(nil, [], readyDrains)
                    }
                    consumer = (id: id, continuation: continuation)
                    return .wait(readyDrains)
                }
                switch action {
                case .immediate(let item, let woken, let drains):
                    for drain in drains { drain.resume() }
                    for sender in woken { sender.resume(returning: true) }
                    continuation.resume(returning: item)
                case .wait(let drains):
                    for drain in drains { drain.resume() }
                }
            }
        } onCancel: { [weak self] in
            guard let self else { return }
            let cancelled: CheckedContinuation<RelayUpdate?, Never>? = self.lock.withLock {
                guard self.consumer?.id == id else { return nil }
                let waiter = self.consumer?.continuation
                self.consumer = nil
                return waiter
            }
            cancelled?.resume(returning: nil)
        }
    }

    /// Waits until the single stream consumer has finished processing every data update enqueued
    /// up to this call (and entered its next `next()` wait), or immediately if no consumer is
    /// running or the channel is already finished.
    func waitUntilProcessed() async {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            let resumeNow = lock.withLock {
                if finished || !hasConsumer || (dataCompleted >= dataEnqueued && senders.isEmpty) {
                    return true
                }
                drainWaiters.append((target: dataEnqueued + UInt64(senders.count), continuation: continuation))
                return false
            }
            if resumeNow { continuation.resume() }
        }
    }

    func finish() {
        let (waiter, woken, drains): (
            CheckedContinuation<RelayUpdate?, Never>?,
            [CheckedContinuation<Bool, Never>],
            [CheckedContinuation<Void, Never>]
        ) = lock.withLock {
            guard !finished else { return (nil, [], []) }
            finished = true
            let sendersToWake = senders.map(\.continuation)
            senders.removeAll()
            let consumerToWake = consumer?.continuation
            consumer = nil
            let drainsToWake = drainWaiters.map(\.continuation)
            drainWaiters.removeAll()
            return (consumerToWake, sendersToWake, drainsToWake)
        }
        for drain in drains { drain.resume() }
        for sender in woken { sender.resume(returning: false) }
        waiter?.resume(returning: nil)
    }

    private func collectReadyDrainWaitersLocked() -> [CheckedContinuation<Void, Never>] {
        guard !drainWaiters.isEmpty else { return [] }
        var ready: [CheckedContinuation<Void, Never>] = []
        var remaining: [(target: UInt64, continuation: CheckedContinuation<Void, Never>)] = []
        for waiter in drainWaiters {
            if waiter.target <= dataCompleted {
                ready.append(waiter.continuation)
            } else {
                remaining.append(waiter)
            }
        }
        drainWaiters = remaining
        return ready
    }

    private func appendTrailingStateLocked(_ next: ConnectionState) {
        if next == .open {
            let boundary = trailingStates.first(where: { $0 != .open }) ?? .connecting
            trailingStates = [boundary, .open]
        } else if trailingStates.count == 1, trailingStates[0] != .open, next == .connecting {
            trailingStates.append(.connecting)
        } else {
            trailingStates = [next]
        }
    }

    private func popLocked() -> RelayUpdate? {
        if !buffer.isEmpty {
            return buffer.removeFirst()
        }
        if !trailingStates.isEmpty {
            return .state(trailingStates.removeFirst())
        }
        return nil
    }

    private func flushLocked() -> [CheckedContinuation<Bool, Never>] {
        var woken: [CheckedContinuation<Bool, Never>] = []
        while buffer.count < capacity, !trailingStates.isEmpty {
            buffer.append(.state(trailingStates.removeFirst()))
        }
        while buffer.count < capacity, trailingStates.isEmpty, !senders.isEmpty {
            let next = senders.removeFirst()
            dataEnqueued += 1
            buffer.append(next.update)
            woken.append(next.continuation)
        }
        return woken
    }
}
