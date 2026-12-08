import RiverPilotKit
import Foundation
import Testing

@testable import RiverPilot

/// A River Pilot daemon's end of one socket: it sends `incoming`, records what the
/// phone sends, and then holds the socket open, or ends it with `ending`.
private final class DaemonSocket: WebSocketConnection, @unchecked Sendable {
    private let lock = NSLock()
    private var incoming: [String]
    private let ending: (any Error)?
    private var waiter: CheckedContinuation<String, any Error>?
    private(set) var closed = false
    private(set) var sent: [String] = []

    /// Whether `close` ends a receive; a socket that ignores it stands for a
    /// handshake that finishes after its store went.
    private let honoursClose: Bool
    private var released: (any Error)?
    private(set) var receiveEnded = false

    init(_ incoming: [String], ending: (any Error)? = nil, honoursClose: Bool = true) {
        self.incoming = incoming
        self.ending = ending
        self.honoursClose = honoursClose
    }

    /// Ends a receive held open with `error`, closed or not.
    func release(_ error: any Error) {
        let pending: CheckedContinuation<String, any Error>? = lock.withLock {
            released = error
            receiveEnded = true
            defer { waiter = nil }
            return waiter
        }
        pending?.resume(throwing: error)
    }

    func send(_ text: String) async throws { lock.withLock { sent.append(text) } }

    func receive() async throws -> String {
        try await withCheckedThrowingContinuation { continuation in
            let next: Result<String, any Error>? = lock.withLock {
                if !incoming.isEmpty { return .success(incoming.removeFirst()) }
                if let released { return .failure(released) }
                if closed && honoursClose { return .failure(URLError(.networkConnectionLost)) }
                if let ending { return .failure(ending) }
                waiter = continuation
                return nil
            }
            if let next { continuation.resume(with: next) }
        }
    }

    func ping() async throws {}

    func close() {
        let pending: CheckedContinuation<String, any Error>? = lock.withLock {
            closed = true
            guard honoursClose else { return nil }
            defer { waiter = nil }
            return waiter
        }
        pending?.resume(throwing: URLError(.networkConnectionLost))
    }
}

/// Hands out sockets in order and records how each was to be trusted.
private final class DaemonTransport: WebSocketOpener, @unchecked Sendable {
    private let lock = NSLock()
    private var sockets: [DaemonSocket]
    private(set) var opened: [DaemonSocket] = []
    private var dialled: [URL] = []
    var trust: [ServerTrust] = []

    init(_ sockets: [DaemonSocket]) { self.sockets = sockets }

    /// Every address a socket was asked for, in order.
    var urls: [URL] { lock.withLock { dialled } }

    func open(_ request: URLRequest) async throws -> any WebSocketConnection {
        let next: DaemonSocket? = lock.withLock {
            if let url = request.url { dialled.append(url) }
            guard !sockets.isEmpty else { return nil }
            let socket = sockets.removeFirst()
            opened.append(socket)
            return socket
        }
        guard let next else { throw URLError(.cannotConnectToHost) }
        return next
    }
}

/// A transport whose sockets never open: each attempt waits until it is
/// cancelled, as a dial into a network that drops every packet does.
private final class SilentTransport: WebSocketOpener, @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0

    var attempts: Int { lock.withLock { count } }

    func open(_ request: URLRequest) async throws -> any WebSocketConnection {
        lock.withLock { count += 1 }
        try await Task.sleep(for: .seconds(3600))
        throw URLError(.timedOut)
    }
}

/// A clock the test moves by hand: a sleep ends once the test has advanced
/// the clock past its end, and throws `CancellationError` if its task is
/// cancelled first.
private final class ManualClock: @unchecked Sendable {
    private struct Sleeper {
        let end: Duration
        let continuation: CheckedContinuation<Void, any Error>
    }

    private let lock = NSLock()
    private var now = Duration.zero
    private var sleepers: [UUID: Sleeper] = [:]

    var sleeping: Int { lock.withLock { sleepers.count } }

    func sleep(for length: Duration) async throws {
        let id = UUID()
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, any Error>) in
                let ready: Result<Void, any Error>? = lock.withLock {
                    if Task.isCancelled { return .failure(CancellationError()) }
                    if length <= .zero { return .success(()) }
                    sleepers[id] = Sleeper(end: now + length, continuation: continuation)
                    return nil
                }
                if let ready { continuation.resume(with: ready) }
            }
        } onCancel: {
            let sleeper = lock.withLock { sleepers.removeValue(forKey: id) }
            sleeper?.continuation.resume(throwing: CancellationError())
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
        for sleeper in due { sleeper.continuation.resume() }
    }
}

private let pin = Data(repeating: 0xA5, count: 32)
private let code = Data(repeating: 0x5C, count: 32).base64URL
private let link =
    "river-pilot://pair?v=1&url=wss%3A%2F%2Fada-mac.tail1234.ts.net%3A8722%2Fclient&pin=\(pin.base64URL)&code=\(code)&host=h1&name=Ada%27s%20Mac"
private let challenge = #"{"type":"challenge","protocol":1,"nonce":"\#(Data(count: 32).base64URL)"}"#
private let welcome = #"{"type":"welcome","device":"d1","host":{"id":"h1","name":"Ada's Mac","protocol":1,"version":"0.1.0"}}"#
private let hosts = #"{"type":"hosts","hosts":[{"id":"h1","name":"Ada's Mac","protocol":1,"version":"0.1.0"}]}"#

@MainActor
private func until(_ condition: () -> Bool) async -> Bool {
    let deadline = ContinuousClock.now + .seconds(5)
    while ContinuousClock.now < deadline {
        if condition() { return true }
        try? await Task.sleep(for: .milliseconds(5))
    }
    return condition()
}

@MainActor
struct AppModelTests {
    private func model(
        _ transport: DaemonTransport, pairings: InMemoryDirectPairingStore = InMemoryDirectPairingStore()
    ) -> AppModel {
        AppModel(
            keys: InMemoryDeviceKeyStore(), pairings: pairings, transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            transport: { trust in
                transport.trust.append(trust)
                return transport
            })
    }

    @Test func openingAThreadShowsItOnTheTabTheUserIsOn() {
        let model = model(DaemonTransport([]))
        let key = ThreadKey(host: "host", thread: "thread")
        for tab in AppTab.allCases {
            model.selectedTab = tab
            model.push(.thread(ThreadKey(host: "host", thread: "earlier")))
            model.open(host: "host", thread: "thread")
            #expect(model.selectedTab == tab)
            #expect(model.path(tab) == [.thread(key)], "the thread replaces what the tab had pushed")
            #expect(model.threadOnScreen == key)
        }
        model.paths[model.selectedTab] = []
        #expect(model.threadOnScreen == nil)
    }

    @Test func aPairingLinkPairsOnceTheRiverPilotWelcomesThePhoneAndTheCodeIsSentOnce() async throws {
        let first = DaemonSocket([challenge, welcome, hosts])
        let again = DaemonSocket([challenge, welcome, hosts])
        let transport = DaemonTransport([first, again])
        let pairings = InMemoryDirectPairingStore()
        let model = model(transport, pairings: pairings)
        model.start()
        #expect(!model.connects, "an unpaired phone has nowhere to connect")

        model.pair(link: link)
        #expect(model.pairingState == .pairing(name: "Ada's Mac"))
        #expect(await until { model.pairing != nil })
        #expect(first.closed, "the socket that spent the code is closed; the store opens its own")
        #expect(model.pairingState == .idle)
        #expect(model.connects)
        let saved = try #require(try pairings.load())
        #expect(saved.url == URL(string: "wss://ada-mac.tail1234.ts.net:8722/client"))
        #expect(saved.pin == pin)
        #expect(saved.hostName == "Ada's Mac" && saved.device == "d1")
        #expect(transport.trust.first == .certificate(pin: pin), "the socket trusts only the pinned key")
        let hello = try JSONCoding.decoder.decode(JSONValue.self, from: Data(try #require(first.sent.first).utf8))
        #expect(hello["pairing"]?["code"]?.stringValue == code)

        // The store's connection proves the key alone; the code is spent.
        #expect(await until { !again.sent.isEmpty })
        let reconnect = try JSONCoding.decoder.decode(JSONValue.self, from: Data(try #require(again.sent.first).utf8))
        #expect(reconnect["pairing"] == nil)
    }

    @Test func aPairingThatReachesNoRiverPilotKeepsTryingAndSaysWhy() async throws {
        let clock = ManualClock()
        let transport = SilentTransport()
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(), pairings: InMemoryDirectPairingStore(), transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            transport: { _ in transport }, sleep: { try await clock.sleep(for: $0) })
        model.start()
        model.pair(link: link)
        #expect(model.pairingState == .pairing(name: "Ada's Mac"))
        // Forty seconds of the pairing's clock, a second at a time, each step
        // taken once the attempt, or the wait before the next, is under way.
        for _ in 0..<40 {
            #expect(await until { clock.sleeping == 1 })
            clock.advance(by: .seconds(1))
        }
        #expect(await until { clock.sleeping == 1 })
        guard case .pairing(let name, let offline?) = model.pairingState else {
            Issue.record("still pairing, saying why: \(model.pairingState)")
            return
        }
        #expect(name == "Ada's Mac")
        #expect(offline == RelayError.connectTimedOut(seconds: 15).errorDescription)
        #expect(transport.attempts >= 2, "an attempt that timed out is tried again")
        #expect(model.pairing == nil)
        model.cancelPairing()
        #expect(model.pairingState == .idle)
    }

    @Test func aCodeSpentByAnAttemptWhoseWelcomeWasLostPairsByTheKeyAlone() async throws {
        let clock = ManualClock()
        // The first attempt's hello pairs the phone, but its welcome never
        // arrives; the code is spent when the next attempt sends it again.
        let lost = DaemonSocket([challenge], ending: URLError(.networkConnectionLost))
        let spent = DaemonSocket([challenge], ending: WebSocketClosed(code: Direct.closeCodeRefused, reason: "This code was already used."))
        let byKey = DaemonSocket([challenge, welcome])
        let transport = DaemonTransport([lost, spent, byKey, DaemonSocket([challenge, welcome, hosts])])
        let pairings = InMemoryDirectPairingStore()
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(), pairings: pairings, transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            transport: { _ in transport }, sleep: { try await clock.sleep(for: $0) })
        model.start()
        model.pair(link: link)
        // The wait after the lost attempt.
        #expect(await until { transport.opened.count == 1 && clock.sleeping == 1 && model.pairingState != .pairing(name: "Ada's Mac") })
        clock.advance(by: .seconds(1))
        #expect(await until { model.pairing != nil })
        #expect(model.pairing?.hostId == "h1" && model.pairing?.device == "d1")
        #expect(model.pairingState == .idle)
        #expect(try pairings.load()?.hostId == "h1")
        let hellos = try [lost, spent, byKey].map { socket in
            try JSONCoding.decoder.decode(JSONValue.self, from: Data(try #require(socket.sent.first).utf8))
        }
        #expect(hellos[0]["pairing"]?["code"]?.stringValue == code)
        #expect(hellos[1]["pairing"]?["code"]?.stringValue == code)
        #expect(hellos[2]["pairing"] == nil, "the key alone, once the code was refused")
    }

    @Test func aCodeRefusedAfterALostAttemptOfAPhoneTheRiverPilotDoesNotKnowSaysTheCodeWasRefused() async throws {
        let clock = ManualClock()
        let transport = DaemonTransport([
            DaemonSocket([challenge], ending: URLError(.networkConnectionLost)),
            DaemonSocket([challenge], ending: WebSocketClosed(code: Direct.closeCodeRefused, reason: "This code was already used.")),
            DaemonSocket([challenge], ending: WebSocketClosed(code: Direct.closeNotPaired, reason: "Not paired.")),
        ])
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(), pairings: InMemoryDirectPairingStore(), transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            transport: { _ in transport }, sleep: { try await clock.sleep(for: $0) })
        model.start()
        model.pair(link: link)
        #expect(await until { transport.opened.count == 1 && clock.sleeping == 1 && model.pairingState != .pairing(name: "Ada's Mac") })
        clock.advance(by: .seconds(1))
        #expect(await until { model.pairingState == .failed("This code was already used.") })
        #expect(transport.opened.count == 3)
        #expect(model.pairing == nil)
    }

    @Test func aRefusedCodePairsNothing() async throws {
        // A River Pilot that would admit this phone's key: a code refused on the
        // first attempt is still a refusal, never a retry by the key alone.
        let transport = DaemonTransport([
            DaemonSocket([challenge], ending: WebSocketClosed(code: Direct.closeCodeRefused, reason: "This code expired.")),
            DaemonSocket([challenge, welcome, hosts]),
        ])
        let pairings = InMemoryDirectPairingStore()
        let model = model(transport, pairings: pairings)
        model.start()
        model.pair(link: link)
        #expect(await until { model.pairingState != .pairing(name: "Ada's Mac") })
        #expect(model.pairingState == .failed("This code expired."))
        #expect(model.pairing == nil)
        #expect(try pairings.load() == nil)
        try await Task.sleep(for: .milliseconds(100))
        #expect(transport.opened.count == 1, "no other socket was opened")
    }

    @Test func aLinkAnotherAppOpensPairsOnlyOnceTheUserConfirmsIt() async throws {
        let socket = DaemonSocket([challenge, welcome, hosts])
        let transport = DaemonTransport([socket])
        let model = model(transport)
        model.start()
        model.handle(url: try #require(URL(string: link)))
        #expect(model.offeredLink?.name == "Ada's Mac")
        #expect(model.pairingState == .idle, "nothing connects before the user confirms")
        #expect(transport.trust.isEmpty)
        model.offeredLink = nil
        #expect(model.pairing == nil)

        model.handle(url: try #require(URL(string: link)))
        let shown = try #require(model.offeredLink)
        // Another app offers its own link while the alert shows the first.
        var other = try #require(URLComponents(string: link))
        other.queryItems = other.queryItems?.map {
            $0.name == "url" ? URLQueryItem(name: "url", value: "wss://intruder.example:8722/client") : $0
        }
        model.handle(url: try #require(other.url))
        #expect(model.offeredLink == shown, "the alert's link stays the one offered")
        model.acceptOfferedLink(shown)
        #expect(model.offeredLink == nil)
        #expect(await until { model.pairing != nil })
        #expect(model.pairing?.url?.host() != "intruder.example")
        #expect(transport.urls.allSatisfy { $0.host() != "intruder.example" }, "the other link's River Pilot is never dialled")
    }

    @Test func anExternalLinkConfirmationTitleStripsBidiOverridesAndControlCharacters() throws {
        let model = model(DaemonTransport([]))
        var spoofed = try #require(URLComponents(string: link))
        spoofed.queryItems = spoofed.queryItems?.map {
            $0.name == "name" ? URLQueryItem(name: "name", value: "Ada\u{202E}caM\u{202D}\n\u{0007}Mac") : $0
        }
        model.handle(url: try #require(spoofed.url))
        #expect(model.offeredLink?.confirmationTitle == "Pair with AdacaMMac?")
        model.offeredLink = nil

        var empty = try #require(URLComponents(string: link))
        empty.queryItems = empty.queryItems?.map {
            $0.name == "name" ? URLQueryItem(name: "name", value: "\u{202E}\u{202D}\n\u{0007}") : $0
        }
        model.handle(url: try #require(empty.url))
        #expect(model.offeredLink?.confirmationTitle == "Pair with this River Pilot?")
    }

    private static let saved = DirectPairing(
        url: URL(string: "wss://old-mac.tail1234.ts.net:8722/client")!, pin: Data(repeating: 0x11, count: 32), hostId: "h0",
        hostName: "Old Mac", device: "d0")

    @Test func aLateRefusalFromAReplacedSlotLeavesTheNewPairingAndDistinctHostsIsolateRefusals() async throws {
        // Re-pairing the same host (h1) advances its slot token: a late 4001 from the replaced
        // slot changes nothing and leaves no notice.
        let sameHostSaved = DirectPairing(
            url: URL(string: "wss://ada-mac.tail1234.ts.net:8722/client")!, pin: pin, hostId: "h1",
            hostName: "Ada's Mac", device: "d1")
        let old = DaemonSocket([], honoursClose: false)
        let transport = DaemonTransport([old, DaemonSocket([challenge, welcome]), DaemonSocket([challenge, welcome, hosts])])
        let model = model(transport, pairings: InMemoryDirectPairingStore(sameHostSaved))
        model.start()
        #expect(await until { transport.opened.count == 1 })
        model.pair(link: link)
        #expect(await until { model.pairingCompletions == 1 })
        let handled = model.refusalsHandled
        old.release(WebSocketClosed(code: Direct.closeNotPaired, reason: "Removed."))
        #expect(await until { model.refusalsHandled == handled + 1 }, "the model saw the replaced slot's refusal")
        #expect(model.pairing?.hostId == "h1", "a refusal from a slot already replaced changes nothing")
        #expect(model.notice == nil)
    }

    @Test func aRefusalOnOneComputerLeavesOtherPairedComputersConnected() async throws {
        // Pairing h1 alongside h0 keeps both; a 4001 on h0 forgets only h0 while h1 stays paired.
        let old = DaemonSocket([], honoursClose: false)
        let transport = DaemonTransport([old, DaemonSocket([challenge, welcome]), DaemonSocket([challenge, welcome, hosts])])
        let model = model(transport, pairings: InMemoryDirectPairingStore(Self.saved))
        model.start()
        #expect(await until { transport.opened.count == 1 })
        model.pair(link: link)
        #expect(await until { model.pairings.map(\.hostId) == ["h0", "h1"] })
        let handled = model.refusalsHandled
        old.release(WebSocketClosed(code: Direct.closeNotPaired, reason: "Removed."))
        #expect(await until { model.refusalsHandled == handled + 1 })
        #expect(await until { model.pairings.map(\.hostId) == ["h1"] })
        #expect(model.notice == "Old Mac removed this phone. Pair again to reconnect.")
    }

    @Test func forgettingARiverPilotLeavesOneThatRePairedMeanwhile() async throws {
        // Re-pairing the same host (h1) while `unpair` is unanswered replaces the old slot,
        // closing its socket and leaving the new h1 pairing intact.
        let sameHostSaved = DirectPairing(
            url: URL(string: "wss://ada-mac.tail1234.ts.net:8722/client")!, pin: pin, hostId: "h1",
            hostName: "Ada's Mac", device: "d1")
        let transport = DaemonTransport([
            DaemonSocket([challenge, welcome, hosts]), DaemonSocket([challenge, welcome]), DaemonSocket([challenge, welcome, hosts]),
        ])
        let pairings = InMemoryDirectPairingStore(sameHostSaved)
        let model = model(transport, pairings: pairings)
        model.start()
        #expect(await until { model.store.connection == .open })
        let forgetting = Task { await model.forget(hostId: "h1") }
        #expect(await until { transport.opened.first?.sent.contains { $0.contains("unpair") } == true })
        model.pair(link: link)
        #expect(await until { model.pairingCompletions == 1 })
        await forgetting.value
        #expect(model.pairing?.hostId == "h1")
        #expect(try pairings.load()?.hostId == "h1")
    }

    @Test func forgettingOneComputerLeavesAnotherPairedMeanwhile() async throws {
        let oldSocket = DaemonSocket([challenge, welcome, hosts])
        let transport = DaemonTransport([
            oldSocket, DaemonSocket([challenge, welcome]), DaemonSocket([challenge, welcome, hosts]),
        ])
        let pairings = InMemoryDirectPairingStore(Self.saved)
        let model = model(transport, pairings: pairings)
        model.start()
        #expect(await until { model.store.connection == .open })
        let forgetting = Task { await model.forget(hostId: "h0") }
        #expect(await until { oldSocket.sent.contains { $0.contains("unpair") } })
        model.pair(link: link)
        #expect(await until { model.pairings.map(\.hostId) == ["h0", "h1"] })
        // Drop oldSocket so the unanswered unpair fails and finishes forgetting h0 locally.
        oldSocket.close()
        await forgetting.value
        #expect(model.pairings.map(\.hostId) == ["h1"])
        #expect(model.pairing?.hostId == "h1")
        #expect(try pairings.loadAll().map(\.hostId) == ["h1"])
    }

    @Test func aMalformedLinkSaysWhy() {
        let model = model(DaemonTransport([]))
        model.pair(link: "https://example.com")
        guard case .failed(let reason) = model.pairingState else {
            Issue.record("a malformed link fails at once")
            return
        }
        #expect(reason.contains("pairing link"))
    }

    @Test func aPhoneRemovedOnTheDesktopForgetsThePairingAndSaysSo() async throws {
        let saved = DirectPairing(
            url: URL(string: "wss://ada-mac.tail1234.ts.net:8722/client")!, pin: pin, hostId: "h1", hostName: "Ada's Mac",
            device: "d1")
        let pairings = InMemoryDirectPairingStore(saved)
        let transport = DaemonTransport([
            DaemonSocket([challenge], ending: WebSocketClosed(code: Direct.closeNotPaired, reason: "Removed."))
        ])
        let model = model(transport, pairings: pairings)
        #expect(model.pairing == saved)
        model.start()
        #expect(await until { model.pairing == nil })
        #expect(model.notice == "Ada's Mac removed this phone. Pair again to reconnect.")
        #expect(try pairings.load() == nil)
        #expect(!model.connects)
    }
}
