import RiverPilotKit
import Foundation
import Testing

@testable import RiverPilot

/// A River Pilot daemon's end of one `wss://` socket: it sends `incoming` in order,
/// answers calls through `responder`, and records what the phone sent.
nonisolated private final class WssSocket: WebSocketConnection, @unchecked Sendable {
    private let lock = NSLock()
    private var queue: [String]
    private var waiters: [CheckedContinuation<String, any Error>] = []
    private var ending: (any Error)?
    private(set) var sent: [String] = []
    var responder: (@Sendable (JSONValue) -> JSONValue?)?

    init(_ incoming: [String]) { queue = incoming }

    var isClosed: Bool { lock.withLock { ending != nil } }

    func send(_ text: String) async throws {
        let reply: String? = try lock.withLock {
            if let ending { throw ending }
            sent.append(text)
            guard let responder, let frame = try? JSONCoding.decoder.decode(JSONValue.self, from: Data(text.utf8)),
                let answer = responder(frame)
            else { return nil }
            return String(decoding: try JSONCoding.encoder.encode(answer), as: UTF8.self)
        }
        if let reply { deliver(reply) }
    }

    func receive() async throws -> String {
        try await withCheckedThrowingContinuation { continuation in
            let ready: Result<String, any Error>? = lock.withLock {
                if !queue.isEmpty { return .success(queue.removeFirst()) }
                if let ending { return .failure(ending) }
                waiters.append(continuation)
                return nil
            }
            if let ready { continuation.resume(with: ready) }
        }
    }

    func ping() async throws {}

    func close() { end(URLError(.networkConnectionLost)) }

    func end(_ error: any Error) {
        let waiting: [CheckedContinuation<String, any Error>] = lock.withLock {
            if ending == nil { ending = error }
            defer { waiters = [] }
            return waiters
        }
        for waiter in waiting { waiter.resume(throwing: error) }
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

    var calls: [JSONValue] {
        lock.withLock {
            sent.compactMap { try? JSONCoding.decoder.decode(JSONValue.self, from: Data($0.utf8)) }.filter {
                $0["type"]?.stringValue == "call"
            }
        }
    }
}

/// Hands out sockets in order; with none left, the address does not answer.
nonisolated private final class WssDaemon: WebSocketOpener, @unchecked Sendable {
    private let lock = NSLock()
    private var sockets: [WssSocket]
    private var opened: [WssSocket] = []

    init(_ sockets: [WssSocket] = []) { self.sockets = sockets }

    private var dialled: [Data] = []

    func enqueue(_ socket: WssSocket) { lock.withLock { sockets.append(socket) } }
    var openings: Int { lock.withLock { opened.count } }
    /// The pin of each pinned path a dial went out on, in order.
    var dialledPins: [Data] { lock.withLock { dialled } }

    func open(_ request: URLRequest) async throws -> any WebSocketConnection {
        try await open(request, pin: nil)
    }

    func open(_ request: URLRequest, pin: Data?) async throws -> any WebSocketConnection {
        let next: WssSocket? = lock.withLock {
            if let pin { dialled.append(pin) }
            guard !sockets.isEmpty else { return nil }
            let socket = sockets.removeFirst()
            opened.append(socket)
            return socket
        }
        guard let next else { throw URLError(.cannotConnectToHost) }
        return next
    }
}

/// The daemon's `wss://` side as one pinned path reaches it: each dial
/// records the pin it went out on.
nonisolated private struct PinnedWss: WebSocketOpener {
    let pin: Data
    let daemon: WssDaemon

    func open(_ request: URLRequest) async throws -> any WebSocketConnection {
        try await daemon.open(request, pin: pin)
    }
}

/// Every endpoint the app made, in order, each a fake of its own.
nonisolated private final class Endpoints: @unchecked Sendable {
    private let lock = NSLock()
    private var made: [FakeClient] = []

    func make() -> FakeClient {
        let client = FakeClient()
        lock.withLock { made.append(client) }
        return client
    }

    var count: Int { lock.withLock { made.count } }
    func client(_ index: Int) -> FakeClient? { lock.withLock { made.indices.contains(index) ? made[index] : nil } }
    var dialCount: Int { lock.withLock { made.reduce(0) { $0 + $1.allDials.count } } }
    var allDials: [FakeDial] { lock.withLock { made.flatMap(\.allDials) } }
}

private let pin = Data(repeating: 0xA5, count: 32)
private let url = URL(string: "wss://ada-mac.tail1234.ts.net:8722/client")!
private let secret = Data(repeating: 0x44, count: 32)
private let challenge = #"{"type":"challenge","protocol":1,"nonce":"\#(Data(count: 32).base64URL)"}"#
private let hostInfo = #"{"id":"h1","name":"Ada's Mac","protocol":1,"version":"0.1.0"}"#
private let hosts = #"{"type":"hosts","hosts":[\#(hostInfo)]}"#
private let otherEndpoint = "dcede83c00a2df04111132e39bf15ced364c14bf5e5e8e3dbc61cf7e07d40427"

/// Another computer, paired over Iroh with a version 2 link.
private let otherDaemon = IrohDaemonAddress(endpointId: otherEndpoint, relays: [], lookup: .none, addrs: ["192.168.1.30:7842"])
private let otherCode = Data(repeating: 0x3C, count: 32).base64URL
private let otherLink = "river-pilot://pair?v=2&node=\(otherEndpoint)&code=\(otherCode)&host=h2&name=Bob"
private let otherWelcome = IrohWelcome(
    device: "d9", hostId: "h2", hostName: "Bob's Mac", relays: [], lookup: .none, addrs: ["192.168.1.30:7842"], wss: nil)

/// The rollback fallback a computer provisions for a pre-Iroh build, and
/// the one it names after the user changed its address.
private let fallbackPath = WssDetails(url: URL(string: "wss://100.101.102.103:8722/client")!, pin: Data(repeating: 0xF1, count: 32))
private let movedFallback = WssDetails(url: URL(string: "wss://ada-mac.tail1234.ts.net:8722/client")!, pin: Data(repeating: 0xF2, count: 32))

/// Pins, in order, from any thread.
nonisolated private final class Pins: @unchecked Sendable {
    private let lock = NSLock()
    private var seen: [Data] = []
    func add(_ pin: Data) { lock.withLock { seen.append(pin) } }
    var all: [Data] { lock.withLock { seen } }
}

/// A Keychain that cannot answer for the transport key until `answers`.
nonisolated private final class LockedTransportKeys: TransportKeyStore, @unchecked Sendable {
    private let lock = NSLock()
    private let kept = InMemoryTransportKeyStore()
    private var locked = true

    struct Locked: Error {}

    func unlock() { lock.withLock { locked = false } }
    func load() throws -> Data? {
        if lock.withLock({ locked }) { throw Locked() }
        return try kept.load()
    }
    func save(_ secret: Data) throws { try kept.save(secret) }
    func clear() throws { try kept.clear() }
}

/// A `wss://` welcome, offering `endpoint` over Iroh when it is given. The
/// saved endpoint comes with the saved settings; any other with settings of
/// its own, so that taking any of them shows.
private func welcome(offering endpoint: String? = fakeDaemon.endpointId) -> String {
    guard let endpoint else { return #"{"type":"welcome","device":"d1","host":\#(hostInfo)}"# }
    let (relays, lookup, addrs) =
        endpoint == fakeDaemon.endpointId
        ? (#"["https://euc1-1.relay.n0.iroh.link"]"#, #""public""#, #"["192.168.1.20:7842"]"#)
        : (#"["https://relay.elsewhere.example"]"#, #""none""#, #"["192.168.1.99:7842"]"#)
    return #"""
        {"type":"welcome","device":"d1","host":\#(hostInfo),"iroh":{"endpoint":"\#(endpoint)","relays":\#(relays),"lookup":\#(lookup),"addrs":\#(addrs)}}
        """#
}

/// A version 1 link to another computer, Bob's, over `wss://`, and its welcome.
private let bobPin = Data(repeating: 0xB0, count: 32)
private let bobCode = Data(repeating: 0xB1, count: 32).base64URL
private let bobLink =
    "river-pilot://pair?v=1&url=wss%3A%2F%2Fbob-mac.local%3A8722%2Fclient&pin=\(bobPin.base64URL)&code=\(bobCode)&host=h2&name=Bob"
private let bobWelcome = #"{"type":"welcome","device":"d7","host":{"id":"h2","name":"Bob's Mac","protocol":1,"version":"0.1.0"}}"#

/// A `wss://` welcome whose offer this app cannot read.
private let unreadableOffer = #"{"type":"welcome","device":"d1","host":\#(hostInfo),"iroh":{"endpoint":7}}"#

/// Answers each call as a daemon does when it has done it.
nonisolated private let answersCalls: @Sendable (JSONValue) -> JSONValue? = { frame in
    guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
    return ["type": "result", "host": host, "id": id, "result": [:]]
}

@MainActor
private func until(_ timeout: Duration = .seconds(5), _ condition: () -> Bool) async -> Bool {
    let deadline = ContinuousClock.now + timeout
    while ContinuousClock.now < deadline {
        if condition() { return true }
        try? await Task.sleep(for: .milliseconds(5))
    }
    return condition()
}

/// The move from `wss://` to Iroh: transparent, with no user action, and
/// never weaker than today's pinned path.
@MainActor
@Suite(.timeLimit(.minutes(1)))
struct IrohMoveTests {
    private let endpoints = Endpoints()
    private let wss = WssDaemon()
    /// The pin of each `wss://` path the app made, in order.
    private let pins = Pins()
    private let pairings = InMemoryDirectPairingStore()
    private let transportKeys = InMemoryTransportKeyStore()
    private let removals = InMemoryPendingRemovalStore()
    private let keys = InMemoryDeviceKeyStore(key: SoftwareDeviceKey())

    private var onWss: DirectPairing { DirectPairing(url: url, pin: pin, hostId: "h1", hostName: "Ada's Mac", device: "d1") }

    private var moved: DirectPairing {
        var pairing = onWss
        pairing.iroh = fakeDaemon
        pairing.irohPrimary = true
        return pairing
    }

    private func model(transportKeys: (any TransportKeyStore)? = nil) -> AppModel {
        let endpoints = self.endpoints
        let wss = self.wss
        let pins = self.pins
        let core = PhoneCore(
            parseLink: { text in
                guard text == otherLink else { return .v1(try PairingLink(parsing: text)) }
                return .v2(IrohPairingLink(daemon: otherDaemon, code: otherCode, host: "h2", name: "Bob's Mac"))
            },
            newTransportSecret: { secret },
            makeClient: { _, _, _ in endpoints.make() })
        return AppModel(
            keys: keys, pairings: pairings, transportKeys: transportKeys ?? self.transportKeys, removals: removals, core: core,
            device: PhoneDeviceInfo(platform: "ios", model: "iPhone 17 Pro", os: "iOS 27.1", appVersion: "1.4 (812)"),
            transport: { trust in
                guard case .certificate(let pin) = trust else { return wss }
                pins.add(pin)
                return PinnedWss(pin: pin, daemon: wss)
            })
    }

    /// The `index`th dial over Iroh, on whichever endpoint made it.
    private func irohDial(_ index: Int) async throws -> FakeDial {
        #expect(await until { endpoints.dialCount > index })
        var all: [FakeDial] = []
        for i in 0..<endpoints.count { all += endpoints.client(i)?.allDials ?? [] }
        return try #require(all.count > index ? all[index] : nil)
    }

    @Test func aPhonePairedOverWssMovesToIrohWithNoUserActionAndKeepsItsPin() async throws {
        try pairings.save(onWss)
        let socket = WssSocket([challenge, welcome(), hosts])
        socket.responder = answersCalls
        wss.enqueue(socket)
        let model = model()
        model.start()

        let dial = try await irohDial(0)
        #expect(dial.claim == nil, "the same chip key, alone: nobody pairs again")
        #expect(dial.daemon == fakeDaemon, "the endpoint the wss:// welcome offered")
        #expect(try transportKeys.load() == secret, "a new transport key, kept with the pairing")
        let session = FakeSession()
        session.responder = answersCalls
        dial.give(.welcomed(session: session, welcome: fakeWelcome(wss: WssDetails(url: url, pin: pin))))

        #expect(await until { model.pairing?.irohPrimary == true })
        #expect(socket.isClosed, "the wss:// socket closes once the session moved")
        let saved = try #require(try pairings.load())
        #expect(saved.movedToIroh)
        #expect(saved.iroh?.endpointId == fakeDaemon.endpointId)
        #expect(saved.url == url && saved.pin == pin, "the v1 address and pin stay, for a computer rolled back")
        #expect(await until { model.store.connection == .open })
        _ = try await model.store.call(host: "h1", "snapshot")
        #expect(session.sentFrames.contains { $0["call"]?.stringValue == "snapshot" }, "calls go over Iroh")
    }

    @Test func theSessionMovesOnlyOnceNoCallIsInFlight() async throws {
        try pairings.save(onWss)
        let socket = WssSocket([challenge, welcome()])
        wss.enqueue(socket)
        let model = model()
        model.start()
        #expect(await until { model.store.connection == .open })
        let call = Task { try await model.store.call(host: "h1", "snapshot") }
        #expect(await until { !socket.calls.isEmpty })

        try await irohDial(0).give(.welcomed(session: FakeSession(), welcome: fakeWelcome()))
        #expect(
            await until(.milliseconds(300)) { socket.isClosed || model.pairing?.irohPrimary == true } == false,
            "a call in flight keeps the session on wss://, and nothing is saved before it moves")

        let id = try #require(socket.calls.first?["id"])
        socket.deliver(String(decoding: try JSONCoding.encoder.encode(["type": "result", "host": "h1", "id": id, "result": ["done": true]] as JSONValue), as: UTF8.self))
        #expect(try await call.value["done"]?.boolValue == true, "the call in flight was answered, not failed")
        #expect(await until { model.pairing?.irohPrimary == true })
        #expect(socket.isClosed)
    }

    @Test func aMoveThatFailsLeavesThePhoneOnWssUntilTheNextNetworkChange() async throws {
        try pairings.save(onWss)
        let socket = WssSocket([challenge, welcome(), hosts])
        socket.responder = answersCalls
        wss.enqueue(socket)
        let model = model()
        model.start()
        try await irohDial(0).fail(.unreachable("UDP blocked"))
        #expect(await until(.milliseconds(300)) { endpoints.dialCount > 1 } == false, "no retry of its own")
        #expect(!socket.isClosed)
        #expect(model.store.connection == .open, "nothing is lost: the session stays on wss://")
        #expect(model.pairing?.irohPrimary != true)
        #expect(model.pairing?.iroh?.endpointId == fakeDaemon.endpointId, "the offer is kept for the next try")

        model.foregrounded()
        #expect(await until(.milliseconds(300)) { endpoints.dialCount > 1 } == false, "coming to the front is not a move event")
        model.networkChanged()
        let again = try await irohDial(1)
        #expect(endpoints.count == 2, "a new endpoint, from the saved transport key: the failed move's was released")
        again.give(.welcomed(session: FakeSession(), welcome: fakeWelcome()))
        #expect(await until { model.pairing?.irohPrimary == true })
    }

    @Test func aWssReconnectIsNotARetryForIrohButANetworkChangeIs() async throws {
        try pairings.save(onWss)
        let first = WssSocket([challenge, welcome(), hosts])
        first.responder = answersCalls
        let second = WssSocket([challenge, welcome(), hosts])
        second.responder = answersCalls
        wss.enqueue(first)
        wss.enqueue(second)
        let model = model()
        model.start()
        try await irohDial(0).fail(.unreachable("UDP blocked"))
        first.end(URLError(.networkConnectionLost))
        #expect(await until { wss.openings == 2 && model.store.connection == .open })
        #expect(await until(.milliseconds(300)) { endpoints.dialCount > 1 } == false, "the reconnect's welcome offers Iroh, but Iroh failed")
        model.networkChanged()
        _ = try await irohDial(1)
    }

    @Test func anOfferThisAppCannotReadChangesNothing() async throws {
        try pairings.save(onWss)
        let first = WssSocket([challenge, welcome(), hosts])
        first.responder = answersCalls
        let second = WssSocket([challenge, unreadableOffer, hosts])
        second.responder = answersCalls
        wss.enqueue(first)
        wss.enqueue(second)
        let model = model()
        model.start()
        try await irohDial(0).fail(.unreachable("UDP blocked"))
        first.end(URLError(.networkConnectionLost))
        #expect(await until { wss.openings == 2 && model.store.connection == .open })
        #expect(await until(.milliseconds(300)) { endpoints.dialCount > 1 } == false, "not an offer")
        #expect(model.pairing?.iroh?.endpointId == fakeDaemon.endpointId, "not a rollback either: the offer is kept")
        model.networkChanged()
        _ = try await irohDial(1)
    }

    @Test(arguments: [("h9", "d1"), ("h1", "d9")])
    func anIrohWelcomeForAnotherComputerOrDeviceMovesNothing(host: String, device: String) async throws {
        try pairings.save(onWss)
        let socket = WssSocket([challenge, welcome(), hosts])
        socket.responder = answersCalls
        wss.enqueue(socket)
        let model = model()
        model.start()
        let session = FakeSession()
        let stranger = IrohWelcome(device: device, hostId: host, hostName: "Not Ada's Mac", relays: [], lookup: .none, addrs: [], wss: nil)
        try await irohDial(0).give(.welcomed(session: session, welcome: stranger))
        #expect(await until { session.isClosed })
        #expect(!socket.isClosed, "the session stays on wss://")
        #expect(model.pairing?.irohPrimary != true)
        #expect(model.pairing?.hostName == "Ada's Mac", "nothing of that welcome is kept")
        #expect(model.pairing?.iroh?.relays == fakeDaemon.relays)
    }

    // MARK: A move's session that ends while it waits

    /// Answers every call the phone sent on `socket` so far, and every later one.
    private func answerEveryCall(_ socket: WssSocket) throws {
        socket.responder = answersCalls
        for call in socket.calls {
            guard let id = call["id"], let host = call["host"] else { continue }
            let result: JSONValue = ["type": "result", "host": host, "id": id, "result": [:]]
            socket.deliver(String(decoding: try JSONCoding.encoder.encode(result), as: UTF8.self))
        }
    }

    @Test func aMoveWhoseSessionEndedWhileItWaitedDialsBesideAgainAtOnce() async throws {
        try pairings.save(onWss)
        let socket = WssSocket([challenge, welcome()])
        wss.enqueue(socket)
        let model = model()
        model.start()
        #expect(await until { model.store.connection == .open })
        // A call in flight on wss:// holds the move back.
        let call = Task { try await model.store.call(host: "h1", "snapshot") }
        #expect(await until { socket.calls.count == 1 })
        let waiting = FakeSession()
        try await irohDial(0).give(.welcomed(session: waiting, welcome: fakeWelcome()))
        var held = false
        for _ in 0..<500 where !held {
            held = await model.store.hasConnectionWaitingToMove()
            if !held { try await Task.sleep(for: .milliseconds(10)) }
        }
        try #require(held, "the move's session waits for the call in flight")
        // The computer closes the session nobody reads.
        waiting.end(.closed(code: 1013, reason: ""))
        try answerEveryCall(socket)
        _ = try await call.value

        let again = try await irohDial(1)
        #expect(again.claim == nil, "dialled again at once, with no network change: a held-back session is no failure")
        #expect(!socket.isClosed, "still on wss:// meanwhile")
        #expect(model.pairing?.irohPrimary != true)
        let session = FakeSession()
        session.responder = answersCalls
        again.give(.welcomed(session: session, welcome: fakeWelcome()))
        #expect(await until { model.pairing?.irohPrimary == true }, "the next one moves")
        #expect(await until { socket.isClosed })
    }

    @Test func aMoveWhoseSessionHadEndedWhenOfferedWithACallInFlightIsAFailure() async throws {
        try pairings.save(onWss)
        let socket = WssSocket([challenge, welcome()])
        wss.enqueue(socket)
        let model = model()
        model.start()
        #expect(await until { model.store.connection == .open })
        let call = Task { try await model.store.call(host: "h1", "snapshot") }
        #expect(await until { socket.calls.count == 1 })
        let ended = FakeSession()
        ended.end(.closed(code: 1013, reason: ""))
        try await irohDial(0).give(.welcomed(session: ended, welcome: fakeWelcome()))
        #expect(await until { endpoints.client(0)?.isClosed == true }, "a failed move")
        try answerEveryCall(socket)
        _ = try await call.value
        #expect(await until(.milliseconds(500)) { endpoints.dialCount > 1 } == false, "no dial again once the call settles")
        model.networkChanged()
        _ = try await irohDial(1)
    }

    @Test func aMoveWhoseSessionHadEndedBeforeItCouldWaitWaitsForTheNextNetworkChange() async throws {
        try pairings.save(onWss)
        let socket = WssSocket([challenge, welcome()])
        socket.responder = answersCalls
        wss.enqueue(socket)
        let model = model()
        model.start()
        #expect(await until { model.store.connection == .open })
        let ended = FakeSession()
        ended.end(.closed(code: 1013, reason: ""))
        try await irohDial(0).give(.welcomed(session: ended, welcome: fakeWelcome()))
        #expect(await until(.milliseconds(500)) { endpoints.dialCount > 1 } == false, "no dial again at once: it never waited")
        #expect(model.pairing?.irohPrimary != true)
        #expect(!socket.isClosed)
        model.networkChanged()
        _ = try await irohDial(1)
    }

    // MARK: The rollback fallback

    /// A pairing made over Iroh with a computer that serves no `wss://` now.
    private var irohOnly: DirectPairing { DirectPairing(iroh: fakeDaemon, wss: nil, hostId: "h1", hostName: "Ada's Mac", device: "d1") }

    @Test func theFallbackIsStoredFromEachWelcomeAndAWelcomeWithoutOneKeepsIt() async throws {
        try pairings.save(irohOnly)
        try transportKeys.save(secret)
        let model = model()
        model.start()
        let session = FakeSession()
        session.responder = answersCalls
        try await irohDial(0).give(.welcomed(session: session, welcome: fakeWelcome(fallback: fallbackPath)))
        #expect(await until { model.pairing?.fallback == fallbackPath })
        #expect(try pairings.load()?.fallback == fallbackPath, "saved with the pairing")
        #expect(model.pairing?.wss == nil, "separate from the path served now")

        // The next welcome names another; then one names none.
        session.end(.unreachable("the computer went away"))
        let next = FakeSession()
        next.responder = answersCalls
        try await irohDial(1).give(.welcomed(session: next, welcome: fakeWelcome(fallback: movedFallback)))
        #expect(await until { model.pairing?.fallback == movedFallback }, "each welcome's replaces the one before")
        next.end(.unreachable("the computer went away"))
        let plain = FakeSession()
        plain.responder = answersCalls
        try await irohDial(2).give(.welcomed(session: plain, welcome: fakeWelcome()))
        #expect(await until { model.store.connection == .open })
        #expect(model.pairing?.fallback == movedFallback, "a welcome without one clears nothing")

        // One that is not a pinned wss:// address is not taken.
        plain.end(.unreachable("the computer went away"))
        let notPinned = WssDetails(url: URL(string: "https://100.101.102.103:8722/client")!, pin: Data(repeating: 0xF3, count: 32))
        try await irohDial(3).give(.welcomed(session: FakeSession(), welcome: fakeWelcome(fallback: notPinned)))
        #expect(await until { model.store.connection == .open })
        let shortPin = WssDetails(url: URL(string: "wss://100.101.102.103:8722/client")!, pin: Data(repeating: 0xF3, count: 8))
        #expect(!shortPin.isPinnedWss && !notPinned.isPinnedWss)
        #expect(model.pairing?.fallback == movedFallback, "only a pinned wss:// address is taken")
        #expect(wss.openings == 0)
    }

    /// A welcome that replaces the saved fallback rebuilds the pinned path:
    /// the next dial after Iroh fails pins the new one, with no relaunch.
    @Test func aReplacedFallbackIsTheOneDialledWhenIrohNextFails() async throws {
        var pairing = irohOnly
        pairing.fallback = fallbackPath
        try pairings.save(pairing)
        try transportKeys.save(secret)
        let rolledBack = WssSocket([challenge, welcome(offering: nil), hosts])
        rolledBack.responder = answersCalls
        wss.enqueue(rolledBack)
        let model = model()
        model.start()
        let first = FakeSession()
        first.responder = answersCalls
        try await irohDial(0).give(.welcomed(session: first, welcome: fakeWelcome(fallback: movedFallback)))
        #expect(await until { model.pairing?.fallback == movedFallback })
        first.end(.unreachable("the computer went away"))
        try await irohDial(1).fail(.unreachable("no path"))
        #expect(await until(.seconds(10)) { model.store.connection == .open && wss.openings == 1 })
        #expect(wss.dialledPins == [movedFallback.pin], "dialled on the replacing welcome's fallback, never the one saved before")
    }

    /// A path served now that a welcome names later, on a pairing holding a
    /// fallback, rebuilds the pinned path too: it is the one dialled next.
    @Test func aServedPathNamedLaterIsTheOneDialledWhenIrohNextFails() async throws {
        var pairing = irohOnly
        pairing.fallback = fallbackPath
        try pairings.save(pairing)
        try transportKeys.save(secret)
        let served = WssSocket([challenge, welcome(), hosts])
        served.responder = answersCalls
        wss.enqueue(served)
        let model = model()
        model.start()
        let first = FakeSession()
        first.responder = answersCalls
        try await irohDial(0).give(.welcomed(session: first, welcome: fakeWelcome(wss: WssDetails(url: url, pin: pin))))
        #expect(await until { model.pairing?.wss != nil })
        first.end(.unreachable("the computer went away"))
        try await irohDial(1).fail(.unreachable("no path"))
        #expect(await until(.seconds(10)) { model.store.connection == .open && wss.openings == 1 })
        #expect(wss.dialledPins == [pin], "dialled on the path served now, learned after the store was made, never the fallback")
    }

    @Test func theFallbackIsNeverDialledWhileIrohWorks() async throws {
        var pairing = irohOnly
        pairing.fallback = fallbackPath
        try pairings.save(pairing)
        try transportKeys.save(secret)
        let model = model()
        model.start()
        let session = FakeSession()
        session.responder = answersCalls
        try await irohDial(0).give(.welcomed(session: session, welcome: fakeWelcome(fallback: fallbackPath)))
        #expect(await until { model.store.connection == .open })
        _ = try await model.store.call(host: "h1", "snapshot")
        var races = try #require(endpoints.client(0)).races.makeAsyncIterator()
        model.foregrounded()
        try #require(await races.next()).settle(.success(.kept))
        model.networkChanged()
        #expect(await until(.milliseconds(300)) { wss.openings > 0 } == false, "never while Iroh works")
    }

    /// The round trip: paired over Iroh, rolled back and reached through the
    /// fallback, then updated again, and back on Iroh with no user action,
    /// never stranded on a `wss://` path the updated build does not serve.
    @Test func aPhonePairedOverIrohRidesARollbackOnTheFallbackAndIsBackOnIrohOnceUpdatedAgain() async throws {
        try pairings.save(irohOnly)
        try transportKeys.save(secret)
        // A pre-Iroh build of the computer, rolled back to, serves the fallback.
        let rolledBack = WssSocket([challenge, welcome(offering: nil), hosts])
        rolledBack.responder = answersCalls
        wss.enqueue(rolledBack)
        let model = model()
        model.start()
        // Learned from a welcome after the store was made: used with no new store.
        let first = FakeSession()
        first.responder = answersCalls
        try await irohDial(0).give(.welcomed(session: first, welcome: fakeWelcome(fallback: fallbackPath)))
        #expect(await until { model.pairing?.fallback == fallbackPath })
        first.end(.unreachable("the computer went away"))
        try await irohDial(1).fail(.unreachable("no path"))
        #expect(await until(.seconds(10)) { model.store.connection == .open && wss.openings == 1 }, "then the fallback, on the backoff")
        #expect(pins.all == [fallbackPath.pin], "pinned as the fallback names it")
        #expect(model.pairing?.irohPrimary == true, "the fallback never comes first: a computer updated again serves none")
        #expect(endpoints.client(0)?.isClosed != true, "and Iroh's endpoint stays")

        // Updated again: the fallback is no longer served, and the next
        // dial, Iroh first, reaches the computer.
        rolledBack.end(URLError(.networkConnectionLost))
        let again = try await irohDial(2)
        let session = FakeSession()
        session.responder = answersCalls
        again.give(.welcomed(session: session, welcome: fakeWelcome()))
        #expect(await until { model.store.connection == .open })
        _ = try await model.store.call(host: "h1", "snapshot")
        #expect(session.sentFrames.contains { $0["call"]?.stringValue == "snapshot" }, "over Iroh")
        #expect(model.pairing?.irohPrimary == true)
        // And every reconnect after stays there, never dialling wss:// first.
        session.end(.unreachable("a network change"))
        let later = try await irohDial(3)
        later.give(.welcomed(session: FakeSession(), welcome: fakeWelcome()))
        #expect(await until { model.store.connection == .open })
        #expect(wss.openings == 1, "the fallback was dialled once, during the rollback only")
    }

    /// A pairing with a path served now and a fallback, rolled back over
    /// the served path: that path comes first, as in any rollback, and the
    /// fallback is never dialled; updated again, it moves back to Iroh.
    @Test func aPairingWithAServedPathAndAFallbackIsRolledBackOverTheServedPath() async throws {
        var pairing = irohOnly
        pairing.url = url
        pairing.pin = pin
        pairing.fallback = fallbackPath
        try pairings.save(pairing)
        try transportKeys.save(secret)
        let rolledBack = WssSocket([challenge, welcome(offering: nil), hosts])
        rolledBack.responder = answersCalls
        wss.enqueue(rolledBack)
        let model = model()
        model.start()
        try await irohDial(0).fail(.unreachable("no path"))
        #expect(await until(.seconds(10)) { model.store.connection == .open && wss.openings == 1 })
        #expect(pins.all == [pin], "the served path, never the fallback")
        #expect(await until { model.pairing?.irohPrimary == false }, "a served path comes first after a rollback")
        #expect(model.pairing?.fallback == fallbackPath, "the fallback is kept")
        #expect(await until { endpoints.client(0)?.isClosed == true }, "and Iroh's endpoint is released")

        // Updated again: its welcome offers Iroh, and the pairing moves back.
        let updated = WssSocket([challenge, welcome(), hosts])
        updated.responder = answersCalls
        wss.enqueue(updated)
        rolledBack.end(URLError(.networkConnectionLost))
        let back = try await irohDial(1)
        back.give(.welcomed(session: FakeSession(), welcome: fakeWelcome()))
        #expect(await until { model.pairing?.irohPrimary == true })
        #expect(pins.all == [pin], "the fallback never used")
    }

    @Test func theServedWssPathComesBeforeTheFallbackWhenIrohReachesNothing() async throws {
        var pairing = irohOnly
        pairing.url = url
        pairing.pin = pin
        pairing.fallback = fallbackPath
        try pairings.save(pairing)
        try transportKeys.save(secret)
        let served = WssSocket([challenge, welcome(), hosts])
        served.responder = answersCalls
        wss.enqueue(served)
        let model = model()
        model.start()
        try await irohDial(0).fail(.unreachable("no path"))
        #expect(await until(.seconds(10)) { model.store.connection == .open && wss.openings == 1 })
        #expect(pins.all == [pin], "the path served now, never the fallback, while there is one")
    }

    // MARK: Endpoints released

    @Test func aComputerWithoutIrohReleasesTheEndpointOfAPairingThatNeverMoved() async throws {
        try pairings.save(onWss)
        let first = WssSocket([challenge, welcome(), hosts])
        first.responder = answersCalls
        wss.enqueue(first)
        let model = model()
        model.start()
        let move = try await irohDial(0)
        // Rolled back before the move answered: the next welcome offers none.
        let rolledBack = WssSocket([challenge, welcome(offering: nil), hosts])
        rolledBack.responder = answersCalls
        wss.enqueue(rolledBack)
        first.end(URLError(.networkConnectionLost))
        #expect(await until(.seconds(10)) { wss.openings == 2 && model.store.connection == .open })
        #expect(await until { move.isCancelled }, "the move's dial ends")
        #expect(await until { endpoints.client(0)?.isClosed == true }, "and its endpoint, though the pairing never moved")
        #expect(model.pairing?.irohPrimary != true)
        #expect(try transportKeys.load() == secret, "the saved transport key stays, for when Iroh is offered again")
        model.networkChanged()
        #expect(await until(.milliseconds(300)) { endpoints.dialCount > 1 } == false, "nothing dials a computer without Iroh")
    }

    @Test func anOfferOfAnotherEndpointDuringAMoveEndsTheMoveAndReleasesItsEndpoint() async throws {
        try pairings.save(onWss)
        let first = WssSocket([challenge, welcome(), hosts])
        first.responder = answersCalls
        wss.enqueue(first)
        let model = model()
        model.start()
        let move = try await irohDial(0)
        // Before the move's dial answers, the computer comes back over
        // wss:// offering another endpoint: the move ends there.
        let other = WssSocket([challenge, welcome(offering: otherEndpoint), hosts])
        other.responder = answersCalls
        wss.enqueue(other)
        first.end(URLError(.networkConnectionLost))
        #expect(await until(.seconds(10)) { wss.openings == 2 && model.store.connection == .open })
        #expect(await until { move.isCancelled }, "the move's dial ends")
        #expect(await until { endpoints.client(0)?.isClosed == true }, "and its endpoint is released")
        let late = FakeSession()
        move.give(.welcomed(session: late, welcome: fakeWelcome()))
        #expect(await until(.milliseconds(300)) { model.pairing?.irohPrimary == true } == false, "nothing moves")
        #expect(model.pairing?.iroh == fakeDaemon)
        model.networkChanged()
        #expect(await until(.milliseconds(300)) { endpoints.dialCount > 1 } == false, "and nothing dials an endpoint not offered")
    }

    @Test func aMoveThatFailsReleasesItsEndpointAndTheNextIsMadeFromTheSavedKey() async throws {
        try pairings.save(onWss)
        let socket = WssSocket([challenge, welcome(), hosts])
        socket.responder = answersCalls
        wss.enqueue(socket)
        let model = model()
        model.start()
        try await irohDial(0).fail(.unreachable("no path"))
        #expect(await until { endpoints.client(0)?.isClosed == true }, "no endpoint stays up after a move that failed")
        #expect(endpoints.count == 1)
        model.networkChanged()
        let again = try await irohDial(1)
        #expect(endpoints.count == 2, "the next move makes its endpoint again")
        #expect(try transportKeys.load() == secret, "from the saved transport key")
        again.give(.welcomed(session: FakeSession(), welcome: fakeWelcome()))
        #expect(await until { model.pairing?.irohPrimary == true })
    }

    // MARK: Another target

    @Test func aVersion1PairingWhileOnIrohEndsTheOldEndpointAndForgetsItsTransportKey() async throws {
        let (model, session) = try await connectedOverIroh()
        let old = try #require(endpoints.client(0))
        let bob = WssSocket([challenge, bobWelcome, hosts])
        bob.responder = answersCalls
        wss.enqueue(bob)
        model.pair(link: bobLink)
        #expect(await until { model.pairing?.hostId == "h2" })
        #expect(await until { session.isClosed }, "the old River Pilot's session ends")
        #expect(await until { old.isClosed }, "and its endpoint")
        #expect(try transportKeys.load() == nil, "the old pairing's transport key goes with it")
        #expect(model.pairing?.iroh == nil)
    }

    /// A moved pairing, connected over Iroh on the first endpoint.
    private func connectedOverIroh() async throws -> (AppModel, FakeSession) {
        try pairings.save(moved)
        try transportKeys.save(secret)
        let model = model()
        model.start()
        let session = FakeSession()
        session.responder = answersCalls
        try await irohDial(0).give(.welcomed(session: session, welcome: fakeWelcome()))
        #expect(await until { model.store.connection == .open })
        return (model, session)
    }

    @Test func pairingAnotherRiverPilotEndsTheConnectionToTheOldOneAndItsEndpoint() async throws {
        let (model, session) = try await connectedOverIroh()
        let old = try #require(endpoints.client(0))
        model.pair(link: otherLink)
        let pairing = try await irohDial(1)
        #expect(pairing.claim?.code == otherCode)
        #expect(!session.isClosed, "the River Pilot paired with stays until the new one welcomes the phone")
        pairing.give(.welcomed(session: FakeSession(), welcome: otherWelcome))

        #expect(await until { model.pairing?.hostId == "h2" })
        #expect(await until { session.isClosed }, "the old River Pilot's session ends")
        #expect(old.isClosed, "and its endpoint")
        model.foregrounded()
        #expect(await until(.milliseconds(300)) { old.raceCount > 0 } == false, "no race on the old River Pilot's session")
        let store = try await irohDial(2)
        #expect(store.daemon.endpointId == otherEndpoint, "the store dials the new River Pilot only")
        #expect(store.claim == nil)
    }

    @Test func forgettingTheRiverPilotEndsItsConnectionAndEndpoint() async throws {
        let (model, session) = try await connectedOverIroh()
        let old = try #require(endpoints.client(0))
        await model.forget()
        #expect(model.pairing == nil)
        #expect(await until { session.isClosed })
        #expect(old.isClosed)
        model.foregrounded()
        model.networkChanged()
        #expect(await until(.milliseconds(300)) { endpoints.dialCount > 1 || old.raceCount > 0 } == false, "nothing dials the forgotten River Pilot")
    }

    @Test func cancellingAPairingKeepsTheRiverPilotAlreadyPairedConnected() async throws {
        let (model, session) = try await connectedOverIroh()
        model.pair(link: otherLink)
        let pairing = try await irohDial(1)
        model.cancelPairing()
        #expect(await until { pairing.isCancelled })
        #expect(endpoints.client(1)?.isClosed == true, "the new pairing's endpoint ends")
        #expect(!session.isClosed, "the River Pilot already paired stays connected")
        #expect(model.pairing?.hostId == "h1")
        #expect(model.store.connection == .open)
    }

    // MARK: Never re-pointed

    @Test func aMovedPairingTakesNothingFromAWssWelcomeOfferingAnotherEndpoint() async throws {
        try pairings.save(moved)
        try transportKeys.save(secret)
        let socket = WssSocket([challenge, welcome(offering: otherEndpoint), hosts])
        socket.responder = answersCalls
        wss.enqueue(socket)
        let model = model()
        model.start()
        try await irohDial(0).fail(.unreachable("no path"))
        #expect(await until { model.store.connection == .open })
        #expect(await until { model.startupError?.contains("Pair again") == true })
        #expect(model.pairing?.iroh == fakeDaemon, "nothing of the offer is taken: not its id, relays, lookup or addresses")
        #expect(try pairings.load()?.iroh == fakeDaemon, "nor saved")
        model.networkChanged()
        #expect(await until(.milliseconds(300)) { endpoints.dialCount > 1 } == false)
        #expect(endpoints.allDials.allSatisfy { $0.daemon.endpointId == fakeDaemon.endpointId }, "never dialled")
    }

    @Test func afterARollbackTheMovedEndpointStaysAndAnotherIsStillRefused() async throws {
        try pairings.save(moved)
        try transportKeys.save(secret)
        let rolledBack = WssSocket([challenge, welcome(offering: nil), hosts])
        rolledBack.responder = answersCalls
        let other = WssSocket([challenge, welcome(offering: otherEndpoint), hosts])
        other.responder = answersCalls
        wss.enqueue(rolledBack)
        wss.enqueue(other)
        let model = model()
        model.start()
        try await irohDial(0).fail(.unreachable("no path"))
        #expect(await until { model.pairing?.irohPrimary == false })
        #expect(model.pairing?.iroh?.endpointId == fakeDaemon.endpointId, "a rollback keeps the endpoint the phone moved to")
        rolledBack.end(URLError(.networkConnectionLost))
        #expect(await until(.seconds(10)) { wss.openings == 2 && model.store.connection == .open })
        #expect(await until { model.startupError?.contains("Pair again") == true })
        #expect(model.pairing?.iroh == fakeDaemon)
        #expect(endpoints.allDials.allSatisfy { $0.daemon.endpointId == fakeDaemon.endpointId }, "another endpoint is never dialled")
    }

    // MARK: No dial loop

    @Test func aMovedPairingWelcomedAsAnotherDeviceFallsBackAndWaitsForTheNextNetworkChange() async throws {
        try pairings.save(moved)
        try transportKeys.save(secret)
        let socket = WssSocket([challenge, welcome(), hosts])
        socket.responder = answersCalls
        wss.enqueue(socket)
        let model = model()
        model.start()
        let stranger = FakeSession()
        try await irohDial(0).give(.welcomed(session: stranger, welcome: fakeWelcome(device: "d2")))
        #expect(await until { stranger.isClosed }, "its session is never served")
        #expect(await until { model.store.connection == .open && wss.openings == 1 }, "the pinned older path")
        #expect(await until(.milliseconds(500)) { endpoints.dialCount > 1 } == false, "no dial again at once")

        model.networkChanged()
        let again = try await irohDial(1)
        again.give(.welcomed(session: FakeSession(), welcome: fakeWelcome(device: "d2")))
        #expect(await until(.milliseconds(500)) { endpoints.dialCount > 2 } == false, "one dial for each network change")
        #expect(model.pairing?.device == "d1")
    }

    @Test func anIrohOnlyPairingWelcomedAsAnotherDeviceStopsUntilTheNextNetworkChange() async throws {
        try pairings.save(DirectPairing(iroh: fakeDaemon, wss: nil, hostId: "h1", hostName: "Ada's Mac", device: "d1"))
        try transportKeys.save(secret)
        let model = model()
        model.start()
        let stranger = FakeSession()
        try await irohDial(0).give(.welcomed(session: stranger, welcome: fakeWelcome(host: "h2")))
        #expect(await until { stranger.isClosed })
        #expect(await until { if case .offline = model.store.connection { true } else { false } })
        #expect(await until(.milliseconds(500)) { endpoints.dialCount > 1 } == false, "no dial again at once, nor on the backoff")
        model.networkChanged()
        let again = try await irohDial(1)
        let session = FakeSession()
        session.responder = answersCalls
        again.give(.welcomed(session: session, welcome: fakeWelcome()))
        #expect(await until { model.store.connection == .open }, "the next network change tries once more")
    }

    // MARK: Endpoints and the Keychain

    @Test func aRolledBackPairingReleasesItsEndpointUntilTheComputerOffersIrohAgain() async throws {
        try pairings.save(moved)
        try transportKeys.save(secret)
        let rolledBack = WssSocket([challenge, welcome(offering: nil), hosts])
        rolledBack.responder = answersCalls
        wss.enqueue(rolledBack)
        let model = model()
        model.start()
        try await irohDial(0).fail(.unreachable("no path"))
        #expect(await until { model.pairing?.irohPrimary == false })
        #expect(await until { endpoints.client(0)?.isClosed == true }, "no endpoint stays bound for a computer without Iroh")

        let updated = WssSocket([challenge, welcome(), hosts])
        updated.responder = answersCalls
        wss.enqueue(updated)
        rolledBack.end(URLError(.networkConnectionLost))
        let move = try await irohDial(1)
        #expect(endpoints.count == 2, "a new endpoint, from the saved transport key, for the move")
        move.give(.welcomed(session: FakeSession(), welcome: fakeWelcome()))
        #expect(await until { model.pairing?.irohPrimary == true })
    }

    @Test func aKeychainThatCannotAnswerAtLaunchIsAskedAgainOnComingToTheFront() async throws {
        try pairings.save(moved)
        let locked = LockedTransportKeys()
        try locked.save(secret)
        let model = model(transportKeys: locked)
        model.start()
        #expect(model.startupError != nil)
        #expect(model.pairing != nil, "the pairing stays: nothing says it cannot work")
        #expect(endpoints.dialCount == 0)

        locked.unlock()
        model.foregrounded()
        let dial = try await irohDial(0)
        let session = FakeSession()
        session.responder = answersCalls
        dial.give(.welcomed(session: session, welcome: fakeWelcome()))
        #expect(await until { model.store.connection == .open })
        #expect(model.startupError == nil)
    }

    @Test func thePathShownIsTheIrohSessionsFromItsStartAndNoneOnWss() async throws {
        try pairings.save(moved)
        try transportKeys.save(secret)
        let rolledBack = WssSocket([challenge, welcome(offering: nil), hosts])
        rolledBack.responder = answersCalls
        wss.enqueue(rolledBack)
        let model = model()
        model.start()
        let session = FakeSession()
        session.responder = answersCalls
        try await irohDial(0).give(.welcomed(session: session, welcome: fakeWelcome()))
        #expect(await until { model.connectionPath == session.path }, "the path the session starts on, before any change")

        session.end(.unreachable("the computer went away"))
        try await irohDial(1).fail(.unreachable("no path"))
        #expect(await until(.seconds(10)) { model.store.connection == .open && wss.openings == 1 })
        #expect(await until { model.connectionPath == nil }, "on wss:// there is no Iroh path to show")
    }

    @Test func aMovedPhoneUsesPinnedWssOnlyWhenIrohReachesNothingAndARolledBackComputerKeepsItThere() async throws {
        try pairings.save(moved)
        try transportKeys.save(secret)
        let rolledBack = WssSocket([challenge, welcome(offering: nil), hosts])
        rolledBack.responder = answersCalls
        wss.enqueue(rolledBack)
        let model = model()
        model.start()
        let first = try await irohDial(0)
        #expect(wss.openings == 0, "Iroh comes first")
        first.fail(.unreachable("no path"))

        #expect(await until { model.store.connection == .open })
        #expect(wss.openings == 1, "then today's pinned path")
        #expect(await until { model.pairing?.irohPrimary == false }, "a rolled-back computer: the older path comes first again")
        #expect(try pairings.load()?.irohPrimary == false)
        model.networkChanged()
        #expect(await until(.milliseconds(300)) { endpoints.dialCount > 1 } == false, "no Iroh until the computer offers it again")

        // The computer is updated again: its next welcome offers Iroh, and the phone moves back.
        let updated = WssSocket([challenge, welcome(), hosts])
        updated.responder = answersCalls
        wss.enqueue(updated)
        rolledBack.end(URLError(.networkConnectionLost))
        let back = try await irohDial(1)
        back.give(.welcomed(session: FakeSession(), welcome: fakeWelcome()))
        #expect(await until { model.pairing?.irohPrimary == true })
        #expect(updated.isClosed)
    }

    @Test func aMovedPhoneThatFallsBackToAnUpdatedComputerTriesIrohAgainOnlyAtTheNextEvent() async throws {
        try pairings.save(moved)
        try transportKeys.save(secret)
        let socket = WssSocket([challenge, welcome(), hosts])
        socket.responder = answersCalls
        wss.enqueue(socket)
        let model = model()
        model.start()
        try await irohDial(0).fail(.unreachable("UDP blocked"))
        #expect(await until { model.store.connection == .open })
        #expect(await until { model.pairing?.irohPrimary == false })
        #expect(await until(.milliseconds(300)) { endpoints.dialCount > 1 } == false, "Iroh just failed: no second dial for this welcome")
        model.networkChanged()
        _ = try await irohDial(1)
    }

    @Test func aRefusalOverIrohNeverFallsBackToWss() async throws {
        try pairings.save(moved)
        try transportKeys.save(secret)
        wss.enqueue(WssSocket([challenge, welcome(), hosts]))
        let model = model()
        model.start()
        try await irohDial(0).fail(.closed(code: Direct.closeNotPaired, reason: Direct.Reason.revoked))
        #expect(await until { model.pairing == nil })
        #expect(wss.openings == 0, "a removed phone gets no second way in")
        #expect(try transportKeys.load() == nil)
    }

    @Test func anOfferOfAnotherEndpointNeverRepointsThePairing() async throws {
        var known = onWss
        known.iroh = fakeDaemon
        known.irohPrimary = false
        try pairings.save(known)
        let socket = WssSocket([challenge, welcome(offering: otherEndpoint), hosts])
        socket.responder = answersCalls
        wss.enqueue(socket)
        let model = model()
        model.start()
        #expect(await until { model.store.connection == .open })
        #expect(await until { model.startupError?.contains("Pair again") == true })
        #expect(endpoints.dialCount == 0, "no dial to an endpoint the phone was not paired with")
        #expect(model.pairing?.iroh?.endpointId == fakeDaemon.endpointId)
        model.networkChanged()
        #expect(await until(.milliseconds(300)) { endpoints.dialCount > 0 } == false)
    }

    @Test func aRemovalOfAMovedPairingUsesPinnedWssWhenIrohReachesNothing() async throws {
        try removals.save([PendingRemoval(pairing: moved, transportSecret: secret)])
        let socket = WssSocket([challenge, welcome()])
        socket.responder = answersCalls
        wss.enqueue(socket)
        let model = model()
        model.start()
        try await irohDial(0).fail(.unreachable("no path"))
        #expect(await until { (try? removals.load())?.isEmpty == true })
        #expect(socket.calls.map { $0["call"]?.stringValue } == ["unpair"])
    }
}

