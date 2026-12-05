import Foundation
import Testing

@testable import RiverPilotKit

/// The Iroh path as `RelayClient` sees it: `IrohConnector` and its
/// connections over an in-memory phone client.
@Suite(.timeLimit(.minutes(1)))
struct IrohConnectorTests {
    private final class Heard: @unchecked Sendable {
        private let lock = NSLock()
        private var welcomes: [IrohWelcome] = []
        private var refusals: [DirectRefusal] = []
        private var events: [IrohSessionEvent] = []

        func welcomed(_ welcome: IrohWelcome) { lock.withLock { welcomes.append(welcome) } }
        func refused(_ refusal: DirectRefusal) { lock.withLock { refusals.append(refusal) } }
        func event(_ event: IrohSessionEvent) { lock.withLock { events.append(event) } }

        var allWelcomes: [IrohWelcome] { lock.withLock { welcomes } }
        var allRefusals: [DirectRefusal] { lock.withLock { refusals } }
        var paths: [IrohPath] {
            lock.withLock {
                events.compactMap {
                    if case .pathChanged(let path) = $0 { return path }
                    return nil
                }
            }
        }
    }

    private func connector(_ client: FakeClient, _ heard: Heard, daemon: IrohDaemonAddress = fakeDaemon) -> IrohConnector {
        IrohConnector(
            client: client, daemon: { daemon }, welcomed: { heard.welcomed($0) }, refused: { heard.refused($0) },
            events: { heard.event($0) })
    }

    @Test func aDialWithTheKeyAloneGivesAConnectionThatCarriesTheFrames() async throws {
        let client = FakeClient()
        let heard = Heard()
        let connector = connector(client, heard)
        #expect(connector.liveness == .transport)
        let session = FakeSession()
        session.responder = FakeHost.responder()
        let connected = Task { try await connector.connect() }
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        #expect(dial.claim == nil, "the store's dials prove the key alone")
        #expect(dial.daemon == fakeDaemon)
        dial.give(.welcomed(session: session, welcome: fakeWelcome()))
        let connection = try await connected.value
        #expect(connection.liveness == .transport)
        #expect(heard.allWelcomes == [fakeWelcome()])

        let relay = RelayClient(connector: StaticConnector(connection), timing: storeTiming)
        await relay.start()
        let path = IrohPath(kind: .relayed, remote: "https://euc1-1.relay.n0.iroh.link")
        session.deliver(.pathChanged(path))
        session.deliver(.frame(String(decoding: try JSONCoding.encoder.encode(FakeHost.hostsFrame), as: UTF8.self)))
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        #expect(await updates.next() == .hosts(try Fixtures.hosts()), "frames pass; path changes go aside")
        #expect(heard.paths == [session.path, path], "the path it starts on once it is served, then each change")
        let snapshot = try await relay.call(host: Fixtures.mac, "snapshot")
        #expect(snapshot["capabilities"] != nil)
        #expect(session.sentFrames.first?["call"]?.stringValue == "snapshot")
        await relay.close()
        #expect(session.isClosed, "closing the client closes the session")
    }

    @Test(arguments: [
        (Direct.closeNotPaired, Direct.Reason.revoked), (Direct.closeNotPaired, Direct.Reason.reset),
        (Direct.closeNotPaired, Direct.Reason.notPaired), (Direct.closeOff, ""),
    ])
    func aRefusalAtTheHelloIsTheRefusalOfTheOlderPath(code: Int, reason: String) async throws {
        let client = FakeClient()
        let heard = Heard()
        let connector = connector(client, heard)
        let connected = Task { try await connector.connect() }
        var dials = client.dials.makeAsyncIterator()
        try #require(await dials.next()).fail(.closed(code: code, reason: reason))
        await #expect(throws: DirectRefusal(code: code, reason: reason)) { _ = try await connected.value }
        #expect(heard.allRefusals == [DirectRefusal(code: code, reason: reason)])
        #expect(DirectRefusal(code: code, reason: reason).stopsRetrying)
    }

    @Test func aCloseAfterTheWelcomeIsReportedOnceWhereverItIsSeen() async throws {
        let client = FakeClient()
        let heard = Heard()
        let connector = connector(client, heard)
        let session = FakeSession()
        let connected = Task { try await connector.connect() }
        var dials = client.dials.makeAsyncIterator()
        try #require(await dials.next()).give(.welcomed(session: session, welcome: fakeWelcome()))
        let connection = try await connected.value
        session.end(.closed(code: Direct.closeNotPaired, reason: Direct.Reason.revoked))
        let removed = DirectRefusal(code: Direct.closeNotPaired, reason: Direct.Reason.revoked)
        await #expect(throws: removed) { _ = try await connection.receive() }
        await #expect(throws: removed) { try await connection.ping() }
        #expect(heard.allRefusals == [removed], "reported once")
    }

    @Test func aWelcomeForAnotherComputerOrDeviceEndsTheDialAndClosesItsSession() async throws {
        let client = FakeClient()
        let heard = Heard()
        let connector = IrohConnector(
            client: client, daemon: { fakeDaemon }, accepts: { $0.hostId == "h1" && $0.device == "d1" },
            welcomed: { heard.welcomed($0) }, refused: { heard.refused($0) })
        var dials = client.dials.makeAsyncIterator()
        for stranger in [fakeWelcome(host: "h2"), fakeWelcome(device: "d2")] {
            let connected = Task { try await connector.connect() }
            let session = FakeSession()
            try #require(await dials.next()).give(.welcomed(session: session, welcome: stranger))
            await #expect(throws: IrohWelcomeMismatch.self) { _ = try await connected.value }
            #expect(session.isClosed, "its session is closed, never served")
        }
        #expect(heard.allWelcomes.isEmpty, "nothing of it is heard")

        // A resume whose fresh dial is welcomed so: the same.
        let connected = Task { try await connector.connect() }
        let session = FakeSession()
        try #require(await dials.next()).give(.welcomed(session: session, welcome: fakeWelcome()))
        let connection = try await connected.value
        var races = client.races.makeAsyncIterator()
        let resumed = Task { try await connector.resume(connection) }
        let fresh = FakeSession()
        try #require(await races.next()).settle(.success(.replaced(session: fresh, welcome: fakeWelcome(device: "d2"))))
        await #expect(throws: IrohWelcomeMismatch.self) { _ = try await resumed.value }
        #expect(fresh.isClosed)
    }

    /// With pull-based reading a ping can wait behind a frame nobody took,
    /// so the client keeps reading the session while a race runs: a live
    /// session is kept, and no frame is lost.
    @Test func aRaceKeepsReadingTheSessionAndLosesNoFrame() async throws {
        let client = FakeClient()
        let connector = connector(client, Heard())
        let relay = RelayClient(connector: connector, timing: storeTiming)
        await relay.start()
        var dials = client.dials.makeAsyncIterator()
        let session = FakeSession()
        session.responder = FakeHost.responder()
        try #require(await dials.next()).give(.welcomed(session: session, welcome: fakeWelcome()))
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        var races = client.races.makeAsyncIterator()
        await relay.reconnectNow()
        let race = try #require(await races.next())
        #expect(race.session === session)
        session.deliver(.frame(String(decoding: try JSONCoding.encoder.encode(FakeHost.hostsFrame), as: UTF8.self)))
        #expect(await updates.next() == .hosts(try Fixtures.hosts()), "read while the race runs")
        race.settle(.success(.kept))

        let snapshot = try await relay.call(host: Fixtures.mac, "snapshot")
        #expect(snapshot["capabilities"] != nil, "the same session carries on")
        #expect(!session.isClosed)
        #expect(client.allDials.count == 1, "no fresh dial replaced it")
        await relay.close()
    }

    @Test func cancellingADialCancelsItInTheLibrary() async throws {
        let client = FakeClient()
        let connector = connector(client, Heard())
        let connecting = Task { try await connector.connect() }
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        connecting.cancel()
        await #expect(throws: CancellationError.self) { _ = try await connecting.value }
        #expect(dial.isCancelled, "the library's dial is cancelled: the binding does not pass a task's cancellation on")
    }

    @Test func aKeyOnlyDialThatMeetsAnApprovalStopsThere() async throws {
        let client = FakeClient()
        let connector = connector(client, Heard())
        let connected = Task { try await connector.connect() }
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        dial.give(.awaitingApproval(digits: "418207"))
        await #expect(throws: PhoneCoreError.self) { _ = try await connected.value }
        #expect(dial.isCancelled)
    }

    @Test func aResumeKeepsOrReplacesTheConnectionAndCancelsTheRace() async throws {
        let client = FakeClient()
        let heard = Heard()
        let connector = connector(client, heard)
        let session = FakeSession()
        let connected = Task { try await connector.connect() }
        var dials = client.dials.makeAsyncIterator()
        try #require(await dials.next()).give(.welcomed(session: session, welcome: fakeWelcome()))
        let connection = try await connected.value
        var races = client.races.makeAsyncIterator()

        let kept = Task { try await connector.resume(connection) }
        let first = try #require(await races.next())
        #expect(first.session === session)
        first.settle(.success(.kept))
        #expect(try await bounded(kept) == nil)

        let fresh = FakeSession()
        let replaced = Task { try await connector.resume(connection) }
        try #require(await races.next()).settle(.success(.replaced(session: fresh, welcome: fakeWelcome(relays: []))))
        let winner = try #require(try await bounded(replaced) as? IrohConnection)
        #expect(winner.session === fresh)
        #expect(heard.allWelcomes.last == fakeWelcome(relays: []), "the winner's welcome is heard, with its settings")

        let resuming = Task { try await connector.resume(connection) }
        let third = try #require(await races.next())
        resuming.cancel()
        await #expect(throws: CancellationError.self) { _ = try await bounded(resuming) }
        #expect(third.isCancelled)
    }

    /// A race that meets another computer's or device's endpoint ends the
    /// client's connection, and the client waits for the next nudge, never
    /// the backoff.
    @Test func aClientWhoseRaceMeetsAnotherDeviceStopsUntilTheNextNudge() async throws {
        let client = FakeClient()
        let connector = IrohConnector(client: client, daemon: { fakeDaemon }, accepts: { $0.hostId == "h1" && $0.device == "d1" })
        let relay = RelayClient(connector: connector, timing: storeTiming)
        await relay.start()
        var dials = client.dials.makeAsyncIterator()
        let session = FakeSession()
        try #require(await dials.next()).give(.welcomed(session: session, welcome: fakeWelcome()))
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        var races = client.races.makeAsyncIterator()
        await relay.reconnectNow()
        let race = try #require(await races.next())
        let stranger = FakeSession()
        race.settle(.success(.replaced(session: stranger, welcome: fakeWelcome(device: "d2"))))
        var offline = false
        while !offline, let update = await updates.next() {
            if case .state(.offline) = update { offline = true }
            #expect(update != .state(.open), "never served")
        }
        #expect(offline)
        #expect(stranger.isClosed)
        #expect(await !relay.isRetryScheduled, "no backoff: the next network change or coming to the front")
        #expect(client.allDials.count == 1, "no dial again")
        await relay.close()
    }

    /// Backpressure on Iroh: once `RelayClient.updateCapacity` decoded updates
    /// sit unread, `RelayClient.serve()` stops calling `Session.recv()` until
    /// the consumer takes one, so memory stays bounded and no update is dropped.
    @Test func serveStopsReadingTheIrohSessionOnceTheUpdateBufferIsFull() async throws {
        let client = FakeClient()
        let connector = IrohConnector(client: client, daemon: { fakeDaemon })
        let relay = RelayClient(connector: connector, timing: storeTiming)
        await relay.start()
        var dials = client.dials.makeAsyncIterator()
        let session = FakeSession()
        try #require(await dials.next()).give(.welcomed(session: session, welcome: fakeWelcome()))
        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        let total = 20
        for index in 1...total {
            let frame: JSONValue = [
                "type": "event",
                "host": "h1",
                "event": "tick",
                "payload": .number(Double(index)),
            ]
            session.deliver(.frame(String(decoding: try JSONCoding.encoder.encode(frame), as: UTF8.self)))
        }
        let stoppedAt = RelayClient.updateCapacity + 1
        try #require(await eventually { session.recvCalls == stoppedAt })
        try await Task.sleep(for: .milliseconds(50))
        #expect(session.recvCalls == stoppedAt, "serve() must stop calling Session.recv() once the buffer is full")
        #expect(relay.bufferedUpdateCount == RelayClient.updateCapacity)

        // Taking one update frees one slot and advances Session.recv() by one.
        let first = try #require(await updates.next())
        #expect(first == .event(host: "h1", event: "tick", payload: .number(1)))
        try #require(await eventually { session.recvCalls == stoppedAt + 1 })

        var received = [1]
        for _ in 2...total {
            guard case .event("h1", "tick", .number(let n)) = await updates.next() else {
                Issue.record("expected event frame")
                await relay.close()
                return
            }
            received.append(Int(n))
        }
        #expect(received == Array(1...total), "every event arrives in order with zero drops")
        await relay.close()
    }
}

/// A connector that hands out one connection already made.
private final class StaticConnector: RiverPilotConnector, @unchecked Sendable {
    private let lock = NSLock()
    private var connection: (any RiverPilotConnection)?

    init(_ connection: any RiverPilotConnection) { self.connection = connection }

    var liveness: Liveness { .transport }

    func connect() async throws -> any RiverPilotConnection {
        let next = lock.withLock {
            defer { connection = nil }
            return connection
        }
        guard let next else { throw URLError(.cannotConnectToHost) }
        return next
    }
}
