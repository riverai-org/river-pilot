import RiverPilotFixtureHost
import Foundation
import Testing

@testable import RiverPilotKit

/// A WebSocket the test drives: frames pushed with `deliver`, frames the
/// client sent recorded in `sent`, and an optional responder that answers
/// calls the way a host behind the relay would.
final class ScriptedSocket: WebSocketConnection, @unchecked Sendable {
    /// `.transport` stands for an Iroh session: no pings from the client.
    let liveness: Liveness
    private let lock = NSLock()
    private var queue: [String] = []
    private var waiters: [CheckedContinuation<String, any Error>] = []
    private var closed = false
    private var ending: (any Error)?
    private(set) var sent: [String] = []
    private var pingCount = 0
    var pings: Int { lock.withLock { pingCount } }
    var pingFails = false
    var pingStalls = false
    private var pingWaiters: [CheckedContinuation<Void, any Error>] = []
    var responder: (@Sendable (JSONValue) -> JSONValue?)?
    private var sendWaiters: [CheckedContinuation<Void, Never>] = []

    init(liveness: Liveness = .pinged) {
        self.liveness = liveness
    }

    var isClosed: Bool { lock.withLock { closed } }
    var hasEnded: Bool { isClosed }

    func send(_ text: String) async throws {
        let reply: String? = lock.withLock {
            sent.append(text)
            for waiter in sendWaiters { waiter.resume() }
            sendWaiters = []
            guard let responder, let frame = try? JSONCoding.decoder.decode(JSONValue.self, from: Data(text.utf8)),
                let answer = responder(frame)
            else { return nil }
            return String(decoding: try! JSONCoding.encoder.encode(answer), as: UTF8.self)
        }
        Changes.shared.record()
        if let reply { deliver(reply) }
    }

    func receive() async throws -> String {
        try await withCheckedThrowingContinuation { continuation in
            let ready: Result<String, any Error>? = lock.withLock {
                if !queue.isEmpty {
                    return .success(queue.removeFirst())
                } else if closed {
                    return .failure(ending ?? RelayError.closed)
                } else {
                    waiters.append(continuation)
                    return nil
                }
            }
            if let ready {
                continuation.resume(with: ready)
                Changes.shared.record()
            }
        }
    }

    func ping() async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, any Error>) in
            lock.withLock {
                pingCount += 1
                if closed || pingFails {
                    continuation.resume(throwing: RelayError.closed)
                } else if pingStalls {
                    pingWaiters.append(continuation)
                } else {
                    continuation.resume()
                }
            }
            Changes.shared.record()
        }
    }

    func close() { end(RelayError.closed) }

    /// Ends the socket: a receive under way, and every later one, throws `error`.
    func end(_ error: any Error) {
        lock.withLock {
            if !closed { ending = error }
            closed = true
            for waiter in waiters { waiter.resume(throwing: ending ?? error) }
            waiters = []
            for waiter in pingWaiters { waiter.resume(throwing: RelayError.closed) }
            pingWaiters = []
        }
        Changes.shared.record()
    }

    func deliver(_ text: String) {
        let waiter: CheckedContinuation<String, any Error>? = lock.withLock {
            if waiters.isEmpty {
                queue.append(text)
                return nil
            }
            return waiters.removeFirst()
        }
        waiter?.resume(returning: text)
    }

    func deliver(_ frame: JSONValue) {
        deliver(String(decoding: try! JSONCoding.encoder.encode(frame), as: UTF8.self))
    }

    /// The relay dropped us.
    func drop() { close() }

    var sentFrames: [JSONValue] {
        lock.withLock { sent.compactMap { try? JSONCoding.decoder.decode(JSONValue.self, from: Data($0.utf8)) } }
    }

    /// Waits until at least `count` frames were sent.
    func waitForSent(_ count: Int) async {
        while true {
            let done: Bool = lock.withLock { sent.count >= count }
            if done { return }
            await withCheckedContinuation { continuation in
                let ready: Bool = lock.withLock {
                    if sent.count >= count { return true }
                    sendWaiters.append(continuation)
                    return false
                }
                if ready { continuation.resume() }
            }
        }
    }
}

/// Hands out sockets in order; `failures` first attempts fail to connect.
/// A raw WebSocket opener, and a connector whose connections need no
/// handshake (each socket stands for one already admitted).
final class ScriptedOpener: WebSocketOpener, RiverPilotConnector, @unchecked Sendable {
    private let lock = NSLock()
    private var sockets: [ScriptedSocket] = []
    private var attemptCount = 0
    var attempts: Int { lock.withLock { attemptCount } }
    private(set) var requests: [URLRequest] = []
    var failures = 0
    private var waiters: [CheckedContinuation<Void, Never>] = []

    func enqueue(_ socket: ScriptedSocket) {
        lock.withLock { sockets.append(socket) }
    }

    func open(_ request: URLRequest) async throws -> any WebSocketConnection {
        let next: Result<ScriptedSocket, any Error> = lock.withLock {
            attemptCount += 1
            requests.append(request)
            for waiter in waiters { waiter.resume() }
            waiters = []
            if failures > 0 {
                failures -= 1
                return .failure(URLError(.cannotConnectToHost))
            }
            guard !sockets.isEmpty else { return .failure(URLError(.cannotConnectToHost)) }
            return .success(sockets.removeFirst())
        }
        Changes.shared.record()
        return try next.get()
    }

    func connect() async throws -> any RiverPilotConnection {
        try await open(URLRequest(url: URL(string: "wss://relay.test/client")!))
    }

    func waitForAttempts(_ count: Int) async {
        while true {
            let done: Bool = lock.withLock { attemptCount >= count }
            if done { return }
            await withCheckedContinuation { continuation in
                let ready: Bool = lock.withLock {
                    if attemptCount >= count { return true }
                    waiters.append(continuation)
                    return false
                }
                if ready { continuation.resume() }
            }
        }
    }
}

/// Answers calls from the fixtures, as a Mac behind the relay would.
enum FakeHost {
    static func responder(host: String = Fixtures.mac, failing: Set<String> = []) -> @Sendable (JSONValue) -> JSONValue? {
        let snapshot = try! Fixtures.json("result_snapshot.json")["result"]!
        let page = try! Fixtures.json("result_transcript_page.json")["result"]!
        return { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let call = frame["call"]?.stringValue else {
                return nil
            }
            if failing.contains(call) {
                return ["type": "error", "host": .string(host), "id": id, "error": .string("\(call) failed on purpose")]
            }
            switch call {
            case "snapshot": return ["type": "result", "host": .string(host), "id": id, "result": snapshot]
            case "transcript_page": return ["type": "result", "host": .string(host), "id": id, "result": page]
            case "act", "command", "answer_question", "dismiss_question", "create_thread": return ["type": "result", "host": .string(host), "id": id, "result": [:]]
            case "directory", "sync", "turns":
                return ["type": "result", "host": .string(host), "id": id, "result": try! SyncFixtures.result(call, frame["args"] ?? [:])]
            default: return ["type": "error", "host": .string(host), "id": id, "error": .string("Unknown remote control call: \(call)")]
            }
        }
    }

    static let hostsFrame: JSONValue = try! Fixtures.json("relay_hosts.json")
}

/// Settles quickly in tests. The connect deadline stays long, so a loaded
/// machine never meets it; tests of the deadline move a `ManualClock`.
let fastTiming: RelayTiming = {
    var timing = RelayTiming()
    timing.connectTimeout = .seconds(20)
    timing.firstBackoff = .milliseconds(5)
    timing.maxBackoff = .milliseconds(20)
    timing.pingEvery = .milliseconds(30)
    timing.pongTimeout = .milliseconds(50)
    return timing
}()

let storeTiming: RelayTiming = {
    var timing = RelayTiming()
    timing.firstBackoff = .milliseconds(5)
    timing.maxBackoff = .milliseconds(20)
    return timing
}()

/// A client on `fastTiming` whose timers run on `clock`: its connect
/// timeout, backoff, pings and pong timeouts fire only when the test moves
/// the clock past them, never because the machine is slow.
func makeRelay(_ opener: ScriptedOpener, clock: ManualClock = ManualClock()) -> RelayClient {
    RelayClient(
        connector: opener, timing: fastTiming, sleep: { try await clock.sleep(for: $0) },
        now: { clock.instant })
}

/// A clock the test moves by hand, for a client's `sleep`: a sleep ends once
/// the test has advanced the clock past its end, and throws
/// `CancellationError` if its task is cancelled first.
final class ManualClock: @unchecked Sendable {
    private struct Sleeper {
        let end: Duration
        let length: Duration
        let continuation: CheckedContinuation<Void, any Error>
    }

    private let lock = NSLock()
    private let origin = ContinuousClock.now
    private var now = Duration.zero
    private var sleepers: [UUID: Sleeper] = [:]

    /// The clock's time, for a client's `now`.
    var instant: ContinuousClock.Instant { lock.withLock { origin.advanced(by: now) } }

    /// How long each sleep under way was asked to last.
    var sleeping: [Duration] { lock.withLock { sleepers.values.map(\.length) } }

    func sleep(for length: Duration) async throws {
        let id = UUID()
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, any Error>) in
                let ready: Result<Void, any Error>? = lock.withLock {
                    if Task.isCancelled { return .failure(CancellationError()) }
                    if length <= .zero { return .success(()) }
                    sleepers[id] = Sleeper(end: now + length, length: length, continuation: continuation)
                    return nil
                }
                if let ready { continuation.resume(with: ready) }
                Changes.shared.record()
            }
        } onCancel: {
            let sleeper = lock.withLock { sleepers.removeValue(forKey: id) }
            sleeper?.continuation.resume(throwing: CancellationError())
            Changes.shared.record()
        }
    }

    /// Moves the clock on by `length`, ending every sleep due by then.
    func advance(by length: Duration) {
        let due: [Sleeper] = lock.withLock {
            now += length
            let due = sleepers.filter { $0.value.end <= now }
            for id in due.keys { sleepers[id] = nil }
            return Array(due.values)
        }
        Changes.shared.record()
        for sleeper in due { sleeper.continuation.resume() }
    }
}

/// Changes a test can wait for besides an observable store's own: each
/// fake a test reads records one after it changes, and `eventually` reads
/// its condition again on each.
final class Changes: @unchecked Sendable {
    static let shared = Changes()

    private let lock = NSLock()
    private var count = 0
    private var waiters: [UUID: CheckedContinuation<Void, Never>] = [:]
    private var watching: [CheckedContinuation<Void, Never>] = []

    /// How many changes have been recorded.
    var seen: Int { lock.withLock { count } }

    /// Records a change and wakes every wait for one.
    func record() {
        let woken: [CheckedContinuation<Void, Never>] = lock.withLock {
            count += 1
            defer { waiters = [:] }
            return Array(waiters.values)
        }
        for waiter in woken { waiter.resume() }
    }

    /// Returns once more than `seen` changes have been recorded: at once if
    /// one already was, so a change made while a condition was being read is
    /// never missed. Also returns when its task is cancelled, as a suite's
    /// time limit does.
    func next(after seen: Int) async {
        let id = UUID()
        await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                let (ready, watchers): (Bool, [CheckedContinuation<Void, Never>]) = lock.withLock {
                    guard count == seen, !Task.isCancelled else { return (true, []) }
                    waiters[id] = continuation
                    defer { watching = [] }
                    return (false, watching)
                }
                if ready { continuation.resume() }
                for watcher in watchers { watcher.resume() }
            }
        } onCancel: {
            lock.withLock { waiters.removeValue(forKey: id) }?.resume()
        }
    }

    /// Returns once a wait is waiting for the next change: for tests of the
    /// wait itself, on a `Changes` of their own.
    func someoneWaits() async {
        await withCheckedContinuation { continuation in
            let ready: Bool = lock.withLock {
                guard waiters.isEmpty else { return true }
                watching.append(continuation)
                return false
            }
            if ready { continuation.resume() }
        }
    }
}

/// Waits until `condition` holds. It reads the condition again each time
/// something it read changes: a property of an observable store, through
/// observation tracking, or a fake here, through `Changes`. It never polls
/// and has no deadline, so a slow machine only makes it later; a condition
/// that never holds is ended by its suite's time limit, which cancels the
/// wait: it then returns false, so the call's own expectation fails too. The
/// count of changes is taken before the condition is read, so a change made
/// while it is read wakes the wait at once. Observation tracking reports a
/// change before the new value is stored; that is safe only because every
/// observable model read here is main-actor isolated, as this wait is, so
/// the wait reads again only once the setter has finished. Keep it so.
@MainActor
func eventually(on changes: Changes = .shared, _ condition: @MainActor () -> Bool) async -> Bool {
    while !Task.isCancelled {
        let seen = changes.seen
        let holds = withObservationTracking({ condition() }, onChange: { changes.record() })
        if holds { return true }
        await changes.next(after: seen)
    }
    return false
}

/// Waits until `condition` holds, reading it again after each change a fake
/// records, or a client publishes once `forwardUpdates` passes its updates
/// on. A client's state is its actor's own, which observation tracking cannot
/// see; reading it waits for the actor, so a read after an update sees all
/// the change that published it did. No polling and no deadline, as
/// `eventually`.
func settled(_ condition: @Sendable () async -> Bool) async -> Bool {
    while !Task.isCancelled {
        let seen = Changes.shared.seen
        if await condition() { return true }
        await Changes.shared.next(after: seen)
    }
    return false
}

/// Records a change for each update `client` publishes, for `settled`. A
/// client's updates have one reader: call this once, before anything else
/// reads them, and cancel the task at the end.
func forwardUpdates(of client: RelayClient) -> Task<Void, Never> {
    Task {
        for await _ in client.updates { Changes.shared.record() }
    }
}

/// What ends a test that is stuck on a thread rather than in a wait, which a
/// suite's time limit cannot do: the same minute as that limit, so it never
/// ends a test the time limit would let finish.
let hangGuard: Duration = .seconds(60)

/// A task that did not end within the time a test gave it.
struct TimedOut: Error {}

/// `task`'s value, at most `limit` after asking. Past it the task is
/// cancelled and `TimedOut` thrown, whatever the cancelled task returns, so
/// a test fails within `limit` rather than hangs.
func bounded<T: Sendable>(_ task: Task<T, any Error>, within limit: Duration = .seconds(5)) async throws -> T {
    let fired = Fired()
    let timer = Task {
        try await Task.sleep(for: limit)
        fired.set()
        task.cancel()
    }
    defer { timer.cancel() }
    let result = await task.result
    if fired.value { throw TimedOut() }
    return try result.get()
}

/// The same for a task that cannot fail.
func bounded<T: Sendable>(_ task: Task<T, Never>, within limit: Duration = .seconds(5)) async throws -> T {
    let fired = Fired()
    let timer = Task {
        try await Task.sleep(for: limit)
        fired.set()
        task.cancel()
    }
    defer { timer.cancel() }
    let value = await task.value
    if fired.value { throw TimedOut() }
    return value
}

private final class Fired: @unchecked Sendable {
    private let lock = NSLock()
    private var fired = false
    func set() { lock.withLock { fired = true } }
    var value: Bool { lock.withLock { fired } }
}
