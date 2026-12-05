import Foundation
import Testing

@testable import RiverPilotKit

/// A hang guard only: it names a test whose wait never ends instead of
/// letting it run to the CI job's timeout; a minute is Swift Testing's
/// smallest time limit.
@Suite(.timeLimit(.minutes(1)))
struct RelayClientTests {
    @Test func waitsForColdConnectionAndRejectsClosedClient() async throws {
        let opener = ScriptedOpener()
        opener.failures = 1
        opener.enqueue(ScriptedSocket())
        let clock = ManualClock()
        let relay = makeRelay(opener, clock: clock)
        async let connected: Void = relay.waitUntilConnected()
        try #require(await eventually { opener.attempts == 1 && clock.sleeping.contains { $0 <= fastTiming.maxBackoff } })
        clock.advance(by: fastTiming.maxBackoff)
        try await connected
        #expect(await relay.state == .open)
        #expect(opener.attempts == 2)
        await relay.close()
        await #expect(throws: RelayError.closed) {
            try await relay.waitUntilConnected()
        }
    }

    @Test func connectionWaitIsBounded() async throws {
        let clock = ManualClock()
        var timing = fastTiming
        timing.connectTimeout = .seconds(15)
        let relay = RelayClient(
            connector: ScriptedOpener(), timing: timing, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant })
        let wait = Task { try await relay.waitUntilConnected() }
        // The wait ends at its deadline as the clock tells it, not before.
        try #require(await eventually {
            clock.sleeping.contains(timing.connectTimeout) && clock.sleeping.contains { $0 <= timing.maxBackoff }
        })
        clock.advance(by: timing.connectTimeout - .milliseconds(1))
        #expect(await relay.state != .open)
        clock.advance(by: .milliseconds(1))
        await #expect(throws: RelayError.connectTimedOut(seconds: 15)) {
            try await wait.value
        }
        await relay.close()
    }

    @Test func aWaitForTheConnectionEndsWhenItOpensOrTheClientCloses() async throws {
        let clock = ManualClock()
        let opener = ControlledOpener()
        let relay = RelayClient(connector: opener, sleep: { try await clock.sleep(for: $0) })
        let opened = Task { try await relay.waitUntilConnected() }
        var attempts = opener.openings.makeAsyncIterator()
        let opening = try #require(await attempts.next())
        opening.succeed(ScriptedSocket())
        try await opened.value
        #expect(await relay.state == .open)
        await relay.close()

        let second = RelayClient(connector: ControlledOpener(), sleep: { try await clock.sleep(for: $0) })
        let closed = Task { try await second.waitUntilConnected() }
        try #require(await eventually { clock.sleeping.contains(RelayTiming().connectTimeout) })
        await second.close()
        await #expect(throws: RelayError.closed) { try await closed.value }
    }

    @Test func matchesResultsById() async throws {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = FakeHost.responder()
        opener.enqueue(socket)
        let relay = makeRelay(opener)
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        socket.deliver(FakeHost.hostsFrame)
        #expect(await updates.next() == .hosts(try Fixtures.hosts()))

        let result = try await relay.call(host: Fixtures.mac, "snapshot")
        #expect(result["capabilities"]?["questionBatches"]?.boolValue == true)
        let sent = socket.sentFrames
        #expect(sent.count == 1 && sent[0]["call"]?.stringValue == "snapshot" && sent[0]["id"] == 1)

        await #expect(throws: RelayError.hostError(call: "act", host: Fixtures.mac, message: "act failed on purpose")) {
            socket.responder = FakeHost.responder(failing: ["act"])
            _ = try await relay.call(host: Fixtures.mac, "act", args: ["action": Action.stop(threadId: "t").json])
        }
        await relay.close()
    }

    @Test(arguments: ["Too many calls at once; try again", "This River Pilot is mac; it does not serve host mini"])
    func daemonErrorsKeepActionOutcomeUnknown(message: String) async throws {
        let socket = ScriptedSocket()
        let opener = ScriptedOpener()
        opener.enqueue(socket)
        let relay = makeRelay(opener)
        try await relay.waitUntilConnected()
        let call = Task { try await relay.call(host: Fixtures.mac, "act", args: ["action": Action.stop(threadId: Fixtures.ship).json]) }
        try #require(await eventually { !socket.sentFrames.isEmpty })
        let frame = try #require(socket.sentFrames.first)
        socket.deliver(["type": "error", "host": .string(Fixtures.mac), "id": frame["id"]!, "error": .string(message)])
        do {
            _ = try await call.value
            Issue.record("The interrupted host call succeeded")
        } catch {
            #expect(error as? RelayError == .hostError(call: "act", host: Fixtures.mac, message: message))
            #expect(ActionOutcome(error: error) == .unknown)
        }
        #expect(await relay.state == .open)
        #expect(socket.sentFrames.count == 1)
        await relay.close()
    }

    /// Moves `clock` on by `length`, ten seconds at a time. Before each step
    /// the client is idle: its pinger sleeps and no ping is waiting for its
    /// pong, so a step never ends a pong's wait that a ping already answered.
    private func advance(_ clock: ManualClock, by length: Duration, timing: RelayTiming = RelayTiming()) async throws {
        var moved = Duration.zero
        while moved < length {
            try #require(await eventually { clock.sleeping.contains(timing.pingEvery) && !clock.sleeping.contains(timing.pongTimeout) })
            clock.advance(by: .seconds(10))
            moved += .seconds(10)
        }
    }

    @Test func aCallWaitsForItsAnswerAsLongAsTheSocketAnswersPings() async throws {
        let clock = ManualClock()
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        opener.enqueue(socket)
        let relay = RelayClient(connector: opener, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant })
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        let call = Task { try await relay.call(host: "h", "snapshot") }
        await socket.waitForSent(1)
        // Well past the minute a call once had: the host is slow, and the
        // socket answers every ping meanwhile.
        try await advance(clock, by: .seconds(90))
        try #require(await eventually { socket.pings >= 4 })
        #expect(await relay.state == .open)
        let id = try #require(socket.sentFrames.first?["id"])
        socket.deliver(["type": "result", "host": "h", "id": id, "result": ["late": true]])
        #expect(try await call.value["late"]?.boolValue == true)

        // The same call on a socket that stops answering fails within a
        // ping and its pong's wait.
        socket.pingStalls = true
        let stalled = Task { try await relay.call(host: "h", "snapshot") }
        await socket.waitForSent(2)
        try #require(await eventually { clock.sleeping.contains(RelayTiming().pingEvery) })
        clock.advance(by: RelayTiming().pingEvery)
        try #require(await eventually { clock.sleeping.contains(RelayTiming().pongTimeout) })
        clock.advance(by: RelayTiming().pongTimeout)
        await #expect(throws: RelayError.connectionLost(call: "snapshot", host: "h")) {
            _ = try await stalled.value
        }
        await relay.close()
    }

    @Test func callsFailWhenTheSocketDrops() async throws {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        opener.enqueue(socket)
        let relay = makeRelay(opener)
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        async let dropped: Void = {
            await socket.waitForSent(1)
            socket.drop()
        }()
        await #expect(throws: RelayError.connectionLost(call: "snapshot", host: "h")) {
            _ = try await relay.call(host: "h", "snapshot")
        }
        _ = await dropped
        await relay.close()
    }

    @Test func reconnectsWithBackoffAndResendsHostsAfterARestart() async throws {
        let opener = ScriptedOpener()
        let first = ScriptedSocket()
        let second = ScriptedSocket()
        opener.enqueue(first)
        opener.failures = 0
        let clock = ManualClock()
        let relay = makeRelay(opener, clock: clock)
        /// Moves the clock past the backoff under way, once it is.
        func backOff() async throws {
            try #require(await eventually { clock.sleeping.contains { $0 <= fastTiming.maxBackoff } })
            clock.advance(by: fastTiming.maxBackoff)
        }
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        first.deliver(FakeHost.hostsFrame)
        #expect(await updates.next() == .hosts(try Fixtures.hosts()))

        opener.failures = 2
        opener.enqueue(second)
        first.drop()
        #expect(await updates.next() == .state(.offline(RelayError.closed.localizedDescription)))
        #expect(await relay.hosts == (try Fixtures.hosts()))
        for _ in 0..<2 {
            try await backOff()
            #expect(await updates.next() == .state(.connecting))
            guard case .state(.offline(let reason)) = await updates.next() else {
                Issue.record("expected offline after a failed retry")
                await relay.close()
                return
            }
            #expect(reason.contains("Tailscale"))
        }
        try await backOff()
        #expect(await updates.next() == .state(.connecting))
        #expect(await updates.next() == .state(.open))
        #expect(opener.attempts == 4)

        second.deliver(FakeHost.hostsFrame)
        #expect(await updates.next() == .hosts(try Fixtures.hosts()))
        await #expect(throws: Never.self) {
            second.responder = FakeHost.responder()
            _ = try await relay.call(host: Fixtures.mac, "snapshot")
        }
        await relay.close()
    }

    @Test func failedPingsDropTheConnection() async throws {
        let opener = ScriptedOpener()
        let first = ScriptedSocket()
        first.pingFails = true
        let second = ScriptedSocket()
        opener.enqueue(first)
        opener.enqueue(second)
        let clock = ManualClock()
        let relay = makeRelay(opener, clock: clock)
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        try #require(await eventually { clock.sleeping.contains(fastTiming.pingEvery) })
        clock.advance(by: fastTiming.pingEvery)
        guard case .state(.offline) = await updates.next() else {
            Issue.record("expected offline after a failed ping")
            await relay.close()
            return
        }
        try #require(await eventually { clock.sleeping.contains { $0 <= fastTiming.maxBackoff } })
        clock.advance(by: fastTiming.maxBackoff)
        #expect(await updates.next() == .state(.connecting))
        #expect(await updates.next() == .state(.open))
        #expect(first.pings == 1)
        #expect(second.pings >= 0)
        await relay.close()
    }

    @Test func missingPongsCloseTheStalledSocketAndReconnect() async throws {
        let opener = ScriptedOpener()
        let first = ScriptedSocket()
        first.pingStalls = true
        let second = ScriptedSocket()
        second.responder = FakeHost.responder()
        opener.enqueue(first)
        opener.enqueue(second)
        let clock = ManualClock()
        let relay = makeRelay(opener, clock: clock)
        try await relay.waitUntilConnected()
        try #require(await eventually { clock.sleeping.contains(fastTiming.pingEvery) })
        clock.advance(by: fastTiming.pingEvery)
        try #require(await eventually { first.pings == 1 && clock.sleeping.contains(fastTiming.pongTimeout) })
        clock.advance(by: fastTiming.pongTimeout)
        try #require(await eventually { clock.sleeping.contains { $0 <= fastTiming.maxBackoff } })
        clock.advance(by: fastTiming.maxBackoff)
        try await relay.waitUntilConnected()
        #expect(opener.attempts == 2)
        _ = try await relay.call(host: Fixtures.mac, "snapshot")
        #expect(second.sentFrames.count == 1)
        await relay.close()
    }

    @Test func reconnectNowSkipsTheBackoff() async throws {
        let opener = ScriptedOpener()
        opener.failures = 1_000
        // The client's timers run on a clock no one moves: the backoff stays
        // pending until `reconnectNow` skips it, and no timeout fires.
        let clock = ManualClock()
        let relay = RelayClient(
            connector: opener,
            timing: {
                var timing = fastTiming
                timing.firstBackoff = .seconds(60)
                timing.maxBackoff = .seconds(60)
                return timing
            }(), sleep: { try await clock.sleep(for: $0) }, now: { clock.instant })
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        guard case .state(.offline) = await updates.next() else {
            Issue.record("expected offline")
            return
        }
        #expect(opener.attempts == 1)
        opener.failures = 0
        opener.enqueue(ScriptedSocket())
        await relay.reconnectNow()
        #expect(await updates.next() == .state(.connecting))
        #expect(await updates.next() == .state(.open))
        #expect(opener.attempts == 2)
        await relay.close()
    }

    @Test func shortLivedHandshakesKeepBackoffUntilAStableConnection() async throws {
        let opener = ScriptedOpener()
        let clock = BackoffClock()
        let sockets = (0..<8).map { _ in ScriptedSocket() }
        for socket in sockets { opener.enqueue(socket) }
        var timing = RelayTiming()
        timing.pingEvery = .seconds(3_600)
        let relay = RelayClient(connector: opener, timing: timing,
            sleep: { try await clock.sleep($0) }, now: { clock.now }, jitter: { 1 })
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        var backoffs = clock.backoffs.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        let expected: [Duration] = [.milliseconds(500), .seconds(1), .seconds(2), .seconds(4), .seconds(8), .seconds(10)]
        for (index, delay) in expected.enumerated() {
            sockets[index].drop()
            #expect(await updates.next() == .state(.offline(RelayError.closed.localizedDescription)))
            let backoff = try #require(await backoffs.next())
            #expect(backoff.delay == delay)
            #expect(opener.attempts == index + 1)
            await relay.start()
            #expect(opener.attempts == index + 1, "start must not bypass backoff")
            backoff.resume()
            #expect(await updates.next() == .state(.connecting))
            #expect(await updates.next() == .state(.open))
        }

        clock.advance(by: timing.stableConnection)
        sockets[6].drop()
        #expect(await updates.next() == .state(.offline(RelayError.closed.localizedDescription)))
        let backoff = try #require(await backoffs.next())
        #expect(backoff.delay == timing.firstBackoff)
        backoff.resume()
        #expect(await updates.next() == .state(.connecting))
        #expect(await updates.next() == .state(.open))
        #expect(opener.attempts == 8)
        await relay.close()
    }

    @Test func reconnectNowDoesNotReplaceAHealthySocket() async throws {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = FakeHost.responder()
        opener.enqueue(socket)
        let relay = makeRelay(opener)
        try await relay.waitUntilConnected()
        for _ in 0..<100 {
            await relay.reconnectNow()
            await relay.start()
        }
        #expect(opener.attempts == 1)
        #expect(await relay.state == .open)
        try await socket.ping()
        _ = try await relay.call(host: Fixtures.mac, "snapshot")
        await relay.close()
    }

    @Test func reconnectHintsCoalesceAStalledProbeAndRecoverBeforeHeartbeat() async throws {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.pingStalls = true
        opener.enqueue(socket)
        opener.enqueue(ScriptedSocket())
        let clock = BackoffClock()
        var timing = RelayTiming()
        timing.pingEvery = .seconds(3_600)
        let relay = RelayClient(connector: opener, timing: timing,
            sleep: { try await clock.sleep($0) }, now: { clock.now }, jitter: { 1 })
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        var timers = clock.backoffs.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        let pending = Task { try await relay.call(host: Fixtures.mac, "snapshot") }
        await socket.waitForSent(1)

        await relay.reconnectNow()
        let timeout = try #require(await timers.next())
        #expect(timeout.delay == timing.pongTimeout)
        for _ in 0..<100 { await relay.reconnectNow() }
        #expect(await eventually { socket.pings == 1 })
        #expect(opener.attempts == 1)
        timeout.resume()
        guard case .state(.offline) = await updates.next() else {
            Issue.record("expected the stalled probe to disconnect")
            await relay.close()
            return
        }
        do {
            _ = try await pending.value
            Issue.record("expected the pending snapshot to fail on disconnect")
        } catch {
            #expect(error as? RelayError == .connectionLost(call: "snapshot", host: Fixtures.mac))
        }
        let retry = try #require(await timers.next())
        #expect(retry.delay == timing.firstBackoff)
        retry.resume()
        #expect(await updates.next() == .state(.connecting))
        #expect(await updates.next() == .state(.open))
        #expect(opener.attempts == 2)
        await relay.close()
    }

    @Test func reconnectNowDoesNotCancelAnOpeningHandshake() async throws {
        let opener = ControlledOpener()
        // A clock no one moves: the handshake cannot time out, however slow
        // the machine.
        let clock = ManualClock()
        let relay = RelayClient(connector: opener, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant })
        await relay.start()
        var attempts = opener.openings.makeAsyncIterator()
        var updates = relay.updates.makeAsyncIterator()
        let opening = try #require(await attempts.next())
        for _ in 0..<100 { await relay.reconnectNow() }
        #expect(opener.attempts == 1)
        #expect(opener.cancellations == 0)
        opening.succeed(ScriptedSocket())
        #expect(await updates.next() == .state(.open))
        await relay.close()
    }

    @Test func closeCancelsAnOpeningHandshakeWithoutRetrying() async throws {
        let opener = ControlledOpener()
        let clock = ManualClock()
        let relay = RelayClient(connector: opener, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant })
        await relay.start()
        var attempts = opener.openings.makeAsyncIterator()
        _ = try #require(await attempts.next())
        await relay.close()
        #expect(await eventually { opener.cancellations == 1 })
        #expect(opener.attempts == 1)
        await relay.reconnectNow()
        #expect(opener.attempts == 1)
    }

    @Test func handshakeTimeoutCancelsTheOpenerBeforeRetry() async throws {
        let opener = ControlledOpener()
        var timing = RelayTiming()
        timing.connectTimeout = .milliseconds(20)
        timing.firstBackoff = .seconds(60)
        timing.maxBackoff = .seconds(60)
        // The handshake times out when the test moves the clock past its
        // timeout, once the opener is waiting, never on its own.
        let clock = ManualClock()
        let relay = RelayClient(
            connector: opener, timing: timing, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant })
        await relay.start()
        var attempts = opener.openings.makeAsyncIterator()
        _ = try #require(await attempts.next())
        try #require(await eventually { clock.sleeping.contains(timing.connectTimeout) })
        clock.advance(by: timing.connectTimeout)
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.offline(RelayError.connectTimedOut(seconds: 0).localizedDescription)))
        #expect(opener.cancellations == 1)
        #expect(opener.attempts == 1)
        await relay.close()
    }

    @Test func reconnectNowPreservesBackoffAfterAnotherFailedAttempt() async throws {
        let opener = ScriptedOpener()
        let clock = BackoffClock()
        let relay = RelayClient(connector: opener,
            sleep: { try await clock.sleep($0) }, now: { clock.now }, jitter: { 1 })
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        var backoffs = clock.backoffs.makeAsyncIterator()
        guard case .state(.offline) = await updates.next() else {
            Issue.record("expected failed connection")
            await relay.close()
            return
        }
        #expect(await backoffs.next()?.delay == .milliseconds(500))
        await relay.reconnectNow()
        #expect(await updates.next() == .state(.connecting))
        guard case .state(.offline) = await updates.next() else {
            Issue.record("expected failed reconnect")
            await relay.close()
            return
        }
        #expect(await backoffs.next()?.delay == .seconds(1))
        #expect(opener.attempts == 2)
        await relay.close()
    }

    @Test func eventsPassThroughInOrder() async throws {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        opener.enqueue(socket)
        let relay = makeRelay(opener)
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        let frames = try Fixtures.json("events.json").arrayValue!
        for frame in frames { socket.deliver(frame) }
        for frame in frames {
            guard case .event(let host, let event, let payload) = await updates.next() else {
                Issue.record("expected an event")
                return
            }
            #expect(host == frame["host"]?.stringValue && event == frame["event"]?.stringValue && payload == frame["payload"])
        }
        await relay.close()
    }

    @Test func stateTransitionsWhileUpdateBufferIsFullNeverDeadlockOrReorderData() async throws {
        let opener = ScriptedOpener()
        let first = ScriptedSocket()
        let second = ScriptedSocket()
        opener.enqueue(first)
        opener.enqueue(second)
        let clock = ManualClock()
        let relay = makeRelay(opener, clock: clock)
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        for index in 1...10 {
            first.deliver(["type": "event", "host": "h1", "event": "n", "payload": .number(Double(index))])
        }
        try #require(await eventually { relay.bufferedUpdateCount == RelayClient.updateCapacity })

        // Drop connection 1 while 8 events sit unread (serve() is suspended
        // waiting for buffer space, so a ping detects the closed socket), then
        // advance past backoff so connection 2 opens and delivers hosts.
        first.drop()
        try #require(await eventually { clock.sleeping.contains(fastTiming.pingEvery) })
        clock.advance(by: fastTiming.pingEvery)
        try #require(await eventually { clock.sleeping.contains { $0 <= fastTiming.maxBackoff } })
        clock.advance(by: fastTiming.maxBackoff)
        try #require(await eventually { opener.attempts == 2 })
        try await relay.waitUntilConnected()
        second.deliver(FakeHost.hostsFrame)

        // All 8 buffered events from connection 1 arrive first, then the disconnect/open boundary, then hosts.
        for index in 1...RelayClient.updateCapacity {
            #expect(await updates.next() == .event(host: "h1", event: "n", payload: .number(Double(index))))
        }
        var sawOffline = false
        var sawOpen = false
        var sawHosts = false
        while !sawHosts, let update = await updates.next() {
            switch update {
            case .state(.offline):
                #expect(!sawHosts, "offline boundary arrives before connection 2's data")
                sawOffline = true
            case .state(.open):
                #expect(sawOffline && !sawHosts, "open arrives after offline and before connection 2's data")
                sawOpen = true
            case .hosts:
                #expect(sawOpen, "connection 2's hosts never overtakes the reconnect boundary")
                sawHosts = true
            default:
                break
            }
        }
        #expect(sawOffline && sawOpen && sawHosts)
        await relay.close()
    }

    @Test func unobservedStateTransitionsStayBounded() async throws {
        let opener = ScriptedOpener()
        opener.failures = 100
        let clock = ManualClock()
        let relay = makeRelay(opener, clock: clock)
        await relay.start()
        for attempt in 1..<12 {
            try #require(await eventually { opener.attempts == attempt && clock.sleeping.contains { $0 <= fastTiming.maxBackoff } })
            clock.advance(by: fastTiming.maxBackoff)
        }
        try #require(await eventually { opener.attempts >= 12 })
        #expect(relay.bufferedUpdateCount <= RelayClient.updateCapacity)
        await relay.close()
    }

    /// A connection superseded by `adopt` whose in-flight `receive()` still
    /// yields a buffered `.hosts` frame must not overwrite `RelayClient.hosts`
    /// or publish stale hosts to `updates`.
    @Test func aSupersededConnectionsBufferedHostsFrameCannotOverwriteHosts() async throws {
        let box = GatedReceiveBox()
        let exited = Signal()
        let connector = OneShotTransportConnector {
            GatedReceiveConnection(box: box, onDeinit: { exited.fire() })
        }
        let clock = ManualClock()
        let relay = RelayClient(
            connector: connector, timing: fastTiming, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant })
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        await box.waitUntilReceiving()

        // Adopt a fresh connection, superseding generation 1 while its `receive()` is still pending.
        let fresh = ScriptedSocket()
        let outcome = await relay.adopt(fresh)
        #expect(outcome == .adopted)
        #expect(await updates.next() == .state(.connecting))
        #expect(await updates.next() == .state(.open))

        let freshHosts = [HostInfo(id: "fresh-host", name: "Fresh Mac", protocolVersion: 1, version: "1.0")]
        fresh.deliver(["type": "hosts", "hosts": try JSONValue(encoding: freshHosts)])
        #expect(await updates.next() == .hosts(freshHosts))
        #expect(await relay.hosts == freshHosts)

        // Release generation 1's buffered `.hosts` frame and wait until its `serve()` task exits.
        let staleHosts = [HostInfo(id: "stale-host", name: "Stale Mac", protocolVersion: 1, version: "1.0")]
        let staleJSON = String(
            decoding: try JSONCoding.encoder.encode(
                ["type": "hosts", "hosts": try JSONValue(encoding: staleHosts)] as JSONValue),
            as: UTF8.self)
        box.deliver(staleJSON)
        await exited.wait()

        #expect(await relay.hosts == freshHosts, "superseded connection must not overwrite self.hosts")
        await relay.close()
        var trailing: [RelayUpdate] = []
        while let update = await updates.next() { trailing.append(update) }
        #expect(!trailing.contains(.hosts(staleHosts)), "superseded connection must not publish stale hosts")
    }
}

private final class Signal: @unchecked Sendable {
    private let lock = NSLock()
    private var fired = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    func fire() {
        let toWake: [CheckedContinuation<Void, Never>] = lock.withLock {
            guard !fired else { return [] }
            fired = true
            defer { waiters = [] }
            return waiters
        }
        for waiter in toWake { waiter.resume() }
    }

    func wait() async {
        await withCheckedContinuation { continuation in
            let ready: Bool = lock.withLock {
                if fired { return true }
                waiters.append(continuation)
                return false
            }
            if ready { continuation.resume() }
        }
    }
}

private final class GatedReceiveBox: @unchecked Sendable {
    private let lock = NSLock()
    private var receiver: CheckedContinuation<String, any Error>?
    private var queued: String?
    private var receivingWaiters: [CheckedContinuation<Void, Never>] = []
    private var receiving = false

    func receive() async throws -> String {
        try await withCheckedThrowingContinuation { continuation in
            let (ready, toWake): (String?, [CheckedContinuation<Void, Never>]) = lock.withLock {
                receiving = true
                let wake = receivingWaiters
                receivingWaiters = []
                if let frame = queued {
                    queued = nil
                    return (frame, wake)
                }
                receiver = continuation
                return (nil, wake)
            }
            for waiter in toWake { waiter.resume() }
            if let ready { continuation.resume(returning: ready) }
        }
    }

    func waitUntilReceiving() async {
        await withCheckedContinuation { continuation in
            let ready: Bool = lock.withLock {
                if receiving { return true }
                receivingWaiters.append(continuation)
                return false
            }
            if ready { continuation.resume() }
        }
    }

    func deliver(_ text: String) {
        let waiter: CheckedContinuation<String, any Error>? = lock.withLock {
            if let current = receiver {
                receiver = nil
                return current
            }
            queued = text
            return nil
        }
        waiter?.resume(returning: text)
    }
}

/// A `.transport` connection whose `receive()` awaits `box` and ignores
/// `close()`, modeling a frame already dequeued before `close()` ran.
private final class GatedReceiveConnection: RiverPilotConnection, @unchecked Sendable {
    private let box: GatedReceiveBox
    private let onDeinit: @Sendable () -> Void

    init(box: GatedReceiveBox, onDeinit: @escaping @Sendable () -> Void) {
        self.box = box
        self.onDeinit = onDeinit
    }

    deinit { onDeinit() }

    var liveness: Liveness { .transport }
    func send(_ text: String) async throws {}
    func receive() async throws -> String { try await box.receive() }
    func ping() async throws {}
    func close() {}
}

private final class OneShotTransportConnector: RiverPilotConnector, @unchecked Sendable {
    private let lock = NSLock()
    private var make: (@Sendable () -> any RiverPilotConnection)?

    init(_ make: @escaping @Sendable () -> any RiverPilotConnection) { self.make = make }

    var liveness: Liveness { .transport }

    func connect() async throws -> any RiverPilotConnection {
        let factory = lock.withLock {
            defer { make = nil }
            return make
        }
        guard let factory else { throw URLError(.cannotConnectToHost) }
        return factory()
    }
}

private final class BackoffClock: @unchecked Sendable {
    struct Backoff: Sendable {
        let delay: Duration
        let continuation: AsyncStream<Void>.Continuation

        func resume() {
            continuation.yield(())
            continuation.finish()
        }
    }

    let backoffs: AsyncStream<Backoff>
    private let scheduled: AsyncStream<Backoff>.Continuation
    private let lock = NSLock()
    private var instant = ContinuousClock.now

    init() {
        (backoffs, scheduled) = AsyncStream.makeStream()
    }

    var now: ContinuousClock.Instant { lock.withLock { instant } }

    func advance(by duration: Duration) {
        lock.withLock { instant = instant.advanced(by: duration) }
    }

    func sleep(_ duration: Duration) async throws {
        // Longer waits (the connect timeout, pings) last until cancelled: a
        // slow machine must not reach them during a test.
        guard duration <= RelayTiming().maxBackoff else {
            try await ManualClock().sleep(for: duration)
            return
        }
        try Task.checkCancellation()
        let (stream, continuation) = AsyncStream<Void>.makeStream()
        scheduled.yield(Backoff(delay: duration, continuation: continuation))
        var iterator = stream.makeAsyncIterator()
        _ = await iterator.next()
        try Task.checkCancellation()
    }
}

private final class ControlledOpener: RiverPilotConnector, @unchecked Sendable {
    struct Opening: Sendable {
        let continuation: AsyncThrowingStream<any RiverPilotConnection, any Error>.Continuation

        func succeed(_ socket: any RiverPilotConnection) {
            continuation.yield(socket)
            continuation.finish()
        }
    }

    let openings: AsyncStream<Opening>
    private let started: AsyncStream<Opening>.Continuation
    private let lock = NSLock()
    private var attemptCount = 0
    private var cancellationCount = 0

    init() {
        (openings, started) = AsyncStream.makeStream()
    }

    var attempts: Int { lock.withLock { attemptCount } }
    var cancellations: Int { lock.withLock { cancellationCount } }

    func connect() async throws -> any RiverPilotConnection {
        lock.withLock { attemptCount += 1 }
        Changes.shared.record()
        let (stream, continuation) = AsyncThrowingStream<any RiverPilotConnection, any Error>.makeStream()
        started.yield(Opening(continuation: continuation))
        do {
            var iterator = stream.makeAsyncIterator()
            guard let socket = try await iterator.next() else { throw CancellationError() }
            return socket
        } catch {
            if Task.isCancelled {
                lock.withLock { cancellationCount += 1 }
                Changes.shared.record()
            }
            throw error
        }
    }
}
