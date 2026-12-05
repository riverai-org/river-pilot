import RiverPilotKit
import Foundation
import Testing

@testable import RiverPilot

/// What the app asked the library for: each new endpoint's transport key
/// and device description.
nonisolated private final class Made: @unchecked Sendable {
    private let lock = NSLock()
    private var secrets: [Data] = []
    private var described: [PhoneDeviceInfo] = []

    func record(_ secret: Data, _ device: PhoneDeviceInfo) {
        lock.withLock {
            secrets.append(secret)
            described.append(device)
        }
    }

    var transportSecrets: [Data] { lock.withLock { secrets } }
    var devices: [PhoneDeviceInfo] { lock.withLock { described } }
}

private let v2Code = Data(repeating: 0x7E, count: 32).base64URL
private let v2Link = "river-pilot://pair?v=2&node=\(fakeDaemon.endpointId)&code=\(v2Code)&host=h1&name=Ada%27s%20Mac"
private let secret = Data(repeating: 0x11, count: 32)
private let device = PhoneDeviceInfo(platform: "ios", model: "iPhone 17 Pro", os: "iOS 27.1", appVersion: "1.4 (812)")
private let wss = WssDetails(url: URL(string: "wss://ada-mac.tail1234.ts.net:8722/client")!, pin: Data(repeating: 0xA5, count: 32))
private let saved = DirectPairing(iroh: fakeDaemon, wss: nil, hostId: "h1", hostName: "Ada's Mac", device: "d1")

/// The library as the app sees it, with links parsed as the library parses
/// them and every endpoint the one fake `client`.
private func core(_ client: FakeClient, _ made: Made) -> PhoneCore {
    PhoneCore(
        parseLink: { text in
            guard text == v2Link else { return .v1(try PairingLink(parsing: text)) }
            return .v2(IrohPairingLink(daemon: fakeDaemon, code: v2Code, host: "h1", name: "Ada's Mac"))
        },
        newTransportSecret: { secret },
        makeClient: { transportSecret, _, device in
            made.record(transportSecret, device)
            return client
        })
}

/// A clock the test moves by hand, for the pairing's backoff.
nonisolated private final class StepClock: @unchecked Sendable {
    private let lock = NSLock()
    private var waiting: [CheckedContinuation<Void, any Error>] = []

    var sleeping: Int { lock.withLock { waiting.count } }

    func sleep(for length: Duration) async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, any Error>) in
            lock.withLock { waiting.append(continuation) }
        }
        try Task.checkCancellation()
    }

    /// Ends every sleep under way.
    func step() {
        let due = lock.withLock {
            defer { waiting = [] }
            return waiting
        }
        for sleeper in due { sleeper.resume() }
    }
}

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
@Suite(.timeLimit(.minutes(1)))
struct IrohPairingTests {
    private let client = FakeClient()
    private let made = Made()
    private let pairings = InMemoryDirectPairingStore()
    private let transportKeys = InMemoryTransportKeyStore()
    private let keys = InMemoryDeviceKeyStore(key: SoftwareDeviceKey())
    private let clock = StepClock()

    private func model() -> AppModel {
        AppModel(
            keys: keys, pairings: pairings, transportKeys: transportKeys, removals: InMemoryPendingRemovalStore(),
            core: core(client, made), device: device,
            sleep: { [clock] in try await clock.sleep(for: $0) })
    }

    @Test func aVersion2LinkPairsOnceTheComputerAllowsItShowingTheSameDigits() async throws {
        let model = model()
        model.start()
        model.pair(link: v2Link)
        #expect(model.pairingState == .pairing(name: "Ada's Mac"))
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        #expect(dial.daemon == fakeDaemon, "the link's endpoint, with its relay and address hints for this first dial")
        #expect(dial.claim?.code == v2Code)
        #expect(dial.claim?.name == DeviceDescription.claimName(model: "iPhone 17 Pro"))
        #expect(made.devices == [device], "every hello describes this phone")
        #expect(made.transportSecrets == [secret], "a new transport key for the new pairing")
        #expect(try transportKeys.load() == nil, "kept only once the River Pilot welcomes it")

        dial.give(.awaitingApproval(digits: "418207"))
        #expect(await until { model.pairingState == .awaitingApproval(name: "Ada's Mac", digits: "418207") })
        let session = FakeSession()
        let relays = [URL(string: "https://relay.example.com")!]
        let addrs = ["100.101.102.103:7842"]
        let fallback = WssDetails(url: URL(string: "wss://100.101.102.103:8722/client")!, pin: Data(repeating: 0xF1, count: 32))
        dial.give(.welcomed(session: session, welcome: fakeWelcome(relays: relays, addrs: addrs, wss: wss, fallback: fallback)))
        #expect(await until { model.pairing != nil })
        #expect(model.pairingState == .idle)
        #expect(session.isClosed, "the store dials again with the key alone")

        let stored = try #require(try pairings.load())
        #expect(stored.iroh?.endpointId == fakeDaemon.endpointId)
        #expect(stored.iroh?.relays == relays, "relays come from the welcome, never from the link")
        #expect(stored.iroh?.addrs == addrs, "the welcome's addresses replace the link's hints")
        #expect(stored.wss == wss, "the older path's details, from the authenticated welcome")
        #expect(stored.fallback == fallback, "and the rollback fallback, kept apart")
        #expect(stored.hostName == "Ada's Mac" && stored.device == "d1")
        #expect(try transportKeys.load() == secret)

        let again = try #require(await dials.next())
        #expect(again.claim == nil)
        #expect(again.daemon.relays == relays)
        #expect(again.daemon.addrs == addrs)
        again.give(.welcomed(session: FakeSession(), welcome: fakeWelcome(relays: relays, addrs: addrs, wss: wss)))
        #expect(await until { model.store.connection == .open })
        #expect(!client.isClosed, "the pairing's endpoint carries on as the store's")
    }

    @Test func aDropWhileWaitingForAllowDialsAgainWithTheSameCodeAndShowsTheNewDigits() async throws {
        let model = model()
        model.start()
        model.pair(link: v2Link)
        var dials = client.dials.makeAsyncIterator()
        let first = try #require(await dials.next())
        first.give(.awaitingApproval(digits: "418207"))
        #expect(await until { model.pairingState == .awaitingApproval(name: "Ada's Mac", digits: "418207") })
        first.fail(.unreachable("the network changed"))
        #expect(await until { model.pairingState == .pairing(name: "Ada's Mac", offline: "Can’t reach River Pilot: the network changed") })
        #expect(await until { clock.sleeping == 1 })
        clock.step()
        let second = try #require(await dials.next())
        #expect(second.claim?.code == v2Code, "the same code and key reattach to the approval")
        second.give(.awaitingApproval(digits: "902113"))
        #expect(await until { model.pairingState == .awaitingApproval(name: "Ada's Mac", digits: "902113") })
        #expect(made.transportSecrets.count == 1, "the same endpoint dials again")
        model.cancelPairing()
    }

    @Test(arguments: [
        (Direct.closeDenied, Direct.Reason.denied, "Refused on Ada's Mac."),
        (Direct.closeDenied, Direct.Reason.leaked, "Someone else used this code; make a new one."),
        (Direct.closeCodeRefused, Direct.Reason.expired, "This code expired; make a new one in River Pilot’s Settings → Phones."),
        (Direct.closeCodeRefused, Direct.Reason.used, "This code was already used; make a new one in River Pilot’s Settings → Phones."),
        (Direct.closeCodeRefused, "a-token-from-a-newer-river-pilot", "The pairing code expired or was already used. Make a new one in River Pilot’s Settings → Phones."),
    ])
    func aRefusedPairingSaysWhyAndKeepsNothing(code: Int, reason: String, shown: String) async throws {
        let model = model()
        model.start()
        model.pair(link: v2Link)
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        dial.give(.awaitingApproval(digits: "418207"))
        dial.fail(.closed(code: code, reason: reason))
        #expect(await until { model.pairingState == .failed(shown) })
        #expect(model.pairing == nil)
        #expect(try transportKeys.load() == nil)
        #expect(client.isClosed, "the pairing's endpoint closes with it")
    }

    @Test func goingToTheBackgroundWhileWaitingForAllowKeepsTheAttempt() async throws {
        let model = model()
        model.start()
        model.pair(link: v2Link)
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        dial.give(.awaitingApproval(digits: "418207"))
        #expect(await until { model.pairingState == .awaitingApproval(name: "Ada's Mac", digits: "418207") })
        model.backgrounded()
        model.foregrounded()
        #expect(!dial.isCancelled, "only the user's Cancel ends the attempt on the computer")
        #expect(!client.isClosed)
        #expect(model.pairingState == .awaitingApproval(name: "Ada's Mac", digits: "418207"))
        dial.give(.welcomed(session: FakeSession(), welcome: fakeWelcome()))
        #expect(await until { model.pairing != nil })
    }

    @Test func cancellingWhileWaitingForAllowEndsTheDialAndItsEndpoint() async throws {
        let model = model()
        model.start()
        model.pair(link: v2Link)
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        dial.give(.awaitingApproval(digits: "418207"))
        #expect(await until { model.pairingState == .awaitingApproval(name: "Ada's Mac", digits: "418207") })
        model.cancelPairing()
        #expect(model.pairingState == .idle)
        #expect(dial.isCancelled, "nothing more is signed or sent for it")
        #expect(client.isClosed)
        #expect(model.pairing == nil)
    }

    /// The paired model connected over Iroh: its store's session.
    private func connected(_ model: AppModel) async throws -> FakeSession {
        model.start()
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        #expect(dial.claim == nil)
        let session = FakeSession()
        dial.give(.welcomed(session: session, welcome: fakeWelcome(relays: fakeDaemon.relays)))
        #expect(await until { model.store.connection == .open })
        return session
    }

    @Test(arguments: [
        (Direct.Reason.reset, "River Pilot on Ada's Mac reset its connection key. Pair again."),
        (Direct.Reason.revoked, "Ada's Mac removed this phone. Pair again to reconnect."),
        // A phone revoked while it was away: the computer keeps nothing of it.
        (Direct.Reason.notPaired, "Ada's Mac removed this phone. Pair again to reconnect."),
    ])
    func aPhoneUnpairedOnTheComputerForgetsThePairingAndItsTransportKeyButNotItsDeviceKey(reason: String, notice: String) async throws {
        try pairings.save(saved)
        try transportKeys.save(secret)
        let deviceKey = try keys.loadOrCreate().publicKey
        let model = model()
        #expect(made.transportSecrets == [secret], "the saved pairing's endpoint, from its saved key")
        let session = try await connected(model)
        session.end(.closed(code: Direct.closeNotPaired, reason: reason))
        #expect(await until { model.pairing == nil })
        #expect(model.notice == notice)
        #expect(try pairings.load() == nil)
        #expect(try transportKeys.load() == nil)
        #expect(client.isClosed)
        #expect(try keys.loadOrCreate().publicKey == deviceKey, "the device key is the phone's, kept for a later pairing")
    }

    @Test func aNewPairingAttemptClearsTheNoticeOfThePairingBefore() async throws {
        try pairings.save(saved)
        try transportKeys.save(secret)
        let model = model()
        let session = try await connected(model)
        session.end(.closed(code: Direct.closeNotPaired, reason: Direct.Reason.revoked))
        #expect(await until { model.notice != nil }, "removed on the computer: said")

        var dials = client.dials.makeAsyncIterator()
        model.pair(link: v2Link)
        #expect(model.notice == nil, "a new attempt clears it at once")
        let denied = try #require(await dials.next())
        denied.fail(.closed(code: Direct.closeDenied, reason: Direct.Reason.denied))
        #expect(await until { if case .failed = model.pairingState { true } else { false } })
        #expect(model.notice == nil, "and it stays cleared through a Deny")
        model.cancelPairing()
        #expect(model.notice == nil, "and a Cancel")
    }

    @Test func aTransportKeyTheKeychainLostIsMadeAgain() async throws {
        try pairings.save(saved)
        let model = model()
        #expect(made.transportSecrets == [secret])
        #expect(try transportKeys.load() == secret)
        _ = try await connected(model)
    }

    @Test func comingBackToTheFrontTellsTheEndpointAndRacesTheSession() async throws {
        try pairings.save(saved)
        try transportKeys.save(secret)
        let model = model()
        let session = try await connected(model)
        let before = client.networkChanges
        model.foregrounded()
        #expect(client.networkChanges > before)
        var races = client.races.makeAsyncIterator()
        let race = try #require(await races.next())
        #expect(race.session === session)
        race.settle(.success(.kept))
        #expect(model.store.connection == .open)
    }

    @Test func aPairingWaitingForAllowHearsNetworkChangesAndComingToTheFront() async throws {
        let model = model()
        model.start()
        model.pair(link: v2Link)
        var dials = client.dials.makeAsyncIterator()
        try #require(await dials.next()).give(.awaitingApproval(digits: "418207"))
        #expect(await until { if case .awaitingApproval = model.pairingState { true } else { false } })
        let before = client.networkChanges
        model.foregrounded()
        #expect(client.networkChanges == before + 1, "coming to the front nudges the pairing's endpoint")
        model.endpointsHearANetworkChange()
        #expect(client.networkChanges == before + 2, "so does a change of the network path")
    }

    @Test func theDaemonsWelcomeAndLaterSettingsReplaceTheSavedOnes() async throws {
        try pairings.save(saved)
        try transportKeys.save(secret)
        let model = model()
        model.start()
        var dials = client.dials.makeAsyncIterator()
        let session = FakeSession()
        try #require(await dials.next()).give(
            .welcomed(session: session, welcome: fakeWelcome(relays: [], addrs: ["192.168.1.30:7842"], wss: wss)))
        #expect(await until { model.pairing?.wss == wss })
        #expect(model.pairing?.iroh?.relays == [])
        #expect(model.pairing?.iroh?.addrs == ["192.168.1.30:7842"], "a direct-only computer's new address is kept")
        #expect(try pairings.load()?.wss == wss, "kept for the older path, from the authenticated welcome")

        let relays = [URL(string: "https://relay.example.com")!]
        session.deliver(.settingsChanged(relays: relays, lookup: .none, addrs: ["100.101.102.103:7842"]))
        #expect(await until { model.pairing?.iroh?.relays == relays })
        #expect(model.pairing?.iroh?.addrs == ["100.101.102.103:7842"])
        #expect(try pairings.load()?.iroh?.lookup == IrohLookup.none)
        let path = IrohPath(kind: .relayed, remote: "https://relay.example.com")
        session.deliver(.pathChanged(path))
        #expect(await until { model.connectionPath == path })

        // The next race and the next dial go where the computer said it is.
        let now = IrohDaemonAddress(
            endpointId: fakeDaemon.endpointId, relays: relays, lookup: .none, addrs: ["100.101.102.103:7842"])
        var races = client.races.makeAsyncIterator()
        model.foregrounded()
        let race = try #require(await races.next())
        #expect(race.daemon == now, "the race's fresh dial carries the latest settings")
        race.settle(.success(.kept))
        session.end(.unreachable("the computer went away"))
        let next = try #require(await dials.next())
        #expect(next.daemon == now, "so does the next dial")
    }

    @Test func malformedRelaysAndAddrsInWelcomeOrSettingsNeverPoisonTheSavedPairing() async throws {
        try pairings.save(saved)
        try transportKeys.save(secret)
        let model = model()
        model.start()
        var dials = client.dials.makeAsyncIterator()
        let session = FakeSession()
        let goodRelay = URL(string: "https://relay.example.com/")!
        let dupRelay = URL(string: "https://RELAY.EXAMPLE.COM:443")!
        let badRelay = URL(string: "http://plain.example.com/")!
        let poisonedWelcome = IrohWelcome(
            device: "d1", hostId: "h1", hostName: "Ada's Mac",
            relays: [goodRelay, dupRelay, badRelay],
            lookup: .custom(badRelay),
            addrs: ["192.0.2.1:7842", "not-an-addr", "evil.example:7842", "192.0.2.1:7842"],
            wss: nil)
        try #require(await dials.next()).give(.welcomed(session: session, welcome: poisonedWelcome))
        #expect(await until { model.pairing?.iroh?.relays == [goodRelay] })
        #expect(model.pairing?.iroh?.lookup == IrohLookup.none)
        #expect(model.pairing?.iroh?.addrs == ["192.0.2.1:7842"])
        #expect(try pairings.load()?.iroh?.addrs == ["192.0.2.1:7842"])

        let nextRelay = URL(string: "https://relay-2.example.com/")!
        session.deliver(
            .settingsChanged(
                relays: [nextRelay, URL(string: "https://RELAY-2.EXAMPLE.COM")!, badRelay],
                lookup: .custom(badRelay),
                addrs: ["[fd7a:115c:a1e0::1]:8722", "bad:addr", "127.0.0.1:99999"]))
        #expect(await until { model.pairing?.iroh?.relays == [nextRelay] })
        #expect(model.pairing?.iroh?.lookup == IrohLookup.none)
        #expect(model.pairing?.iroh?.addrs == ["[fd7a:115c:a1e0::1]:8722"])
        #expect(try pairings.load()?.iroh?.relays == [nextRelay])
        #expect(try pairings.load()?.iroh?.addrs == ["[fd7a:115c:a1e0::1]:8722"])
    }

    @Test func copiedDiagnosticsNameThePathAndPublicIdsButNoSecret() async throws {
        try pairings.save(saved)
        try transportKeys.save(secret)
        let model = model()
        let session = try await connected(model)
        session.deliver(.pathChanged(IrohPath(kind: .relayed, remote: "https://euc1-1.relay.n0.iroh.link")))
        // After the path the session started on, the change.
        #expect(await until { model.connectionPath?.kind == .relayed })
        let report = model.diagnosticsReport()
        #expect(report.contains("Computer id: \(fakeDaemon.endpointId)"))
        #expect(report.contains("Transport id: \(client.transportId)"))
        #expect(report.contains("relayed https://euc1-1.relay.n0.iroh.link"))
        #expect(report.contains("Connection: connected"))
        for encoding in [secret.base64EncodedString(), secret.base64URL, secret.map { String(format: "%02x", $0) }.joined()] {
            #expect(!report.contains(encoding), "the transport key never leaves the Keychain and the library")
        }
    }

    @Test func copiedDiagnosticsNeverHoldThePairingCode() async throws {
        let model = model()
        model.start()
        model.pair(link: v2Link)
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        dial.give(.awaitingApproval(digits: "418207"))
        #expect(await until { model.pairingState == .awaitingApproval(name: "Ada's Mac", digits: "418207") })
        #expect(!model.diagnosticsReport().contains(v2Code), "not while the computer waits for Allow")
        dial.fail(.closed(code: Direct.closeCodeRefused, reason: Direct.Reason.used))
        #expect(await until { if case .failed = model.pairingState { true } else { false } })
        #expect(!model.diagnosticsReport().contains(v2Code), "nor once the code was refused")
        #expect(!"\(model.pairingState)".contains(v2Code))
    }

    @Test func theClaimNamesTheModelWhenIOSGivesOnlyAGenericName() {
        #expect(DeviceDescription.claimName(deviceName: "iPhone", model: "iPhone 17 Pro") == "iPhone 17 Pro")
        #expect(DeviceDescription.claimName(deviceName: "Ada’s iPhone", model: "iPhone 17 Pro") == "Ada’s iPhone")
        #expect(DeviceDescription.modelName("iPhone18,1") == "iPhone 17 Pro")
        #expect(DeviceDescription.modelName("iPhone99,1") == "iPhone", "an unknown model shows its family, never its identifier")
        #expect(DeviceDescription.modelName("iPad16,3") == "iPad")
        #expect(DeviceDescription.modelName("iPod9,1") == "iPod touch")
        #expect(DeviceDescription.modelName("arm64") == "iOS device")
        #expect(DeviceDescription.hardwareIdentifier(environment: ["SIMULATOR_MODEL_IDENTIFIER": "iPhone18,3"]) == "iPhone18,3")
        let current = DeviceDescription.current()
        #expect(current.platform == "ios")
        #expect(current.os.hasPrefix("iOS "))
        #expect(!current.appVersion.isEmpty)
    }
}
