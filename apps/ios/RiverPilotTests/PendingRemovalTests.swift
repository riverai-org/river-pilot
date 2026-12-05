import RiverPilotKit
import Foundation
import Testing

@testable import RiverPilot

/// Every endpoint the app made, in order, each a fake of its own.
nonisolated private final class Endpoints: @unchecked Sendable {
    private let lock = NSLock()
    private var made: [(client: FakeClient, secret: Data)] = []

    func make(_ secret: Data) -> FakeClient {
        let client = FakeClient()
        lock.withLock { made.append((client, secret)) }
        return client
    }

    var count: Int { lock.withLock { made.count } }
    func client(_ index: Int) -> FakeClient? { lock.withLock { made.indices.contains(index) ? made[index].client : nil } }
    func secret(_ index: Int) -> Data? { lock.withLock { made.indices.contains(index) ? made[index].secret : nil } }
}

private let markedSecret = Data(repeating: 0x22, count: 32)
private let newSecret = Data(repeating: 0x33, count: 32)
private let adaMac = DirectPairing(iroh: fakeDaemon, wss: nil, hostId: "h1", hostName: "Ada's Mac", device: "d1")
private let otherMac = DirectPairing(
    iroh: IrohDaemonAddress(
        endpointId: "c82ffe93d0477008ac738d8fdac4772e96a30f34521aa5ad8bcfb200a099a773", relays: [], lookup: .none,
        addrs: ["192.168.1.40:7842"]),
    wss: nil, hostId: "h2", hostName: "Other Mac", device: "d2")
private let v2Code = Data(repeating: 0x7E, count: 32).base64URL
private let v2Link = "river-pilot://pair?v=2&node=\(fakeDaemon.endpointId)&code=\(v2Code)&host=h1&name=Ada%27s%20Mac"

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

/// "Forget this River Pilot" while the River Pilot cannot hear it: the phone shows it
/// gone at once and tells it later, on launch, foreground and network
/// changes, never on a timer.
@MainActor
@Suite(.timeLimit(.minutes(1)))
struct PendingRemovalTests {
    private let endpoints = Endpoints()
    private let pairings = InMemoryDirectPairingStore()
    private let transportKeys = InMemoryTransportKeyStore()
    private let removals = InMemoryPendingRemovalStore()
    private let keys = InMemoryDeviceKeyStore(key: SoftwareDeviceKey())

    private func model() -> AppModel {
        let endpoints = self.endpoints
        let core = PhoneCore(
            parseLink: { text in
                guard text == v2Link else { return .v1(try PairingLink(parsing: text)) }
                return .v2(IrohPairingLink(daemon: fakeDaemon, code: v2Code, host: "h1", name: "Ada's Mac"))
            },
            newTransportSecret: { newSecret },
            makeClient: { secret, _, _ in endpoints.make(secret) })
        return AppModel(
            keys: keys, pairings: pairings, transportKeys: transportKeys, removals: removals, core: core,
            device: PhoneDeviceInfo(platform: "ios", model: "iPhone 17 Pro", os: "iOS 27.1", appVersion: "1.4 (812)"))
    }

    /// The `index`th endpoint's first dial.
    private func dial(_ index: Int) async throws -> FakeDial {
        #expect(await until { endpoints.count > index })
        var dials = try #require(endpoints.client(index)).dials.makeAsyncIterator()
        return try #require(await dials.next())
    }

    @Test func forgettingARiverPilotThatHearsItKeepsNoMark() async throws {
        try pairings.save(adaMac)
        try transportKeys.save(markedSecret)
        let deviceKey = try keys.loadOrCreate().publicKey
        let model = model()
        model.start()
        let session = FakeSession()
        session.responder = answersCalls
        try await dial(0).give(.welcomed(session: session, welcome: fakeWelcome()))
        #expect(await until { model.store.connection == .open })

        await model.forget()
        #expect(session.sentFrames.contains { $0["call"]?.stringValue == "unpair" })
        #expect(model.pairing == nil)
        #expect(try removals.load().isEmpty, "the River Pilot heard it: no mark")
        #expect(try transportKeys.load() == nil)
        #expect(try keys.loadOrCreate().publicKey == deviceKey, "the device key stays")
    }

    @Test func forgettingARiverPilotOutOfReachShowsItGoneAtOnceAndKeepsAMark() async throws {
        try pairings.save(adaMac)
        try transportKeys.save(markedSecret)
        let deviceKey = try keys.loadOrCreate().publicKey
        let model = model()
        model.start()
        let storeDial = try await dial(0)
        #expect(model.store.connection != .open)

        await model.forget()
        #expect(model.pairing == nil, "gone at once")
        #expect(try pairings.load() == nil)
        let marks = try removals.load()
        #expect(marks == [PendingRemoval(pairing: adaMac, transportSecret: markedSecret)], "the mark keeps the pairing and its transport key")
        #expect(try transportKeys.load() == nil, "the transport key lives in the mark until the River Pilot hears")
        #expect(try keys.loadOrCreate().publicKey == deviceKey)
        #expect(await until { storeDial.isCancelled }, "the forgotten River Pilot's store stops dialling")
        #expect(endpoints.count == 1, "nothing tries again until a launch, foreground or network change")
        #expect(!String(describing: marks).contains(markedSecret.base64EncodedString()))
    }

    @Test func aMarkIsToldOnLaunchWithTheKeyAloneAndEndsWhenTheRiverPilotAnswers() async throws {
        try removals.save([PendingRemoval(pairing: adaMac, transportSecret: markedSecret)])
        let model = model()
        model.start()
        let dial = try await dial(0)
        #expect(endpoints.secret(0) == markedSecret, "the mark's own transport key")
        #expect(dial.claim == nil, "the key alone, no code")
        #expect(dial.daemon == fakeDaemon)
        let session = FakeSession()
        session.responder = answersCalls
        dial.give(.welcomed(session: session, welcome: fakeWelcome()))
        #expect(await until { (try? removals.load())?.isEmpty == true })
        #expect(session.sentFrames.map { $0["call"]?.stringValue } == ["unpair"])
        #expect(await until { endpoints.client(0)?.isClosed == true }, "its endpoint closes once told")
        model.foregrounded()
        model.networkChanged()
        #expect(endpoints.count == 1, "nothing left to tell")
        #expect(model.pairing == nil)
    }

    @Test func aMarksAttemptWelcomedAsAnotherDeviceSendsNothingAndKeepsTheMark() async throws {
        try removals.save([PendingRemoval(pairing: adaMac, transportSecret: markedSecret)])
        let model = model()
        model.start()
        let stranger = FakeSession()
        stranger.responder = answersCalls
        try await dial(0).give(.welcomed(session: stranger, welcome: fakeWelcome(device: "d9")))
        #expect(await until { stranger.isClosed }, "its session is closed, unserved")
        #expect(stranger.sentFrames.isEmpty, "no unpair goes to another device's pairing")
        #expect(await until { endpoints.client(0)?.isClosed == true })
        #expect(try removals.load().count == 1, "the mark stays for the next attempt")
    }

    @Test func anAttemptThatGetsNowhereWaitsForTheNextForegroundOrNetworkChange() async throws {
        try removals.save([PendingRemoval(pairing: adaMac, transportSecret: markedSecret)])
        let model = model()
        model.start()
        try await dial(0).fail(.unreachable("no path"))
        #expect(await until { endpoints.client(0)?.isClosed == true })
        #expect(await until(.milliseconds(300)) { endpoints.count > 1 } == false, "no retry of its own")
        #expect(try removals.load().count == 1)

        model.foregrounded()
        try await dial(1).fail(.unreachable("no path"))
        #expect(await until { endpoints.client(1)?.isClosed == true })
        model.networkChanged()
        let third = try await dial(2)
        // Another event while an attempt is under way starts no second one.
        model.foregrounded()
        model.networkChanged()
        #expect(await until(.milliseconds(300)) { endpoints.count > 3 } == false)
        third.fail(.unreachable("no path"))
        #expect(await until { endpoints.client(2)?.isClosed == true })
        #expect(try removals.load() == [PendingRemoval(pairing: adaMac, transportSecret: markedSecret)])
    }

    @Test(arguments: [Direct.Reason.revoked, Direct.Reason.reset])
    func aRiverPilotThatNoLongerKnowsThePhoneEndsTheMark(reason: String) async throws {
        try removals.save([PendingRemoval(pairing: adaMac, transportSecret: markedSecret)])
        let model = model()
        model.start()
        try await dial(0).fail(.closed(code: Direct.closeNotPaired, reason: reason))
        #expect(await until { (try? removals.load())?.isEmpty == true }, "4001 counts as done")
        #expect(model.notice == nil, "no pairing to say anything about")
    }

    @Test func aNewPairingWithTheSameRiverPilotDropsItsMarkBeforeItDialsAndKeepsAnothersMark() async throws {
        try removals.save([
            PendingRemoval(pairing: adaMac, transportSecret: markedSecret),
            PendingRemoval(pairing: otherMac, transportSecret: nil),
        ])
        let model = model()
        model.start()
        let adaAttempt = try await dial(0)
        let otherAttempt = try await dial(1)
        #expect(otherAttempt.daemon.endpointId == otherMac.iroh?.endpointId)
        #expect(endpoints.secret(1) == newSecret, "a mark whose key was lost dials with a new one")

        model.pair(link: v2Link)
        let pairingDial = try await dial(2)
        #expect(adaAttempt.isCancelled, "the same River Pilot's unpair never races the new pairing, which shares the device key")
        #expect(pairingDial.claim?.code == v2Code)
        #expect(try removals.load() == [PendingRemoval(pairing: otherMac, transportSecret: nil)])
        #expect(!otherAttempt.isCancelled, "another River Pilot's mark keeps trying on its own events")
        model.cancelPairing()
    }
}
