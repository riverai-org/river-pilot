import Foundation
@testable import RiverPilotKit
import Testing

@testable import RiverPilot

private let epA = "a71ffe93d0477008ac738d8fdac4772e96a30f34521aa5ad8bcfb200a099a771"
private let epB = "b82ffe93d0477008ac738d8fdac4772e96a30f34521aa5ad8bcfb200a099a772"
private let daemonA = IrohDaemonAddress(endpointId: epA, relays: [], lookup: .none, addrs: ["192.168.1.10:7842"])
private let daemonB = IrohDaemonAddress(endpointId: epB, relays: [], lookup: .none, addrs: ["192.168.1.20:7842"])
private let codeA = Data(repeating: 0x51, count: 32).base64URL
private let codeB = Data(repeating: 0x52, count: 32).base64URL
private let linkA = "river-pilot://pair?v=2&node=\(epA)&code=\(codeA)&host=hA&name=Mac%20A"
private let linkB = "river-pilot://pair?v=2&node=\(epB)&code=\(codeB)&host=hB&name=Mac%20B"
private let deviceInfo = PhoneDeviceInfo(platform: "ios", model: "iPhone 17 Pro", os: "iOS 27.1", appVersion: "1.4 (812)")

nonisolated private final class EndpointRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var made: [(client: FakeClient, secret: Data)] = []
    private var nextByte: UInt8 = 0x20

    func nextSecret() -> Data {
        lock.withLock {
            defer { nextByte &+= 1 }
            return Data(repeating: nextByte, count: 32)
        }
    }

    func makeClient(_ secret: Data) -> FakeClient {
        let client = FakeClient()
        lock.withLock { made.append((client, secret)) }
        return client
    }

    var count: Int { lock.withLock { made.count } }
    func client(_ index: Int) -> FakeClient? { lock.withLock { made.indices.contains(index) ? made[index].client : nil } }
    func secret(_ index: Int) -> Data? { lock.withLock { made.indices.contains(index) ? made[index].secret : nil } }
}

nonisolated private final class RecordedForgets: @unchecked Sendable {
    private let lock = NSLock()
    private var ids: [String] = []
    func add(_ id: String) { lock.withLock { ids.append(id) } }
    var all: [String] { lock.withLock { ids } }
}

nonisolated private let answersCalls: @Sendable (JSONValue) -> JSONValue? = { frame in
    guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
    if frame["call"]?.stringValue == "snapshot" {
        return [
            "type": "result", "host": host, "id": id,
            "result": ["threads": [], "items": [], "queued": [], "alerts": [:]],
        ]
    }
    return ["type": "result", "host": host, "id": id, "result": [:]]
}

private func hostsJSON(_ pairs: [(id: String, name: String)]) -> String {
    let frame: JSONValue = [
        "type": "hosts",
        "hosts": .array(
            pairs.map { ["id": .string($0.id), "name": .string($0.name), "protocol": 1, "version": "1.0"] }
        ),
    ]
    return String(decoding: try! JSONCoding.encoder.encode(frame), as: UTF8.self)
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

@MainActor
@Suite(.timeLimit(.minutes(1)))
struct MultiComputerTests {

    private func makeModel(
        endpoints: EndpointRecorder = EndpointRecorder(),
        pairings: InMemoryDirectPairingStore = InMemoryDirectPairingStore(),
        transportKeys: InMemoryTransportKeyStore = InMemoryTransportKeyStore(),
        removals: InMemoryPendingRemovalStore = InMemoryPendingRemovalStore(),
        defaults: UserDefaults? = nil,
        backgroundPauseDelay: Duration = .seconds(5),
        cacheDirectory: URL? = nil,
        onForgetTransportKey: (@Sendable (String) -> Void)? = nil
    ) -> AppModel {
        let suiteName = "ai.river.pilot.tests.\(UUID().uuidString)"
        let ud = defaults ?? UserDefaults(suiteName: suiteName)!
        let core = PhoneCore(
            parseLink: { text in
                if text == linkA {
                    return .v2(IrohPairingLink(daemon: daemonA, code: codeA, host: "hA", name: "Mac A"))
                }
                if text == linkB {
                    return .v2(IrohPairingLink(daemon: daemonB, code: codeB, host: "hB", name: "Mac B"))
                }
                return .v1(try PairingLink(parsing: text))
            },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { secret, _, _ in endpoints.makeClient(secret) })
        return AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: pairings,
            transportKeys: transportKeys,
            removals: removals,
            core: core,
            device: deviceInfo,
            defaults: ud,
            backgroundPauseDelay: backgroundPauseDelay,
            cacheDirectory: cacheDirectory,
            onForgetTransportKey: onForgetTransportKey)
    }

    private func nextDial(from endpoints: EndpointRecorder, index: Int) async throws -> FakeDial {
        #expect(await until { endpoints.count > index })
        var iterator = try #require(endpoints.client(index)).dials.makeAsyncIterator()
        return try #require(await iterator.next())
    }

    @Test func pairingTwoComputersKeepsBothConnectedWithIsolatedKeysAndDiagnostics() async throws {
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore()
        let transportKeys = InMemoryTransportKeyStore()
        let model = makeModel(endpoints: endpoints, pairings: pairings, transportKeys: transportKeys)
        model.start()

        // Pair Mac A.
        model.pair(link: linkA)
        let pairDialA = try await nextDial(from: endpoints, index: 0)
        pairDialA.give(
            .welcomed(
                session: FakeSession(),
                welcome: IrohWelcome(
                    device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none,
                    addrs: daemonA.addrs, wss: nil)))
        #expect(await until { model.pairings.map(\.hostId) == ["hA"] })

        var dialsA = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        let storeDialA = try #require(await dialsA.next())
        let sessionA = FakeSession()
        sessionA.responder = answersCalls
        storeDialA.give(
            .welcomed(
                session: sessionA,
                welcome: IrohWelcome(
                    device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none,
                    addrs: daemonA.addrs, wss: nil)))
        sessionA.deliver(.pathChanged(IrohPath(kind: .direct, remote: "192.168.1.10:7842")))
        sessionA.deliver(.frame(hostsJSON([(id: "hA", name: "Mac A")])))
        #expect(await until { model.store.host("hA")?.online == true })

        // Pair Mac B alongside Mac A.
        model.pair(link: linkB)
        let pairDialB = try await nextDial(from: endpoints, index: 1)
        pairDialB.give(
            .welcomed(
                session: FakeSession(),
                welcome: IrohWelcome(
                    device: "dB", hostId: "hB", hostName: "Mac B", relays: [], lookup: .none,
                    addrs: daemonB.addrs, wss: nil)))
        #expect(await until { model.pairings.map(\.hostId) == ["hA", "hB"] })
        #expect(!sessionA.isClosed, "Mac A stays connected while Mac B pairs")

        var dialsB = try #require(endpoints.client(1)).dials.makeAsyncIterator()
        let storeDialB = try #require(await dialsB.next())
        let sessionB = FakeSession()
        sessionB.responder = answersCalls
        storeDialB.give(
            .welcomed(
                session: sessionB,
                welcome: IrohWelcome(
                    device: "dB", hostId: "hB", hostName: "Mac B", relays: [], lookup: .none,
                    addrs: daemonB.addrs, wss: nil)))
        sessionB.deliver(.pathChanged(IrohPath(kind: .relayed, remote: "https://relay.example")))
        sessionB.deliver(.frame(hostsJSON([(id: "hB", name: "Mac B")])))

        #expect(await until { model.store.host("hA")?.online == true && model.store.host("hB")?.online == true })
        #expect(try transportKeys.load(endpointId: epA) == endpoints.secret(0))
        #expect(try transportKeys.load(endpointId: epB) == endpoints.secret(1))
        #expect(try transportKeys.load(endpointId: epA) != transportKeys.load(endpointId: epB))

        // Diagnostics report lists both computers and their independent paths without leaking codes.
        #expect(await until {
            model.connectionPaths["hA"]?.kind == .direct && model.connectionPaths["hB"]?.kind == .relayed
        })
        let report = model.diagnosticsReport()
        #expect(report.contains("Paired with: Mac A (hA)"))
        #expect(report.contains("Paired with: Mac B (hB)"))
        #expect(report.contains("192.168.1.10:7842"))
        #expect(report.contains("https://relay.example"))
        #expect(!report.contains(codeA) && !report.contains(codeB))
    }

    @Test func forgettingOneComputerPrunesCacheRoutesOrderingAndKeepsTheOtherConnected() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("rp-forget-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let hostA = UUID().uuidString.lowercased()
        let hostB = UUID().uuidString.lowercased()
        let staleHost = UUID().uuidString.lowercased()
        try Data(#"{"name":"Stale Mac","seen":0,"snapshot":{"threads":[],"items":[],"queued":[],"alerts":{},"warps":[],"capabilities":{"sync":true,"turns":true},"sidebarThreads":[]}}"#.utf8)
            .write(to: dir.appendingPathComponent("\(staleHost).sidebar.json"))
        try Data("db".utf8).write(to: dir.appendingPathComponent("\(staleHost).sqlite"))
        try Data("dbA".utf8).write(to: dir.appendingPathComponent("\(hostA).sqlite"))

        let pairedA = DirectPairing(iroh: daemonA, wss: nil, hostId: hostA, hostName: "Mac A", device: "dA")
        let pairedB = DirectPairing(iroh: daemonB, wss: nil, hostId: hostB, hostName: "Mac B", device: "dB")
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore([pairedA, pairedB])
        let transportKeys = InMemoryTransportKeyStore(byEndpoint: [epA: Data(repeating: 0xA1, count: 32), epB: Data(repeating: 0xB2, count: 32)])
        let suiteName = "ai.river.pilot.tests.\(UUID().uuidString)"
        let ud = UserDefaults(suiteName: suiteName)!
        ud.set(staleHost, forKey: "sidebarOrderingHost")

        let model = makeModel(
            endpoints: endpoints, pairings: pairings, transportKeys: transportKeys,
            defaults: ud, cacheDirectory: dir)
        model.start()

        let dialA = try await nextDial(from: endpoints, index: 0)
        let dialB = try await nextDial(from: endpoints, index: 1)
        let sessionA = FakeSession()
        sessionA.responder = answersCalls
        let sessionB = FakeSession()
        sessionB.responder = answersCalls
        dialA.give(.welcomed(session: sessionA, welcome: IrohWelcome(device: "dA", hostId: hostA, hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        dialB.give(.welcomed(session: sessionB, welcome: IrohWelcome(device: "dB", hostId: hostB, hostName: "Mac B", relays: [], lookup: .none, addrs: daemonB.addrs, wss: nil)))
        sessionA.deliver(.frame(hostsJSON([(id: hostA, name: "Mac A")])))
        sessionB.deliver(.frame(hostsJSON([(id: hostB, name: "Mac B")])))

        // Stale cached host and stale orderingHost are pruned automatically once settledHostIds emits.
        #expect(await until {
            model.store.host(staleHost) == nil && model.orderingHost != staleHost
        })
        #expect(await until {
            !FileManager.default.fileExists(atPath: dir.appendingPathComponent("\(staleHost).sidebar.json").path)
                && !FileManager.default.fileExists(atPath: dir.appendingPathComponent("\(staleHost).sqlite").path)
        })

        // Select hostA, push a thread route on hostA, then forget hostA.
        model.chooseOrderingHost(hostA)
        model.open(host: hostA, thread: "thread-on-A")
        #expect(model.threadOnScreen == ThreadKey(host: hostA, thread: "thread-on-A"))

        await model.forget(hostId: hostA)
        #expect(model.pairings.map(\.hostId) == [hostB])
        #expect(model.store.host(hostA) == nil)
        #expect(model.store.host(hostB)?.online == true)
        #expect(!sessionB.isClosed, "forgetting Mac A leaves Mac B connected")
        #expect(model.threadOnScreen == nil, "pushed routes for forgotten host are pruned")
        #expect(model.orderingHost == hostB, "orderingHost falls back to remaining online host")
        #expect(try transportKeys.load(endpointId: epA) == nil)
        #expect(try transportKeys.load(endpointId: epB) != nil)
        #expect(await until {
            !FileManager.default.fileExists(atPath: dir.appendingPathComponent("\(hostA).sqlite").path)
        })
    }

    @Test func deferredRevocationWhileReplacementPairingIsPendingFlushesOnCancelOrPreservesOnPromotion() async throws {
        let pairedA = DirectPairing(iroh: daemonA, wss: nil, hostId: "hA", hostName: "Mac A", device: "dA")
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore([pairedA])
        let transportKeys = InMemoryTransportKeyStore(byEndpoint: [epA: Data(repeating: 0xAA, count: 32)])
        let forgets = RecordedForgets()
        let model = makeModel(
            endpoints: endpoints, pairings: pairings, transportKeys: transportKeys,
            onForgetTransportKey: { forgets.add($0) })
        model.start()

        let dialA = try await nextDial(from: endpoints, index: 0)
        let sessionA = FakeSession()
        sessionA.responder = answersCalls
        dialA.give(.welcomed(session: sessionA, welcome: IrohWelcome(device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        #expect(await until { model.store.connection == .open })

        // Start a replacement pairing for the SAME endpoint epA.
        model.pair(link: linkA)
        _ = try await nextDial(from: endpoints, index: 1)

        // Old slot receives 4001 while replacement pairing owns epA: deletion must be DEFERRED.
        sessionA.end(.closed(code: Direct.closeNotPaired, reason: Direct.Reason.revoked))
        #expect(await until { model.pairings.isEmpty })
        #expect(forgets.all.isEmpty, "deferred revocation must not delete epA transport key while replacement pairing is active")
        #expect(try transportKeys.load(endpointId: epA) != nil)

        // Cancelling the replacement pairing flushes the deferred key deletion.
        model.cancelPairing()
        #expect(await until { forgets.all == [epA] })
        #expect(try transportKeys.load(endpointId: epA) == nil)
    }

    @Test func backgroundPauseDrainsAndReleasesEndpointsThenForegroundResumes() async throws {
        let pairedA = DirectPairing(iroh: daemonA, wss: nil, hostId: "hA", hostName: "Mac A", device: "dA")
        let pairedB = DirectPairing(iroh: daemonB, wss: nil, hostId: "hB", hostName: "Mac B", device: "dB")
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore([pairedA, pairedB])
        let transportKeys = InMemoryTransportKeyStore(byEndpoint: [epA: Data(repeating: 0x11, count: 32), epB: Data(repeating: 0x22, count: 32)])
        let model = makeModel(
            endpoints: endpoints, pairings: pairings, transportKeys: transportKeys,
            backgroundPauseDelay: .zero)
        model.start()

        let dialA = try await nextDial(from: endpoints, index: 0)
        let dialB = try await nextDial(from: endpoints, index: 1)
        let sessionA = FakeSession()
        let sessionB = FakeSession()
        sessionA.responder = answersCalls
        sessionB.responder = answersCalls
        dialA.give(.welcomed(session: sessionA, welcome: IrohWelcome(device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        dialB.give(.welcomed(session: sessionB, welcome: IrohWelcome(device: "dB", hostId: "hB", hostName: "Mac B", relays: [], lookup: .none, addrs: daemonB.addrs, wss: nil)))
        sessionA.deliver(.frame(hostsJSON([(id: "hA", name: "Mac A")])))
        sessionB.deliver(.frame(hostsJSON([(id: "hB", name: "Mac B")])))
        #expect(await until { model.store.host("hA")?.online == true && model.store.host("hB")?.online == true })

        let clientA = try #require(endpoints.client(0))
        let clientB = try #require(endpoints.client(1))

        // Backgrounding with delay=.zero pauses settled slots and releases both Iroh endpoints
        // while keeping their transport keys in storage.
        model.backgrounded()
        #expect(await until { clientA.isClosed && clientB.isClosed })
        #expect(try transportKeys.load(endpointId: epA) != nil)
        #expect(try transportKeys.load(endpointId: epB) != nil)

        // Foregrounding restarts both slots with fresh Iroh endpoints from preserved keys.
        model.foregrounded()
        let redial = try await nextDial(from: endpoints, index: 2)
        #expect(redial.claim == nil)
    }

    @Test func suspensionOnOneComputerLeavesOtherPairedComputerUnaffectedAndChoosingItReconnects() async throws {
        let pairedA = DirectPairing(iroh: daemonA, wss: nil, hostId: "hA", hostName: "Mac A", device: "dA")
        let pairedB = DirectPairing(iroh: daemonB, wss: nil, hostId: "hB", hostName: "Mac B", device: "dB")
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore([pairedA, pairedB])
        let transportKeys = InMemoryTransportKeyStore(byEndpoint: [epA: Data(repeating: 0x11, count: 32), epB: Data(repeating: 0x22, count: 32)])
        let model = makeModel(endpoints: endpoints, pairings: pairings, transportKeys: transportKeys)
        model.start()

        let dialA = try await nextDial(from: endpoints, index: 0)
        let dialB = try await nextDial(from: endpoints, index: 1)
        let sessionA = FakeSession()
        let sessionB = FakeSession()
        sessionA.responder = answersCalls
        sessionB.responder = answersCalls
        dialA.give(.welcomed(session: sessionA, welcome: IrohWelcome(device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        dialB.give(.welcomed(session: sessionB, welcome: IrohWelcome(device: "dB", hostId: "hB", hostName: "Mac B", relays: [], lookup: .none, addrs: daemonB.addrs, wss: nil)))
        sessionA.deliver(.frame(hostsJSON([(id: "hA", name: "Mac A")])))
        sessionB.deliver(.frame(hostsJSON([(id: "hB", name: "Mac B")])))
        #expect(await until { model.store.host("hA")?.online == true && model.store.host("hB")?.online == true })

        // Mac A turns phones off (4004): only Mac A suspends; Mac B stays online!
        sessionA.end(.closed(code: Direct.closeOff, reason: "phones off"))
        #expect(await until { model.pairingStatuses["hA"]?.suspended == true })
        #expect(model.store.host("hB")?.online == true)
        #expect(model.pairingStatuses["hB"]?.suspended == false)

        // Selecting Mac A unsuspends and triggers targeted reconnect for Mac A.
        model.chooseOrderingHost("hB")
        model.chooseOrderingHost("hA")
        #expect(await until { model.pairingStatuses["hA"]?.suspended == false })
    }

    @Test func cancelDuringBlockedPromotionAfterDeferredRevocationPreservesReplacementEndpointAndKey() async throws {
        let pairedA = DirectPairing(iroh: daemonA, wss: nil, hostId: "hA", hostName: "Mac A", device: "dA")
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore([pairedA])
        let transportKeys = InMemoryTransportKeyStore(byEndpoint: [epA: Data(repeating: 0xAA, count: 32)])
        let forgets = RecordedForgets()
        let model = makeModel(
            endpoints: endpoints, pairings: pairings, transportKeys: transportKeys,
            onForgetTransportKey: { forgets.add($0) })
        model.start()

        let dialA = try await nextDial(from: endpoints, index: 0)
        let sessionA = FakeSession()
        sessionA.responder = answersCalls
        dialA.give(.welcomed(session: sessionA, welcome: IrohWelcome(device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        #expect(await until { model.store.connection == .open })

        // Hold promotion before draining so we can race Cancel while promotion is blocked.
        let gate = TestGate()
        await model.multiRelay.setBeforePromoteDrain { _ in await gate.wait() }

        // Start a replacement pairing for epA and trigger 4001 on the old slot (deferred teardown).
        model.pair(link: linkA)
        let replacementDial = try await nextDial(from: endpoints, index: 1)
        sessionA.end(.closed(code: Direct.closeNotPaired, reason: Direct.Reason.revoked))
        #expect(await until { model.pairings.isEmpty })
        #expect(forgets.all.isEmpty)

        // Replacement pairing is welcomed and begins blocked promotion.
        replacementDial.give(
            .welcomed(
                session: FakeSession(),
                welcome: IrohWelcome(
                    device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none,
                    addrs: daemonA.addrs, wss: nil)))
        #expect(await until { model.pairings.map(\.hostId) == ["hA"] })
        #expect(model.multiRelay.ownsEndpoint(epA))

        // Cancel races blocked promotion: must NOT delete replacement key or tear down replacement client.
        model.cancelPairing()
        #expect(forgets.all.isEmpty)
        #expect(try transportKeys.load(endpointId: epA) == endpoints.secret(1))
        #expect(endpoints.client(1)?.isClosed == false)

        // Release promotion gate and verify replacement slot connects cleanly.
        gate.open()
        var dials = try #require(endpoints.client(1)).dials.makeAsyncIterator()
        let storeDial = try #require(await dials.next())
        let replacementSession = FakeSession()
        replacementSession.responder = answersCalls
        storeDial.give(
            .welcomed(
                session: replacementSession,
                welcome: IrohWelcome(
                    device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none,
                    addrs: daemonA.addrs, wss: nil)))
        replacementSession.deliver(.frame(hostsJSON([(id: "hA", name: "Mac A")])))
        #expect(await until { model.store.host("hA")?.online == true })
        #expect(forgets.all.isEmpty)
    }

    @Test func foregroundDuringInFlightBackgroundPauseAwaitsEndpointTeardownBeforeResuming() async throws {
        let pairedA = DirectPairing(iroh: daemonA, wss: nil, hostId: "hA", hostName: "Mac A", device: "dA")
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore([pairedA])
        let transportKeys = InMemoryTransportKeyStore(byEndpoint: [epA: Data(repeating: 0x11, count: 32)])
        let model = makeModel(
            endpoints: endpoints, pairings: pairings, transportKeys: transportKeys,
            backgroundPauseDelay: .zero)
        model.start()

        let dialA = try await nextDial(from: endpoints, index: 0)
        let sessionA = FakeSession()
        sessionA.responder = answersCalls
        dialA.give(.welcomed(session: sessionA, welcome: IrohWelcome(device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        sessionA.deliver(.frame(hostsJSON([(id: "hA", name: "Mac A")])))
        #expect(await until { model.store.host("hA")?.online == true })
        let oldClient = try #require(endpoints.client(0))

        // Block MultiRelay.pause() inside drain so foregrounded() races the active pause cleanup.
        let pauseEntered = TestGate()
        let allowPauseFinish = TestGate()
        await model.multiRelay.setBeforePauseDrain {
            pauseEntered.open()
            await allowPauseFinish.wait()
        }

        model.backgrounded()
        await pauseEntered.wait()

        // Return to foreground while background cleanup is still running.
        model.foregrounded()
        allowPauseFinish.open()

        // Old endpoint must close during pause cleanup, and the newly created foreground endpoint
        // must stay open and connect cleanly without being closed by late background cleanup.
        #expect(await until { oldClient.isClosed })
        let resumedDial = try await nextDial(from: endpoints, index: 1)
        let resumedClient = try #require(endpoints.client(1))
        let resumedSession = FakeSession()
        resumedSession.responder = answersCalls
        resumedDial.give(.welcomed(session: resumedSession, welcome: IrohWelcome(device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        resumedSession.deliver(.frame(hostsJSON([(id: "hA", name: "Mac A")])))
        #expect(await until { model.store.host("hA")?.online == true })
        #expect(!resumedClient.isClosed, "foreground resumed endpoint must never be torn down by background cleanup")
    }

    @Test func cancelWhileRevokedSlotRemovalIsBlockedFlushesDeferredKeyWhenRemovalCompletes() async throws {
        let pairedA = DirectPairing(iroh: daemonA, wss: nil, hostId: "hA", hostName: "Mac A", device: "dA")
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore([pairedA])
        let transportKeys = InMemoryTransportKeyStore(byEndpoint: [epA: Data(repeating: 0xAA, count: 32)])
        let forgets = RecordedForgets()
        let model = makeModel(
            endpoints: endpoints, pairings: pairings, transportKeys: transportKeys,
            onForgetTransportKey: { forgets.add($0) })
        model.start()

        let dialA = try await nextDial(from: endpoints, index: 0)
        let sessionA = FakeSession()
        sessionA.responder = answersCalls
        dialA.give(.welcomed(session: sessionA, welcome: IrohWelcome(device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        #expect(await until { model.store.connection == .open })

        // Hold removePairing behind a gate so Cancel runs while the revoked slot still owns epA.
        let removeEntered = TestGate()
        let allowRemove = TestGate()
        await model.multiRelay.setBeforeRemovePairing { _ in
            removeEntered.open()
            await allowRemove.wait()
        }

        // Start replacement pairing for epA, then revoke the old slot.
        model.pair(link: linkA)
        _ = try await nextDial(from: endpoints, index: 1)
        sessionA.end(.closed(code: Direct.closeNotPaired, reason: Direct.Reason.revoked))
        await removeEntered.wait()
        #expect(forgets.all.isEmpty)

        // Cancel replacement while removePairing is still blocked: deletion re-defers because the
        // old slot still owns epA in MultiRelay.
        model.cancelPairing()
        #expect(forgets.all.isEmpty)
        #expect(try transportKeys.load(endpointId: epA) != nil)

        // Once removePairing finishes releasing ownership, the deferred key deletion must flush!
        allowRemove.open()
        #expect(await until { forgets.all == [epA] })
        #expect(try transportKeys.load(endpointId: epA) == nil)
    }

    @Test func backgroundForegroundBackgroundBeforeDrainCompletesDoesNotResumeConnections() async throws {
        let pairedA = DirectPairing(iroh: daemonA, wss: nil, hostId: "hA", hostName: "Mac A", device: "dA")
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore([pairedA])
        let transportKeys = InMemoryTransportKeyStore(byEndpoint: [epA: Data(repeating: 0x11, count: 32)])
        let model = makeModel(
            endpoints: endpoints, pairings: pairings, transportKeys: transportKeys,
            backgroundPauseDelay: .zero)
        model.start()

        let dialA = try await nextDial(from: endpoints, index: 0)
        let sessionA = FakeSession()
        sessionA.responder = answersCalls
        dialA.give(.welcomed(session: sessionA, welcome: IrohWelcome(device: "dA", hostId: "hA", hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        sessionA.deliver(.frame(hostsJSON([(id: "hA", name: "Mac A")])))
        #expect(await until { model.store.host("hA")?.online == true })
        let oldClient = try #require(endpoints.client(0))

        let pauseEntered = TestGate()
        let allowPauseFinish = TestGate()
        await model.multiRelay.setBeforePauseDrain {
            pauseEntered.open()
            await allowPauseFinish.wait()
        }

        // 1. Enter background and block inside pause drain.
        model.backgrounded()
        await pauseEntered.wait()

        // 2. Rapid foreground then immediate second background before drain completes.
        model.foregrounded()
        model.backgrounded()
        try? await Task.sleep(for: .milliseconds(25))

        // 3. Unblock drain: obsolete foreground task must NOT resume connections.
        allowPauseFinish.open()
        #expect(await until { oldClient.isClosed })
        try? await Task.sleep(for: .milliseconds(100))
        #expect(endpoints.count == 1, "obsolete foreground task must not create a new endpoint after a newer background transition")
        #expect(model.store.host("hA")?.online == false)
    }

    @Test func pruningPreservesOfflineLinkedPeerInSidebarAndPartialConnectivityResolvesConsistentHost() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("rp-linked-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let hostA = UUID().uuidString.lowercased()
        let hostB = UUID().uuidString.lowercased()
        let linkedPeer = UUID().uuidString.lowercased()
        let staleHost = UUID().uuidString.lowercased()

        // Cache both an offline linked peer of hostA and a truly stale leftover host.
        for (id, name) in [(linkedPeer, "Linked Peer"), (staleHost, "Stale Mac")] {
            try Data(#"{"name":"\#(name)","seen":0,"snapshot":{"threads":[],"items":[],"queued":[],"alerts":{},"warps":[],"capabilities":{"sync":true,"turns":true},"sidebarThreads":[]}}"#.utf8)
                .write(to: dir.appendingPathComponent("\(id).sidebar.json"))
            try Data("db".utf8).write(to: dir.appendingPathComponent("\(id).sqlite"))
        }

        // Pair hostA only; hostA's snapshot references linkedPeer in sidebarThreads.
        let pairedA = DirectPairing(iroh: daemonA, wss: nil, hostId: hostA, hostName: "Mac A", device: "dA")
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore([pairedA])
        let transportKeys = InMemoryTransportKeyStore(byEndpoint: [epA: Data(repeating: 0xA1, count: 32)])
        let suiteName = "ai.river.pilot.tests.\(UUID().uuidString)"
        let ud = UserDefaults(suiteName: suiteName)!
        ud.set(hostB, forKey: "sidebarOrderingHost")

        let model = makeModel(
            endpoints: endpoints, pairings: pairings, transportKeys: transportKeys,
            defaults: ud, cacheDirectory: dir)
        model.start()

        let dialA = try await nextDial(from: endpoints, index: 0)
        let sessionA = FakeSession()
        sessionA.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                return [
                    "type": "result", "host": host, "id": id,
                    "result": [
                        "threads": [
                            [
                                "id": "t-on-A", "title": "Thread on A", "cwd": "/tmp", "model": "test",
                                "placement": "active", "position": 0, "status": "idle", "unread": false,
                                "lastUsedAt": "2026-12-07T00:00:00Z",
                            ]
                        ],
                        "items": [], "queued": [], "alerts": [:],
                        "sidebarThreads": [
                            [
                                "id": "t-on-A", "host": .string(hostA), "title": "Thread on A",
                                "placement": "active", "position": 0, "status": "idle", "unread": false,
                            ],
                            [
                                "id": "t-on-peer", "host": .string(linkedPeer), "title": "Thread on Peer",
                                "placement": "active", "position": 1, "status": "idle", "unread": false,
                            ],
                        ],
                    ],
                ]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        dialA.give(.welcomed(session: sessionA, welcome: IrohWelcome(device: "dA", hostId: hostA, hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        sessionA.deliver(.frame(hostsJSON([(id: hostA, name: "Mac A")])))

        // Wait for staleHost to be pruned once hostA finishes its snapshot sync.
        #expect(await until { model.store.host(staleHost) == nil })
        #expect(await until {
            !FileManager.default.fileExists(atPath: dir.appendingPathComponent("\(staleHost).sqlite").path)
        })

        // Offline linked peer referenced in hostA's sidebarThreads must NOT be pruned!
        #expect(model.store.host(linkedPeer) != nil)
        #expect(FileManager.default.fileExists(atPath: dir.appendingPathComponent("\(linkedPeer).sqlite").path))

        // Partial connectivity: orderingHost points at absent offline hostB, while hostA is online.
        // `selectedHost` resolves consistently to hostA and ThreadGrouping with `selectedHost?.id`
        // shows hostA's threads (never an empty list).
        model.chooseOrderingHost(hostB)
        #expect(model.selectedHost?.id == hostA)
        let sections = ThreadGrouping.byWarp(hosts: model.store.hosts, orderingHost: model.selectedHost?.id, placement: .active)
        #expect(sections.flatMap(\.rows).contains { $0.thread.id == "t-on-A" })
    }

    @Test func forgettingComputerWithBufferedHostsUpdateAndOfflineSiblingNeverResurrectsForgottenHost() async throws {
        let hostA = UUID().uuidString.lowercased()
        let hostB = UUID().uuidString.lowercased()
        let pairedA = DirectPairing(iroh: daemonA, wss: nil, hostId: hostA, hostName: "Mac A", device: "dA")
        let pairedB = DirectPairing(iroh: daemonB, wss: nil, hostId: hostB, hostName: "Mac B", device: "dB")
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore([pairedA, pairedB])
        let transportKeys = InMemoryTransportKeyStore(byEndpoint: [
            epA: Data(repeating: 0xA1, count: 32), epB: Data(repeating: 0xB2, count: 32),
        ])
        let model = makeModel(endpoints: endpoints, pairings: pairings, transportKeys: transportKeys)
        model.start()

        // Connect hostA; leave hostB offline (never welcoming dialB) so settledHostIds stays nil.
        let dialA = try await nextDial(from: endpoints, index: 0)
        _ = try await nextDial(from: endpoints, index: 1)
        let sessionA = FakeSession()
        sessionA.responder = answersCalls
        dialA.give(.welcomed(session: sessionA, welcome: IrohWelcome(device: "dA", hostId: hostA, hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        sessionA.deliver(.frame(hostsJSON([(id: hostA, name: "Mac A")])))
        #expect(await until { model.store.host(hostA)?.online == true })

        // Hold removePairing behind a gate so stale `.hosts([hostA])` frames arrive and get
        // processed while removal is still in flight.
        let removeEntered = TestGate()
        let allowRemove = TestGate()
        defer { allowRemove.open() }
        await model.multiRelay.setBeforeRemovePairing { _ in
            removeEntered.open()
            await allowRemove.wait()
        }

        // Forget hostA while hostB is offline (so settledHostIds cannot prune anything).
        await model.forget(hostId: hostA)
        await removeEntered.wait()

        // Deliver a changed `.hosts([hostA])` update (different name so MultiRelay does NOT
        // deduplicate it) from hostA's still-open slot before removePairing finishes!
        sessionA.deliver(.frame(hostsJSON([(id: hostA, name: "Mac A Renamed")])))
        try? await Task.sleep(for: .milliseconds(30))
        #expect(model.store.host(hostA) == nil, "stale buffered hosts update must not resurrect forgotten host")

        // Release removePairing and wait for the removal barrier to drain.
        allowRemove.open()
        #expect(await until { sessionA.isClosed })
        try? await Task.sleep(for: .milliseconds(50))
        #expect(model.pairings.map(\.hostId) == [hostB])
        #expect(model.store.host(hostA) == nil, "forgotten host must remain absent even with another pairing offline")
    }

    @Test func backgroundCleanupWaitsForDrainedDeletionProcessingAndSidebarPersistenceBeforeEnding() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("rp-bg-del-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let hostA = UUID().uuidString.lowercased()
        let pairedA = DirectPairing(iroh: daemonA, wss: nil, hostId: hostA, hostName: "Mac A", device: "dA")
        let endpoints = EndpointRecorder()
        let pairings = InMemoryDirectPairingStore([pairedA])
        let transportKeys = InMemoryTransportKeyStore(byEndpoint: [epA: Data(repeating: 0x11, count: 32)])
        let model = makeModel(
            endpoints: endpoints, pairings: pairings, transportKeys: transportKeys,
            backgroundPauseDelay: .zero, cacheDirectory: dir)
        model.start()

        let dialA = try await nextDial(from: endpoints, index: 0)
        let sessionA = FakeSession()
        sessionA.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                return [
                    "type": "result", "host": host, "id": id,
                    "result": [
                        "threads": [
                            [
                                "id": "t-del", "title": "Will Delete", "cwd": "/tmp", "model": "test",
                                "placement": "active", "position": 0, "status": "idle", "unread": false,
                                "lastUsedAt": "2026-12-07T00:00:00Z",
                            ]
                        ],
                        "items": [], "queued": [], "alerts": [:],
                        "capabilities": ["sync": true, "turns": true],
                        "sidebarThreads": [
                            [
                                "id": "t-del", "host": .string(hostA), "title": "Will Delete",
                                "placement": "active", "position": 0, "status": "idle", "unread": false,
                            ]
                        ],
                    ],
                ]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        dialA.give(.welcomed(session: sessionA, welcome: IrohWelcome(device: "dA", hostId: hostA, hostName: "Mac A", relays: [], lookup: .none, addrs: daemonA.addrs, wss: nil)))
        sessionA.deliver(.frame(hostsJSON([(id: hostA, name: "Mac A")])))
        #expect(await until { model.store.host(hostA)?.syncGeneration == 1 })

        let sidebarURL = dir.appendingPathComponent("\(hostA).sidebar.json")
        #expect(await until {
            (try? String(contentsOf: sidebarURL, encoding: .utf8))?.contains("t-del") == true
        })

        // Capture store & disk state AT THE EXACT MOMENT background cleanup finishes and ends the
        // iOS background task.
        var cleanupEnded = false
        var deletedInStoreAtEnd = false
        var deletedOnDiskAtEnd = false
        model.onBackgroundCleanupEnded = {
            cleanupEnded = true
            deletedInStoreAtEnd = model.store.isDeleted("t-del")
            let raw = (try? String(contentsOf: sidebarURL, encoding: .utf8)) ?? ""
            deletedOnDiskAtEnd = !raw.contains("t-del")
        }

        // Queue a deletion right as the app enters background.
        let deletionFrame: JSONValue = [
            "type": "event",
            "host": .string(hostA),
            "event": "river-pilot-event",
            "payload": ["kind": "threadDeleted", "threadId": "t-del", "deleted": true],
        ]
        sessionA.deliver(.frame(String(decoding: try JSONCoding.encoder.encode(deletionFrame), as: UTF8.self)))
        model.backgrounded()

        #expect(await until { cleanupEnded })
        #expect(deletedInStoreAtEnd, "ThreadStore must have applied drained deletion before background task ends")
        #expect(deletedOnDiskAtEnd, "updated sidebar without deleted thread must be persisted to disk before background task ends")
    }
}

nonisolated private final class TestGate: @unchecked Sendable {
    private let lock = NSLock()
    private var opened = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    func wait() async {
        if lock.withLock({ opened }) { return }
        await withCheckedContinuation { continuation in
            let immediate = lock.withLock {
                if opened { return true }
                waiters.append(continuation)
                return false
            }
            if immediate { continuation.resume() }
        }
    }

    func open() {
        let toWake: [CheckedContinuation<Void, Never>] = lock.withLock {
            opened = true
            defer { waiters = [] }
            return waiters
        }
        for w in toWake { w.resume() }
    }
}
