import Foundation
import Testing

@testable import RiverPilotKit

/// `RelayClient` over a connection that keeps itself alive (`.transport`,
/// an Iroh session), beside the `.pinged` one of the `wss://` path.
@Suite(.timeLimit(.minutes(1)))
struct RelayTransportTests {
    @Test(arguments: [Liveness.pinged, .transport])
    func onlyAPingedDialHasTheClientsDeadline(liveness: Liveness) async throws {
        let clock = ManualClock()
        let sleepCalls = SleepCounter()
        let connector = GateConnector(liveness: liveness)
        let relay = RelayClient(
            connector: connector,
            sleep: {
                sleepCalls.record()
                try await clock.sleep(for: $0)
            },
            now: { clock.instant })
        var updates = relay.updates.makeAsyncIterator()
        await relay.start()
        var dials = connector.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        let deadline = RelayTiming().connectTimeout
        if liveness == .pinged {
            try #require(await eventually { clock.sleeping.contains(deadline) })
            clock.advance(by: .seconds(3_600))
            #expect(await updates.next() == .state(.offline(RelayError.connectTimedOut(seconds: 15).localizedDescription)))
            #expect(await eventually { connector.cancellations == 1 })
            await relay.close()
        } else {
            // A transport dial outlives any deadline the client could have set.
            #expect(await relay.state == .connecting)
            #expect(!clock.sleeping.contains(deadline))
            clock.advance(by: .seconds(3_600))
            #expect(connector.cancellations == 0)
            #expect(await relay.state == .connecting)
            dial.succeed(ScriptedSocket(liveness: .transport))
            #expect(await updates.next() == .state(.open))
            await relay.close()
            #expect(sleepCalls.value == 0, "a transport dial never schedules a client deadline")
        }
    }

    @Test(arguments: [Liveness.pinged, .transport])
    func onlyAPingedConnectionIsPinged(liveness: Liveness) async throws {
        let clock = ManualClock()
        let sleepCalls = SleepCounter()
        let connector = TransportConnector(liveness: liveness)
        let socket = ScriptedSocket(liveness: liveness)
        connector.enqueue(socket)
        let relay = RelayClient(
            connector: connector,
            sleep: {
                sleepCalls.record()
                try await clock.sleep(for: $0)
            },
            now: { clock.instant })
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        if liveness == .pinged {
            try #require(await eventually { clock.sleeping.contains(RelayTiming().pingEvery) })
            clock.advance(by: RelayTiming().pingEvery)
            #expect(await eventually { socket.pings == 1 })
            await relay.close()
        } else {
            socket.deliver(FakeHost.hostsFrame)
            #expect(await updates.next() == .hosts(try Fixtures.hosts()))
            #expect(!clock.sleeping.contains(RelayTiming().pingEvery))
            clock.advance(by: RelayTiming().pingEvery)
            await relay.close()
            #expect(clock.sleeping.isEmpty, "nothing of the client's runs on a clock")
            #expect(sleepCalls.value == 0, "a transport connection never starts a client pinger")
            #expect(socket.pings == 0)
        }
    }

    @Test func aResumeThatKeepsTheConnectionChangesNothing() async throws {
        let connector = TransportConnector()
        let socket = ScriptedSocket(liveness: .transport)
        socket.responder = FakeHost.responder()
        connector.enqueue(socket)
        let relay = RelayClient(connector: connector, timing: storeTiming)
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        await relay.reconnectNow()
        var resumes = connector.resumes.makeAsyncIterator()
        let resume = try #require(await resumes.next())
        #expect(resume.connection === socket)
        for _ in 0..<20 { await relay.reconnectNow() }
        resume.keep()
        _ = try await relay.call(host: Fixtures.mac, "snapshot")
        #expect(connector.resumeCount == 1, "foreground and path hints coalesce into one resume")
        #expect(connector.attempts == 1)
        #expect(socket.pings == 0, "a transport connection is never pinged by the client")
        #expect(!socket.isClosed)
        #expect(await relay.state == .open)
        await relay.close()
    }

    @Test func aFreshDialThatWinsReplacesTheConnectionAsAReconnect() async throws {
        let connector = TransportConnector()
        let old = ScriptedSocket(liveness: .transport)
        let fresh = ScriptedSocket(liveness: .transport)
        fresh.responder = FakeHost.responder()
        connector.enqueue(old)
        let relay = RelayClient(connector: connector, timing: storeTiming)
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        let pending = Task { try await relay.call(host: Fixtures.mac, "snapshot") }
        await old.waitForSent(1)

        await relay.reconnectNow()
        var resumes = connector.resumes.makeAsyncIterator()
        let resume = try #require(await resumes.next())
        // The connector closes the loser before it answers: its end waits
        // for the outcome, which carries the winner.
        old.end(RelayError.closed)
        let deadline = ContinuousClock.now + .seconds(5)
        while await !relay.holdsAnEndForTheResume, ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(5))
        }
        #expect(await relay.holdsAnEndForTheResume, "the old connection's end waits for the resume")
        resume.replace(with: fresh)

        #expect(await updates.next() == .state(.connecting), "no offline between the two")
        #expect(await updates.next() == .state(.open))
        await #expect(throws: RelayError.connectionLost(call: "snapshot", host: Fixtures.mac)) {
            _ = try await pending.value
        }
        _ = try await relay.call(host: Fixtures.mac, "snapshot")
        #expect(fresh.sentFrames.count == 1, "calls go to the connection that won")
        #expect(old.isClosed)
        #expect(connector.attempts == 1, "the winner came from the resume, not a new connect")
        fresh.deliver(FakeHost.hostsFrame)
        #expect(await updates.next() == .hosts(try Fixtures.hosts()))
        await relay.close()
    }

    @Test func aResultThatComesAfterTheClientClosedIsClosedAndDiscarded() async throws {
        let connector = TransportConnector()
        let old = ScriptedSocket(liveness: .transport)
        connector.enqueue(old)
        let relay = RelayClient(connector: connector, timing: storeTiming)
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        await relay.reconnectNow()
        var resumes = connector.resumes.makeAsyncIterator()
        let resume = try #require(await resumes.next())
        await relay.close()
        #expect(await eventually { connector.resumeCancellations == 1 }, "closing the client cancels the resume")
        let late = ScriptedSocket(liveness: .transport)
        resume.replace(with: late)
        #expect(await eventually { late.isClosed }, "a late winner is closed, never adopted")
        await #expect(throws: RelayError.notConnected(call: "snapshot", host: Fixtures.mac)) {
            _ = try await relay.call(host: Fixtures.mac, "snapshot")
        }
    }

    @Test func aResumeThatGetsNowhereDropsTheConnectionAndRetries() async throws {
        let clock = ManualClock()
        let connector = TransportConnector()
        let old = ScriptedSocket(liveness: .transport)
        let next = ScriptedSocket(liveness: .transport)
        connector.enqueue(old)
        let relay = RelayClient(
            connector: connector, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant }, jitter: { 1 })
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        await relay.reconnectNow()
        var resumes = connector.resumes.makeAsyncIterator()
        let resume = try #require(await resumes.next())
        resume.fail(URLError(.timedOut))
        guard case .state(.offline) = await updates.next() else {
            Issue.record("expected offline once the resume got nowhere")
            await relay.close()
            return
        }
        #expect(old.isClosed)
        connector.enqueue(next)
        try #require(await eventually { clock.sleeping.contains(RelayTiming().firstBackoff) })
        clock.advance(by: RelayTiming().firstBackoff)
        #expect(await updates.next() == .state(.connecting))
        #expect(await updates.next() == .state(.open))
        await relay.close()
    }

    @Test func aRefusalFromTheResumeStopsRetrying() async throws {
        let connector = TransportConnector()
        connector.enqueue(ScriptedSocket(liveness: .transport))
        let relay = RelayClient(connector: connector, timing: storeTiming)
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        await relay.reconnectNow()
        var resumes = connector.resumes.makeAsyncIterator()
        let resume = try #require(await resumes.next())
        resume.fail(DirectRefusal(code: Direct.closeNotPaired, reason: Direct.Reason.revoked))
        guard case .state(.offline) = await updates.next() else {
            Issue.record("expected offline")
            await relay.close()
            return
        }
        #expect(await !relay.isRetryScheduled, "removed: no retry until the user asks")
        await relay.close()
    }

    @Test(arguments: [Liveness.pinged, .transport])
    func aRiverPilotRestartingIsRedialledAtOnceButNotInALoop(liveness: Liveness) async throws {
        let clock = ManualClock()
        let connector = TransportConnector(liveness: liveness)
        let sockets = (0..<3).map { _ in ScriptedSocket(liveness: liveness) }
        for socket in sockets { connector.enqueue(socket) }
        var timing = RelayTiming()
        timing.pingEvery = .seconds(3_600)
        let relay = RelayClient(
            connector: connector, timing: timing, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant },
            jitter: { 1 })
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        let restarting = DirectRefusal(code: Direct.closeRestarting, reason: "")
        sockets[0].end(restarting)
        #expect(await updates.next() == .state(.offline("River Pilot is restarting or updating.")))
        #expect(await updates.next() == .state(.connecting), "redialled without waiting out a backoff")
        #expect(await updates.next() == .state(.open))
        #expect(connector.attempts == 2)

        // The same close straight after: the backoff applies, as to any
        // connection that did not last.
        sockets[1].end(restarting)
        #expect(await updates.next() == .state(.offline("River Pilot is restarting or updating.")))
        try #require(await eventually { clock.sleeping.contains(.seconds(1)) })
        #expect(connector.attempts == 2)
        clock.advance(by: .seconds(1))
        #expect(await updates.next() == .state(.connecting))
        #expect(await updates.next() == .state(.open))
        #expect(connector.attempts == 3)
        await relay.close()
    }
}

/// A connector whose dials the test ends, one by one.
private final class GateConnector: RiverPilotConnector, @unchecked Sendable {
    struct Dial: Sendable {
        let continuation: AsyncThrowingStream<any RiverPilotConnection, any Error>.Continuation

        func succeed(_ connection: any RiverPilotConnection) {
            continuation.yield(connection)
            continuation.finish()
        }
    }

    let liveness: Liveness
    let dials: AsyncStream<Dial>
    private let started: AsyncStream<Dial>.Continuation
    private let lock = NSLock()
    private var cancelled = 0

    init(liveness: Liveness) {
        self.liveness = liveness
        (dials, started) = AsyncStream.makeStream()
    }

    var cancellations: Int { lock.withLock { cancelled } }

    func connect() async throws -> any RiverPilotConnection {
        let (stream, continuation) = AsyncThrowingStream<any RiverPilotConnection, any Error>.makeStream()
        started.yield(Dial(continuation: continuation))
        do {
            var iterator = stream.makeAsyncIterator()
            guard let connection = try await iterator.next() else { throw CancellationError() }
            return connection
        } catch {
            if Task.isCancelled {
                lock.withLock { cancelled += 1 }
                Changes.shared.record()
            }
            throw error
        }
    }
}

/// A connector as the Iroh one is: it hands out sockets in order, and the
/// test answers each resume (keep, a fresh connection, or a failure). A
/// resume records its cancellation but ends only when the test answers it,
/// as a result that comes late does.
private final class TransportConnector: RiverPilotConnector, @unchecked Sendable {
    final class Resume: @unchecked Sendable {
        let connection: any RiverPilotConnection
        private let lock = NSLock()
        private var continuation: CheckedContinuation<(any RiverPilotConnection)?, any Error>?
        private var answer: Result<(any RiverPilotConnection)?, any Error>?

        init(connection: any RiverPilotConnection) { self.connection = connection }

        func wait() async throws -> (any RiverPilotConnection)? {
            try await withCheckedThrowingContinuation { continuation in
                let ready: Result<(any RiverPilotConnection)?, any Error>? = lock.withLock {
                    if let answer { return answer }
                    self.continuation = continuation
                    return nil
                }
                if let ready { continuation.resume(with: ready) }
            }
        }

        func keep() { answer(.success(nil)) }
        func replace(with fresh: any RiverPilotConnection) { answer(.success(fresh)) }
        func fail(_ error: any Error) { answer(.failure(error)) }

        private func answer(_ result: Result<(any RiverPilotConnection)?, any Error>) {
            let waiting: CheckedContinuation<(any RiverPilotConnection)?, any Error>? = lock.withLock {
                answer = result
                defer { continuation = nil }
                return continuation
            }
            waiting?.resume(with: result)
        }
    }

    let liveness: Liveness
    let resumes: AsyncStream<Resume>
    private let started: AsyncStream<Resume>.Continuation
    private let lock = NSLock()
    private var sockets: [ScriptedSocket] = []
    private var attemptCount = 0
    private var resumeCalls = 0
    private var resumeCancels = 0

    init(liveness: Liveness = .transport) {
        self.liveness = liveness
        (resumes, started) = AsyncStream.makeStream()
    }

    var attempts: Int { lock.withLock { attemptCount } }
    var resumeCount: Int { lock.withLock { resumeCalls } }
    var resumeCancellations: Int { lock.withLock { resumeCancels } }

    func enqueue(_ socket: ScriptedSocket) {
        lock.withLock { sockets.append(socket) }
    }

    func connect() async throws -> any RiverPilotConnection {
        let next: ScriptedSocket? = lock.withLock {
            attemptCount += 1
            return sockets.isEmpty ? nil : sockets.removeFirst()
        }
        Changes.shared.record()
        guard let next else { throw URLError(.cannotConnectToHost) }
        return next
    }

    func resume(_ connection: any RiverPilotConnection) async throws -> (any RiverPilotConnection)? {
        let resume = Resume(connection: connection)
        lock.withLock { resumeCalls += 1 }
        Changes.shared.record()
        started.yield(resume)
        return try await withTaskCancellationHandler {
            try await resume.wait()
        } onCancel: {
            lock.withLock { resumeCancels += 1 }
            Changes.shared.record()
        }
    }
}

private final class SleepCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0

    func record() { lock.withLock { count += 1 } }
    var value: Int { lock.withLock { count } }
}
