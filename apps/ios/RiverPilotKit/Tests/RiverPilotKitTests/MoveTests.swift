import Foundation
import Testing

@testable import RiverPilotKit

/// The move from `wss://` to Iroh, as RiverPilotKit does it: the offer in a
/// `wss://` welcome, `RelayClient.adopt`, and `PairedConnector`.
@Suite(.timeLimit(.minutes(1)))
struct MoveTests {
    // MARK: The offer

    private func welcome(_ iroh: String?) throws -> IrohOffer {
        let host = #""host":{"id":"h1","name":"Ada's Mac","protocol":1,"version":"0.1.0"}"#
        let text = #"{"type":"welcome","device":"d1",\#(host)\#(iroh.map { ",\"iroh\":\($0)" } ?? "")}"#
        let frame = try JSONCoding.decoder.decode(DaemonFrame.self, from: Data(text.utf8))
        guard case .welcome(let device, _, let offer) = frame else { throw CancellationError() }
        #expect(device == "d1")
        return offer
    }

    /// A real endpoint id (a public key), as the library checks.
    private static let endpoint = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6"

    @Test func aWelcomeOverWssCarriesTheDaemonsIrohEndpoint() throws {
        let offer = try welcome(
            #"{"endpoint":"\#(Self.endpoint)","relays":["https://euc1-1.relay.n0.iroh.link"],"lookup":"public","addrs":["192.168.1.20:7842","[fd7a:115c:a1e0::1]:7842"]}"#)
        #expect(
            offer
                == .endpoint(
                    IrohDaemonAddress(
                        endpointId: Self.endpoint, relays: [URL(string: "https://euc1-1.relay.n0.iroh.link")!], lookup: .public,
                        addrs: ["192.168.1.20:7842", "[fd7a:115c:a1e0::1]:7842"])))
        #expect(
            try welcome(#"{"endpoint":"\#(Self.endpoint)","relays":[],"lookup":"https://dns.example.com/pkarr","addrs":[]}"#)
                == .endpoint(
                    IrohDaemonAddress(
                        endpointId: Self.endpoint, relays: [], lookup: .custom(URL(string: "https://dns.example.com/pkarr")!), addrs: [])))
    }

    @Test(arguments: [nil, "null"])
    func noOfferIsAComputerFromBeforeIroh(iroh: String?) throws {
        #expect(try welcome(iroh) == .absent, "before Iroh, or rolled back: the pairing comes back to wss:// first")
    }

    @Test(arguments: [
        #"{"what":1}"#,
        #""\#(MoveTests.endpoint)""#,
        #"{"endpoint":"","relays":[],"lookup":"none","addrs":[]}"#,
        #"{"endpoint":"\#(MoveTests.endpoint)","relays":["http://plain.example"],"lookup":"none","addrs":[]}"#,
        #"{"endpoint":"\#(MoveTests.endpoint)","relays":[],"lookup":"somewhere","addrs":[]}"#,
        #"{"endpoint":"\#(MoveTests.endpoint)","relays":[],"addrs":[]}"#,
        #"{"endpoint":7,"relays":[],"lookup":"none","addrs":[]}"#,
        // What the library would not dial (its `DaemonAddress::check`):
        // an endpoint id that is too short, or 32 bytes that are not a key;
        #"{"endpoint":"ae58ff88","relays":[],"lookup":"none","addrs":["192.168.1.20:7842"]}"#,
        #"{"endpoint":"0202020202020202020202020202020202020202020202020202020202020202","relays":[],"lookup":"none","addrs":["192.168.1.20:7842"]}"#,
        // an address that is not ip:port;
        #"{"endpoint":"\#(MoveTests.endpoint)","relays":[],"lookup":"none","addrs":["192.168.1.20"]}"#,
        #"{"endpoint":"\#(MoveTests.endpoint)","relays":[],"lookup":"none","addrs":["ada-mac.local:7842"]}"#,
        #"{"endpoint":"\#(MoveTests.endpoint)","relays":[],"lookup":"none","addrs":["192.168.1.20:99999"]}"#,
        // a relay named twice.
        #"{"endpoint":"\#(MoveTests.endpoint)","relays":["https://relay.example.com/","https://relay.example.com/"],"lookup":"none","addrs":[]}"#,
    ])
    func anOfferThisAppCannotReadIsNeitherAnOfferNorARollback(iroh: String) throws {
        #expect(try welcome(iroh) == .unreadable)
    }

    // MARK: Adopt

    private func openRelay(_ socket: ScriptedSocket) async throws -> (RelayClient, AsyncStream<RelayUpdate>.Iterator) {
        let opener = ScriptedOpener()
        opener.enqueue(socket)
        let relay = makeRelay(opener)
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        return (relay, updates)
    }

    private func answer(_ socket: ScriptedSocket, _ index: Int, _ result: JSONValue) throws {
        let id = try #require(socket.sentFrames.compactMap { $0["id"] }.dropFirst(index).first)
        socket.deliver(["type": "result", "host": "h", "id": id, "result": result])
    }

    @Test func aConnectionOfferedWithNoCallInFlightIsAdoptedAtOnce() async throws {
        let old = ScriptedSocket()
        let (relay, opened) = try await openRelay(old)
        var updates = opened
        let fresh = ScriptedSocket(liveness: .transport)
        fresh.responder = FakeHost.responder()
        #expect(await relay.adopt(fresh) == .adopted)
        #expect(old.isClosed)
        #expect(await updates.next() == .state(.connecting), "a reconnect, so the store reads again")
        #expect(await updates.next() == .state(.open))
        _ = try await relay.call(host: Fixtures.mac, "snapshot")
        #expect(fresh.sentFrames.count == 1)
        #expect(old.sentFrames.isEmpty)
        await relay.close()
    }

    @Test func aCallMadeDuringTheSwapWaitsForTheNewConnectionAndGoesThere() async throws {
        let old = ScriptedSocket()
        let (relay, _) = try await openRelay(old)
        let gate = SwapGate()
        await relay.holdSwaps { await gate.wait() }
        let fresh = ScriptedSocket(liveness: .transport)
        fresh.responder = FakeHost.responder()
        #expect(await relay.adopt(fresh) == .adopted)
        #expect(old.isClosed)

        // Between the old connection and the new: the call waits, with no
        // clock, instead of being turned away as not connected.
        let call = Task { try await relay.call(host: Fixtures.mac, "snapshot") }
        try #require(await settles { await relay.callsWaitingForTheSwap == 1 }, "the call waits for the swap")
        gate.open()
        _ = try await call.value
        #expect(fresh.sentFrames.map { $0["call"]?.stringValue } == ["snapshot"], "it went out on the new connection")
        #expect(old.sentFrames.isEmpty)
        await relay.close()
    }

    @Test func aSwapThatEndsWithoutItsConnectionTurnsAwayTheCallWaiting() async throws {
        let old = ScriptedSocket()
        let (relay, _) = try await openRelay(old)
        let gate = SwapGate()
        await relay.holdSwaps { await gate.wait() }
        let fresh = ScriptedSocket(liveness: .transport)
        #expect(await relay.adopt(fresh) == .adopted)
        let call = Task { try await relay.call(host: "h", "snapshot") }
        try #require(await settles { await relay.callsWaitingForTheSwap == 1 })
        await relay.close()
        await #expect(throws: RelayError.notConnected(call: "snapshot", host: "h")) { _ = try await call.value }
        gate.open()
        #expect(await eventually { fresh.isClosed }, "the connection the swap moved to is closed, never served")
        #expect(fresh.sentFrames.isEmpty)
    }

    @Test func theMoveWaitsForTheCallsInFlightAndFailsNothing() async throws {
        let old = ScriptedSocket()
        let (relay, opened) = try await openRelay(old)
        var updates = opened
        let first = Task { try await relay.call(host: "h", "snapshot") }
        try #require(await eventually { old.sent.count == 1 })
        let fresh = ScriptedSocket(liveness: .transport)
        async let adopting = relay.adopt(fresh)
        try #require(await settles { await relay.hasStandby }, "a call in flight keeps the old connection")
        #expect(!old.isClosed)

        // A call that comes meanwhile still goes out on the old connection.
        let second = Task { try await relay.call(host: "h", "snapshot") }
        try #require(await eventually { old.sent.count == 2 })
        try answer(old, 0, ["first": true])
        #expect(try await first.value["first"]?.boolValue == true)
        #expect(await relay.hasStandby, "one call is still in flight")
        try answer(old, 1, ["second": true])
        #expect(try await second.value["second"]?.boolValue == true, "nothing in flight was failed or sent again")
        try #require(await settles { await !relay.hasStandby })
        let adopted = await adopting
        #expect(adopted == .adopted)
        #expect(old.isClosed)
        #expect(await updates.next() == .state(.connecting))
        #expect(await updates.next() == .state(.open))
        await relay.close()
    }

    @Test func theOldConnectionDroppingHandsOverToTheOneWaiting() async throws {
        let old = ScriptedSocket()
        let (relay, opened) = try await openRelay(old)
        var updates = opened
        let call = Task { try await relay.call(host: "h", "snapshot") }
        try #require(await eventually { old.sent.count == 1 })
        let fresh = ScriptedSocket(liveness: .transport)
        async let adopting = relay.adopt(fresh)
        try #require(await settles { await relay.hasStandby })
        old.drop()
        await #expect(throws: RelayError.connectionLost(call: "snapshot", host: "h")) { _ = try await call.value }
        try #require(await settles { await !relay.hasStandby })
        let adopted = await adopting
        #expect(adopted == .adopted)
        guard case .state(.offline) = await updates.next() else {
            Issue.record("expected the drop")
            await relay.close()
            return
        }
        #expect(await updates.next() == .state(.connecting))
        #expect(await updates.next() == .state(.open))
        #expect(await !relay.isRetryScheduled, "no backoff: the connection waiting took over")
        await relay.close()
    }

    @Test func aRefusalWhileWaitingDropsTheConnectionWaiting() async throws {
        let old = ScriptedSocket()
        let (relay, _) = try await openRelay(old)
        let call = Task { try await relay.call(host: "h", "snapshot") }
        try #require(await eventually { old.sent.count == 1 })
        let fresh = ScriptedSocket(liveness: .transport)
        async let adopting = relay.adopt(fresh)
        try #require(await settles { await relay.hasStandby })
        old.end(DirectRefusal(code: Direct.closeNotPaired, reason: Direct.Reason.revoked))
        try #require(await settles { await !relay.hasStandby }, "a removed phone moves nowhere")
        let adopted = await adopting
        #expect(adopted == .notAdopted)
        #expect(fresh.isClosed)
        _ = try? await call.value
        await relay.close()
    }

    @Test func aConnectionThatEndedWhileItWaitedIsNeverMovedOnto() async throws {
        let old = ScriptedSocket()
        let (relay, opened) = try await openRelay(old)
        var updates = opened
        let call = Task { try await relay.call(host: "h", "snapshot") }
        try #require(await eventually { old.sent.count == 1 })
        let fresh = ScriptedSocket(liveness: .transport)
        async let adopting = relay.adopt(fresh)
        try #require(await settles { await relay.hasStandby }, "the call in flight holds it back")
        // The computer closes the connection nobody reads (1013, say).
        fresh.end(WebSocketClosed(code: 1013, reason: ""))
        try answer(old, 0, ["first": true])
        _ = try await call.value
        #expect(await adopting == .endedWhileWaiting, "discarded, and told apart from a failure")
        #expect(!old.isClosed, "the client stays on the connection it has")
        #expect(await relay.state == .open)
        let next = Task { try await relay.call(host: "h", "snapshot") }
        try #require(await eventually { old.sent.count == 2 }, "calls still go out on it")
        try answer(old, 1, ["second": true])
        _ = try await next.value
        #expect(fresh.sentFrames.isEmpty)
        await relay.close()
        var seen: [RelayUpdate] = []
        while let update = await updates.next() { seen.append(update) }
        #expect(!seen.contains(.state(.connecting)), "no reconnect: nothing moved")
    }

    @Test func aConnectionAlreadyEndedWhenOfferedWithACallInFlightNeverWaits() async throws {
        let old = ScriptedSocket()
        let (relay, _) = try await openRelay(old)
        let call = Task { try await relay.call(host: "h", "snapshot") }
        try #require(await eventually { old.sent.count == 1 })
        let fresh = ScriptedSocket(liveness: .transport)
        fresh.end(WebSocketClosed(code: 1013, reason: ""))
        let adopting = Task { await relay.adopt(fresh) }
        #expect(try await bounded(adopting) == .notAdopted, "a failure, never a session held back")
        #expect(await !relay.hasStandby)
        try answer(old, 0, ["first": true])
        _ = try await call.value
        #expect(!old.isClosed)
        await relay.close()
    }

    @Test func aConnectionAlreadyEndedWhenOfferedIsNotMovedOntoAndNeverWaited() async throws {
        let old = ScriptedSocket()
        let (relay, _) = try await openRelay(old)
        let fresh = ScriptedSocket(liveness: .transport)
        fresh.end(WebSocketClosed(code: 1013, reason: ""))
        #expect(await relay.adopt(fresh) == .notAdopted, "it never waited: not the outcome that dials again")
        #expect(!old.isClosed)
        await relay.close()
    }

    @Test func theOldConnectionDroppingWhileTheOneWaitingHasEndedReconnects() async throws {
        let old = ScriptedSocket()
        let opener = ScriptedOpener()
        opener.enqueue(old)
        let replacement = ScriptedSocket()
        opener.enqueue(replacement)
        let clock = ManualClock()
        let relay = makeRelay(opener, clock: clock)
        await relay.start()
        var updates = relay.updates.makeAsyncIterator()
        try #require(await updates.next() == .state(.open))
        _ = Task { try await relay.call(host: "h", "snapshot") }
        try #require(await eventually { old.sent.count == 1 })
        let fresh = ScriptedSocket(liveness: .transport)
        async let adopting = relay.adopt(fresh)
        try #require(await settles { await relay.hasStandby })
        fresh.end(WebSocketClosed(code: 1013, reason: ""))
        old.drop()
        #expect(await adopting == .endedWhileWaiting)
        try #require(await eventually { clock.sleeping.contains { $0 <= fastTiming.maxBackoff } })
        clock.advance(by: fastTiming.maxBackoff)
        #expect(
            await settles {
                let state = await relay.state
                return opener.attempts >= 2 && state == .open
            }, "a reconnect, not a move onto a dead connection")
        #expect(fresh.sentFrames.isEmpty)
        await relay.close()
    }

    @Test func closingTheClientOrCancellingTheCallerDropsTheConnectionWaiting() async throws {
        let old = ScriptedSocket()
        let (relay, _) = try await openRelay(old)
        _ = Task { try await relay.call(host: "h", "snapshot") }
        try #require(await eventually { old.sent.count == 1 })
        let first = ScriptedSocket(liveness: .transport)
        let cancelled = Task { await relay.adopt(first) }
        try #require(await settles { await relay.hasStandby })
        cancelled.cancel()
        #expect(await cancelled.value == .notAdopted)
        #expect(first.isClosed)

        let second = ScriptedSocket(liveness: .transport)
        async let adopting = relay.adopt(second)
        try #require(await settles { await relay.hasStandby })
        await relay.close()
        let adopted = await adopting
        #expect(adopted == .notAdopted)
        #expect(second.isClosed)
    }

    // MARK: PairedConnector

    private final class Leg: RiverPilotConnector, @unchecked Sendable {
        let liveness: Liveness
        private let lock = NSLock()
        private var outcomes: [Result<any RiverPilotConnection, any Error>]
        private var count = 0
        init(_ liveness: Liveness, _ outcomes: [Result<any RiverPilotConnection, any Error>]) {
            self.liveness = liveness
            self.outcomes = outcomes
        }
        var attempts: Int { lock.withLock { count } }
        func connect() async throws -> any RiverPilotConnection {
            let next: Result<any RiverPilotConnection, any Error> = lock.withLock {
                count += 1
                return outcomes.isEmpty ? .failure(URLError(.cannotConnectToHost)) : outcomes.removeFirst()
            }
            return try next.get()
        }
    }

    private final class Flag: @unchecked Sendable {
        private let lock = NSLock()
        private var count = 0
        func raise() { lock.withLock { count += 1 } }
        var raised: Int { lock.withLock { count } }
    }

    @Test func aMovedPairingDialsIrohFirstAndTheOlderPathOnlyWhenIrohReachesNothing() async throws {
        let wssSocket = ScriptedSocket()
        let iroh = Leg(.transport, [.failure(PhoneCoreError.unreachable("no path"))])
        let wss = Leg(.pinged, [.success(wssSocket)])
        let fellBack = Flag()
        let connector = PairedConnector(route: { .irohFirst }, iroh: { iroh }, wss: wss, fellBack: { fellBack.raise() })
        #expect(connector.liveness == .transport, "the client sets no deadline over Iroh")
        let connection = try await connector.connect()
        #expect(connection === wssSocket)
        #expect(iroh.attempts == 1 && wss.attempts == 1)
        #expect(fellBack.raised == 1)
    }

    @Test func anIrohWelcomeForAnotherComputerOrDeviceIsIrohReachingNothing() async throws {
        let wssSocket = ScriptedSocket()
        let iroh = Leg(.transport, [.failure(IrohWelcomeMismatch())])
        let wss = Leg(.pinged, [.success(wssSocket)])
        let fellBack = Flag()
        let connector = PairedConnector(route: { .irohFirst }, iroh: { iroh }, wss: wss, fellBack: { fellBack.raise() })
        #expect(try await connector.connect() === wssSocket, "the older path, as when Iroh reaches nothing")
        #expect(fellBack.raised == 1, "Iroh is marked failed")

        // A pairing with no older path: the mismatch ends the dial.
        let alone = PairedConnector(route: { .irohFirst }, iroh: { Leg(.transport, [.failure(IrohWelcomeMismatch())]) }, wss: nil)
        await #expect(throws: IrohWelcomeMismatch.self) { _ = try await alone.connect() }
    }

    @Test func anInvalidIrohAddressFallsBackToTheOlderPinnedPath() async throws {
        let wssSocket = ScriptedSocket()
        let iroh = Leg(.transport, [.failure(PhoneCoreError.invalidInput("bad addr"))])
        let wss = Leg(.pinged, [.success(wssSocket)])
        let fellBack = Flag()
        let connector = PairedConnector(route: { .irohFirst }, iroh: { iroh }, wss: wss, fellBack: { fellBack.raise() })
        #expect(try await connector.connect() === wssSocket, "an undialable Iroh address never skips the pinned wss:// fallback")
        #expect(fellBack.raised == 1)

        let alone = PairedConnector(
            route: { .irohFirst }, iroh: { Leg(.transport, [.failure(PhoneCoreError.invalidInput("bad addr"))]) }, wss: nil)
        await #expect(throws: PhoneCoreError.self) { _ = try await alone.connect() }
    }

    @Test func aClientWelcomedAsAnotherComputerOrDeviceWaitsForTheNextNudgeNeverTheBackoff() async throws {
        let clock = ManualClock()
        let iroh = Leg(.transport, [.failure(IrohWelcomeMismatch()), .failure(IrohWelcomeMismatch())])
        let relay = RelayClient(connector: iroh, timing: RelayTiming(), sleep: { try await clock.sleep(for: $0) })
        var updates = relay.updates.makeAsyncIterator()
        await relay.start()
        guard case .state(.offline) = await updates.next() else {
            Issue.record("expected the client offline")
            await relay.close()
            return
        }
        #expect(await !relay.isRetryScheduled, "no backoff: it waits for a network change or coming to the front")
        #expect(iroh.attempts == 1)
        await relay.reconnectNow()
        #expect(await settles { iroh.attempts == 2 }, "a nudge dials once")
        #expect(await !relay.isRetryScheduled)
        await relay.close()
    }

    @Test(arguments: [
        PhoneCoreError.closed(code: Direct.closeNotPaired, reason: Direct.Reason.revoked),
        PhoneCoreError.closed(code: Direct.closeOff, reason: ""),
        PhoneCoreError.protocolError("version"),
    ])
    func aRefusalOverIrohIsFinalForTheDial(error: PhoneCoreError) async throws {
        let iroh = Leg(.transport, [.failure(error)])
        let wss = Leg(.pinged, [.success(ScriptedSocket())])
        let fellBack = Flag()
        let connector = PairedConnector(route: { .irohFirst }, iroh: { iroh }, wss: wss, fellBack: { fellBack.raise() })
        await #expect(throws: PhoneCoreError.self) { _ = try await connector.connect() }
        #expect(wss.attempts == 0, "the older path is never a way around a refusal")
        #expect(fellBack.raised == 0)
    }

    @Test func theOlderPathTriedAfterIrohHasItsOwnDeadline() async throws {
        let clock = ManualClock()
        let iroh = Leg(.transport, [.failure(PhoneCoreError.unreachable("no path"))])
        let hanging = GateConnectorForMove()
        let connector = PairedConnector(
            route: { .irohFirst }, iroh: { iroh }, wss: hanging, sleep: { try await clock.sleep(for: $0) })
        let dial = Task { try await connector.connect() }
        try #require(await eventually { clock.sleeping.contains(RelayTiming().connectTimeout) })
        clock.advance(by: RelayTiming().connectTimeout)
        await #expect(throws: RelayError.connectTimedOut(seconds: 15)) { _ = try await dial.value }
        #expect(await eventually { hanging.cancelled })
    }

    @Test func aPairingOnTheOlderPathDialsOnlyThatPath() async throws {
        let socket = ScriptedSocket()
        let iroh = Leg(.transport, [])
        let wss = Leg(.pinged, [.success(socket)])
        let connector = PairedConnector(route: { .wss }, iroh: { iroh }, wss: wss)
        #expect(connector.liveness == .pinged, "the client bounds the dial, as today")
        #expect(try await connector.connect() === socket)
        #expect(iroh.attempts == 0)
    }
}

/// Holds a swap until the test opens it.
private final class SwapGate: @unchecked Sendable {
    private let lock = NSLock()
    private var opened = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    func wait() async {
        await withCheckedContinuation { waiter in
            let now = lock.withLock {
                if opened { return true }
                waiters.append(waiter)
                return false
            }
            if now { waiter.resume() }
        }
    }

    func open() {
        let waiting = lock.withLock {
            opened = true
            defer { waiters = [] }
            return waiters
        }
        for waiter in waiting { waiter.resume() }
    }
}

/// Polls `condition` until it holds or five seconds pass.
private func settles(_ condition: @Sendable () async -> Bool) async -> Bool {
    let deadline = ContinuousClock.now + .seconds(5)
    while ContinuousClock.now < deadline {
        if await condition() { return true }
        try? await Task.sleep(for: .milliseconds(5))
    }
    return await condition()
}

/// A connector whose dial never ends until it is cancelled.
private final class GateConnectorForMove: RiverPilotConnector, @unchecked Sendable {
    private let lock = NSLock()
    private var wasCancelled = false
    var cancelled: Bool { lock.withLock { wasCancelled } }

    func connect() async throws -> any RiverPilotConnection {
        do {
            try await ManualClock().sleep(for: .seconds(3_600))
        } catch {
            lock.withLock { wasCancelled = true }
            Changes.shared.record()
            throw error
        }
        throw URLError(.timedOut)
    }
}
