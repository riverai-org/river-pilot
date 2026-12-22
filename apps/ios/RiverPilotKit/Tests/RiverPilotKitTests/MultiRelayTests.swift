import Foundation
import Testing

@testable import RiverPilotKit

/// Connector wrapping a `ScriptedOpener` directly as a `RiverPilotConnector`.
private final class ScriptedConnector: RiverPilotConnector, @unchecked Sendable {
    let opener: ScriptedOpener
    let liveness: Liveness

    init(_ opener: ScriptedOpener, liveness: Liveness = .pinged) {
        self.opener = opener
        self.liveness = liveness
    }

    func connect() async throws -> any RiverPilotConnection {
        try await opener.open(URLRequest(url: URL(string: "wss://test.local/client")!))
    }
}

private func hostsFrame(_ hosts: [(id: String, name: String)]) -> JSONValue {
    [
        "type": "hosts",
        "hosts": .array(
            hosts.map { ["id": .string($0.id), "name": .string($0.name), "protocol": 1, "version": "1.0"] }
        ),
    ]
}

private func threadDeletedEvent(host: String, threadId: String) -> JSONValue {
    [
        "type": "event",
        "host": .string(host),
        "event": "river-pilot-event",
        "payload": [
            "kind": "threadDeleted",
            "threadId": .string(threadId),
            "deleted": true,
        ],
    ]
}

private func textEvent(host: String, threadId: String, label: String) -> JSONValue {
    [
        "type": "event",
        "host": .string(host),
        "event": "river-pilot-event",
        "payload": [
            "kind": "notification",
            "threadId": .string(threadId),
            "text": .string(label),
        ],
    ]
}

private func pairing(hostId: String, name: String, endpointId: String? = nil, device: String = "d1") -> DirectPairing {
    if let endpointId {
        return DirectPairing(
            iroh: IrohDaemonAddress(endpointId: endpointId, relays: [], lookup: .none, addrs: ["127.0.0.1:7842"]),
            wss: nil, hostId: hostId, hostName: name, device: device)
    }
    return DirectPairing(
        url: URL(string: "wss://\(hostId).local:8722/client")!, pin: Data(repeating: 0xAA, count: 32),
        hostId: hostId, hostName: name, device: device)
}

@Suite(.timeLimit(.minutes(1)))
struct MultiRelayTests {

    // MARK: - DirectPairingStorage migration & downgrade reconciliation

    @Test func directPairingStorageMigratesLegacyAndReconcilesDowngradeChanges() throws {
        var listData: Data?
        var legacyData: Data?
        var snapshotData: Data?

        let a = pairing(hostId: "hA", name: "Mac A", endpointId: "epA")
        let b = pairing(hostId: "hB", name: "Mac B", endpointId: "epB")
        let c = pairing(hostId: "hC", name: "Mac C", endpointId: "epC")

        func loadAll() throws -> [DirectPairing] {
            try DirectPairingStorage.loadAll(
                readList: { listData },
                readLegacy: { legacyData },
                readLegacySnapshot: { snapshotData },
                writeAll: { try saveAll($0) })
        }

        func saveAll(_ items: [DirectPairing]) throws {
            try DirectPairingStorage.saveAll(
                items,
                writeList: { listData = $0 },
                deleteList: { listData = nil },
                writeLegacy: { legacyData = $0 },
                deleteLegacy: { legacyData = nil },
                writeLegacySnapshot: { snapshotData = $0 },
                deleteLegacySnapshot: { snapshotData = nil })
        }

        // 1. Upgrade migration from single legacy pairing.
        legacyData = try JSONEncoder().encode(a)
        #expect(try loadAll() == [a])

        // 2. Saving multiple pairings deduplicates by hostId and mirrors first to legacy + snapshot.
        try saveAll([a, b, a])
        #expect(try loadAll() == [a, b])
        #expect(legacyData == snapshotData)
        #expect(try JSONDecoder().decode(DirectPairing.self, from: try #require(legacyData)) == a)

        // 3. Downgrade clear: legacy single-pairing build cleared `direct-pairing`.
        legacyData = nil
        #expect(try loadAll() == [b], "legacy-cleared primary pairing is removed on re-upgrade while B survives")
        #expect(legacyData == snapshotData)
        #expect(try JSONDecoder().decode(DirectPairing.self, from: try #require(legacyData)) == b)

        // 4. Downgrade replace: legacy single-pairing build replaced `direct-pairing` with C.
        legacyData = try JSONEncoder().encode(c)
        #expect(try loadAll() == [c], "replaced legacy primary is swapped for C on re-upgrade")

        // 5. Clearing removes all three records.
        try saveAll([])
        #expect(listData == nil && legacyData == nil && snapshotData == nil)
        #expect(try loadAll().isEmpty)
    }

    // MARK: - IrohEndpoints per-endpoint lifecycle

    @Test func irohEndpointsIsolateKeysPathsReleaseAndFanOutNetworkChange() throws {
        let store = InMemoryTransportKeyStore()
        let clientsBox = OSAllocatedBox<[FakeClient]>([])
        let secretsBox = OSAllocatedBox<[Data]>([])
        let nextByteBox = OSAllocatedBox<UInt8>(0x10)
        let core = PhoneCore(
            parseLink: { _ in throw PairingLinkProblem.notALink },
            newTransportSecret: {
                var byte: UInt8 = 0
                nextByteBox.mutate {
                    byte = $0
                    $0 += 1
                }
                return Data(repeating: byte, count: 32)
            },
            makeClient: { secret, _, _ in
                let client = FakeClient()
                clientsBox.mutate { $0.append(client) }
                secretsBox.mutate { $0.append(secret) }
                return client
            })
        let pathsRecorded = OSAllocatedBox<[String: IrohPath]>([:])
        let endpoints = IrohEndpoints(
            core: core, transportKeys: store,
            device: PhoneDeviceInfo(platform: "ios", model: "iPhone", os: "iOS 27", appVersion: "1.0"),
            onPathsChanged: { pathsRecorded.value = $0 })
        let key = SoftwareDeviceKey()

        let c1 = try endpoints.endpoint(for: "ep1", key: key)
        let c2 = try endpoints.endpoint(for: "ep2", key: key)
        let pairingClient = FakeClient()
        endpoints.setPairingClient(pairingClient)
        #expect(c1 !== c2)
        let secrets = secretsBox.value
        let clients = clientsBox.value
        #expect(secrets.count == 2 && secrets[0] != secrets[1])
        #expect(try store.load(endpointId: "ep1") == secrets[0])
        #expect(try store.load(endpointId: "ep2") == secrets[1])

        // Network change reaches all settled endpoints plus the active pairing client.
        endpoints.networkChange()
        #expect(clients[0].networkChanges == 1)
        #expect(clients[1].networkChanges == 1)
        #expect(pairingClient.networkChanges == 1)

        // Per-endpoint paths are independent.
        let p1 = IrohPath(kind: .direct, remote: "10.0.0.1:7842")
        let p2 = IrohPath(kind: .relayed, remote: "https://relay.example")
        endpoints.recordPath(p1, for: "ep1")
        endpoints.recordPath(p2, for: "ep2")
        #expect(endpoints.path(for: "ep1") == p1)
        #expect(endpoints.path(for: "ep2") == p2)
        endpoints.leftIroh(endpointId: "ep1")
        #expect(endpoints.path(for: "ep1") == nil)
        #expect(endpoints.path(for: "ep2") == p2)
        #expect(pathsRecorded.value == ["ep2": p2])

        // releaseAll(keeping:) shuts down ep1 while keeping ep2 and preserving ep1's key.
        endpoints.releaseAll(keeping: ["ep2"])
        #expect(clients[0].isClosed)
        #expect(!clients[1].isClosed)
        #expect(try store.load(endpointId: "ep1") == secrets[0], "release keeps transport key")

        // forget shuts down ep2 and deletes only ep2's transport key.
        try endpoints.forget(endpointId: "ep2")
        #expect(clients[1].isClosed)
        #expect(try store.load(endpointId: "ep2") == nil)
        #expect(try store.load(endpointId: "ep1") == secrets[0])
    }

    // MARK: - RelayClient.drainAndClose()

    @Test func relayClientDrainAndCloseFlushesBackpressureStalledDeletionFrame() async throws {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        opener.enqueue(socket)
        let relay = RelayClient(connector: ScriptedConnector(opener), timing: fastTiming)
        await relay.start()

        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        // Fill UpdateChannel (capacity = 8) plus extra frames so serve() suspends on sendData.
        for i in 0..<(RelayClient.updateCapacity + 3) {
            socket.deliver(textEvent(host: "h1", threadId: "t-\(i)", label: "msg-\(i)"))
        }
        let deletionThread = "t-deleted"
        socket.deliver(threadDeletedEvent(host: "h1", threadId: deletionThread))
        while relay.bufferedUpdateCount < RelayClient.updateCapacity {
            try await Task.sleep(for: .milliseconds(5))
        }

        // Kick off drainAndClose() while consumer drains concurrently.
        let draining = Task { await relay.drainAndClose() }
        var seen: [RelayUpdate] = []
        while let update = await updates.next() {
            seen.append(update)
        }
        await draining.value

        let sawDeletion = seen.contains { update in
            if case .event(let host, let event, let payload) = update {
                return host == "h1" && event == "river-pilot-event"
                    && payload["kind"]?.stringValue == "threadDeleted"
                    && payload["threadId"]?.stringValue == deletionThread
            }
            return false
        }
        #expect(sawDeletion, "drainAndClose must flush buffered and backpressure-stalled deletion frames")
        #expect(socket.isClosed)
    }

    // MARK: - MultiRelay multiplexing, routing, isolation & proxy preservation

    @Test func githubStatusAcceptsMissingDetailsAndRejectsUnknownStates() throws {
        for state in [GitHubCLIStatus.State.notFound, .signedOut, .unavailable] {
            let wire: JSONValue = ["state": .string(state.rawValue), "checkedAt": "2026-01-01T02:00:00Z"]
            let status = try wire.decode(GitHubCLIStatus.self)
            #expect(status.state == state && status.login == nil && status.lastSyncAt == nil)
        }
        let unknown: JSONValue = ["state": "future", "checkedAt": "2026-01-01T02:00:00Z"]
        #expect(throws: DecodingError.self) { try unknown.decode(GitHubCLIStatus.self) }
    }

    @MainActor
    @Test func githubStatusRequiresTheCurrentDirectSnapshotAndNeverUsesAProxy() async throws {
        let socket = ScriptedSocket()
        let opener = ScriptedOpener()
        opener.enqueue(socket)
        let allocator = SlotTokenAllocator()
        let multi = MultiRelay(timing: storeTiming, allocator: allocator, initialSlots: [
            InitialSlotSpec(token: allocator.allocate(hostId: "mac", endpointId: nil), hostId: "mac", endpointId: nil, connector: opener)
        ])
        let store = ThreadStore(relay: multi)
        defer { store.stop() }
        let caps = OSAllocatedBox<JSONValue>([:])
        socket.responder = { frame in
            guard frame["call"] == "snapshot" else { return nil }
            let snapshot: JSONValue = ["threads": [], "items": [], "alerts": [:], "queued": [], "capabilities": caps.value]
            return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": snapshot]
        }
        store.start()
        socket.deliver(hostsFrame([("mac", "Mac"), ("vm", "VM")]))
        try #require(await eventually { store.hasCurrentSnapshot("mac") && store.hasCurrentSnapshot("vm") })
        await #expect(throws: StoreError.self) { try await store.gitHubCLIStatus(host: "mac") }
        caps.value = ["githubCliStatus": true]
        store.resync()
        try #require(await eventually { store.hosts.allSatisfy { $0.syncGeneration == 2 } })
        await #expect(throws: RelayError.self) { try await store.gitHubCLIStatus(host: "vm") }
        #expect(!socket.sentFrames.contains { $0["call"] == "github_cli_status" })

        let request = Task { try await store.gitHubCLIStatus(host: "mac") }
        try #require(await eventually { socket.sentFrames.last?["call"] == "github_cli_status" })
        let frame = try #require(socket.sentFrames.last)
        #expect(frame["host"] == "mac" && frame["args"] == [:])
        let status: JSONValue = ["state": "connected", "login": "octo", "version": "2.0", "path": "/bin/gh",
            "checkedAt": "2026-01-01T02:00:00.123Z", "lastSyncAt": "2026-01-01T01:00:00Z"]
        store.resync(host: "mac")
        try #require(await eventually { store.host("mac")?.syncGeneration == 3 })
        socket.deliver(["type": "result", "host": "mac", "id": frame["id"]!, "result": status])
        await #expect(throws: StoreError.self) { try await request.value }

        socket.responder = { frame in ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": status] }
        let checked = try await store.gitHubCLIStatus(host: "mac")
        #expect(checked.state == .connected && checked.login == "octo")
        #expect(checked.path == "/bin/gh" && checked.version == "2.0")
        #expect(ISODate.parse(checked.checkedAt) != nil && ISODate.parse(checked.lastSyncAt) != nil)
    }

    @Test func multiRelayConnectsSimultaneouslyIsolatesDisconnectsAndPrefersDirectOverProxy() async throws {
        let openerA = ScriptedOpener()
        let openerB = ScriptedOpener()
        let socketA = ScriptedSocket()
        let socketB = ScriptedSocket()
        socketA.responder = { frame in
            ["type": "result", "host": frame["host"] ?? "", "id": frame["id"] ?? 0, "result": ["via": "A"]]
        }
        socketB.responder = { frame in
            ["type": "result", "host": frame["host"] ?? "", "id": frame["id"] ?? 0, "result": ["via": "B"]]
        }
        openerA.enqueue(socketA)
        openerB.enqueue(socketB)

        let allocator = SlotTokenAllocator()
        let multi = MultiRelay(
            timing: fastTiming,
            allocator: allocator,
            initialSlots: [
                InitialSlotSpec(
                    token: allocator.allocate(hostId: "hA", endpointId: "epA"), hostId: "hA", endpointId: "epA",
                    connector: ScriptedConnector(openerA)),
                InitialSlotSpec(
                    token: allocator.allocate(hostId: "hB", endpointId: "epB"), hostId: "hB", endpointId: "epB",
                    connector: ScriptedConnector(openerB)),
            ])

        let statusBox = OSAllocatedBox<MultiRelayStatus>(MultiRelayStatus())
        let statusReader = Task {
            for await status in multi.statusUpdates {
                statusBox.value = status
            }
        }
        defer { statusReader.cancel() }

        await multi.start()
        var updates = multi.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        // Both A and B advertise each other as linked peers.
        socketA.deliver(hostsFrame([(id: "hA", name: "Mac A"), (id: "hB", name: "Mac B")]))
        socketB.deliver(hostsFrame([(id: "hB", name: "Mac B"), (id: "hA", name: "Mac A")]))

        // Wait until settledHostIds emits both hosts.
        try #require(await eventually { statusBox.value.settledHostIds == Set(["hA", "hB"]) })

        // Calls for hA go through A, and calls for hB go directly through B (not A's proxy).
        let resA = try await multi.call(host: "hA", "ping")
        let resB = try await multi.call(host: "hB", "ping")
        #expect(resA["via"]?.stringValue == "A")
        #expect(resB["via"]?.stringValue == "B")
        #expect(try await multi.call(host: "hB", "account_limits")["via"] == "B")

        // Event deduplication: an event for hB arriving from A's proxy is dropped while B is direct.
        socketA.deliver(textEvent(host: "hB", threadId: "t-proxy-dup", label: "fromA"))
        socketB.deliver(textEvent(host: "hB", threadId: "t-direct", label: "fromB"))
        var sawDirect = false
        var sawProxyDup = false
        while !sawDirect, let update = await updates.next() {
            if case .event(let host, _, let payload) = update, host == "hB" {
                if payload["threadId"]?.stringValue == "t-proxy-dup" { sawProxyDup = true }
                if payload["threadId"]?.stringValue == "t-direct" { sawDirect = true }
            }
        }
        #expect(sawDirect)
        #expect(!sawProxyDup, "proxy duplicate events must be suppressed while direct route owns the host")

        // Isolated disconnect: B drops, A stays open and still proxies B -> hostConnections["hB"] stays .open!
        socketB.drop()
        try #require(await eventually {
            if case .offline = statusBox.value.slotStates["hB"]?.state { return true }
            return false
        })
        #expect(statusBox.value.slotStates["hA"]?.state == .open)
        #expect(statusBox.value.hostConnections["hB"] == .open, "proxy route preserves open host status when direct slot is offline")
        #expect(statusBox.value.settledHostIds == nil, "settledHostIds clears when any slot is offline")

        // Calls for hB now fail over to A's proxy.
        let failoverB = try await multi.call(host: "hB", "ping")
        #expect(failoverB["via"]?.stringValue == "A")
        await #expect(throws: RelayError.self) { try await multi.call(host: "hB", "account_limits") }
        #expect(!socketA.sentFrames.contains { $0["call"] == "account_limits" })
        #expect(statusBox.value.slotStates["hB"]?.isDirectRoute == false)
        await #expect(throws: RelayError.self) { try await multi.gitHubCLIStatus(host: "hB") }
        #expect(!socketA.sentFrames.contains { $0["call"] == "github_cli_status" })

        await multi.close()
    }

    // MARK: - Route-transition boundary serialized with event forwarding under buffer saturation

    @Test func proxyDeletionEventDuringDirectToProxyFailoverIsSerializedAfterRouteBoundary() async throws {
        let openerA = ScriptedOpener()
        let openerB = ScriptedOpener()
        let socketA = ScriptedSocket()
        let socketB = ScriptedSocket()
        openerA.enqueue(socketA)
        openerB.enqueue(socketB)

        let allocator = SlotTokenAllocator()
        let multi = MultiRelay(
            timing: fastTiming,
            allocator: allocator,
            initialSlots: [
                InitialSlotSpec(
                    token: allocator.allocate(hostId: "hA", endpointId: "epA"), hostId: "hA", endpointId: "epA",
                    connector: ScriptedConnector(openerA)),
                InitialSlotSpec(
                    token: allocator.allocate(hostId: "hB", endpointId: "epB"), hostId: "hB", endpointId: "epB",
                    connector: ScriptedConnector(openerB)),
            ])

        let statusBox = OSAllocatedBox<MultiRelayStatus>(MultiRelayStatus())
        let statusReader = Task {
            for await status in multi.statusUpdates { statusBox.value = status }
        }
        defer { statusReader.cancel() }

        await multi.start()
        var updates = multi.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        socketA.deliver(hostsFrame([(id: "hA", name: "Mac A"), (id: "hB", name: "Mac B")]))
        socketB.deliver(hostsFrame([(id: "hB", name: "Mac B")]))
        try #require(await eventually { statusBox.value.settledHostIds == Set(["hA", "hB"]) })

        // Drain initial hosts updates before saturating the output channel.
        while multi.bufferedUpdateCount > 0 {
            _ = await updates.next()
        }

        // Saturate MultiRelay's bounded output buffer (capacity = 32) from A's own host hA.
        for i in 0..<(MultiRelay.updateCapacity + 2) {
            socketA.deliver(textEvent(host: "hA", threadId: "fill-\(i)", label: "fill"))
        }
        try #require(await eventually { multi.bufferedUpdateCount == MultiRelay.updateCapacity })

        // Trigger direct->proxy failover by dropping B, then immediately emit a proxy threadDeleted
        // for hB from A while the output buffer is saturated.
        socketB.drop()
        try #require(await eventually { socketB.isClosed })
        try? await Task.sleep(for: .milliseconds(25))
        socketA.deliver(threadDeletedEvent(host: "hB", threadId: "t-gone-on-failover"))

        // Drain updates and verify strict ordering:
        //   1. removal boundary .hosts([hA]) (without hB)
        //   2. re-add .hosts([hA, hB]) (with hB on proxy route)
        //   3. proxy threadDeleted event for hB strictly AFTER re-add (never interleaved between 1 and 2!)
        var seen: [RelayUpdate] = []
        while let u = await updates.next() {
            seen.append(u)
            if case .event(let host, _, let payload) = u,
                host == "hB", payload["threadId"]?.stringValue == "t-gone-on-failover"
            {
                break
            }
        }

        let boundaryIdx = try #require(seen.firstIndex { u in
            if case .hosts(let list) = u { return list.map(\.id) == ["hA"] }
            return false
        }, "must emit removal boundary without hB on direct->proxy failover")
        let readdIdx = try #require(seen[(boundaryIdx + 1)...].firstIndex { u in
            if case .hosts(let list) = u { return Set(list.map(\.id)) == Set(["hA", "hB"]) }
            return false
        }, "must emit re-add host list with hB after boundary")
        let deletionIdx = try #require(seen.firstIndex { u in
            if case .event(let host, _, let payload) = u {
                return host == "hB" && payload["threadId"]?.stringValue == "t-gone-on-failover"
            }
            return false
        }, "proxy deletion event must be delivered")

        #expect(readdIdx == boundaryIdx + 1, "no event or host update may interleave between removal boundary and re-add")
        #expect(deletionIdx > readdIdx, "proxy deletion must arrive after the re-add host list")

        await multi.close()
    }

    // MARK: - Background pause/drain & re-pairing drain + ownership

    @Test func pauseDrainsBufferedDeletionsCancellationSafelyAndResumeRestarts() async throws {
        let opener = ScriptedOpener()
        let first = ScriptedSocket()
        let second = ScriptedSocket()
        opener.enqueue(first)
        opener.enqueue(second)
        let pausedEndpoints = OSAllocatedBox<[String]>([])

        let allocator = SlotTokenAllocator()
        let multi = MultiRelay(
            timing: fastTiming,
            onSlotPaused: { ep in pausedEndpoints.mutate { $0.append(ep) } },
            allocator: allocator,
            initialSlots: [
                InitialSlotSpec(
                    token: allocator.allocate(hostId: "hA", endpointId: "epA"), hostId: "hA", endpointId: "epA",
                    connector: ScriptedConnector(opener))
            ])
        await multi.start()
        var updates = multi.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        first.deliver(hostsFrame([(id: "hA", name: "Mac A")]))
        guard case .hosts(let initialHosts) = await updates.next() else {
            Issue.record("expected initial hosts")
            return
        }
        #expect(initialHosts.map(\.id) == ["hA"])

        // Fill output buffer + deliver a threadDeleted right before pause.
        for i in 0..<MultiRelay.updateCapacity {
            first.deliver(textEvent(host: "hA", threadId: "m-\(i)", label: "m"))
        }
        first.deliver(threadDeletedEvent(host: "hA", threadId: "t-paused-del"))
        try #require(await eventually { multi.bufferedUpdateCount == MultiRelay.updateCapacity })

        // Start pause() and immediately cancel the caller task; pauseDrain must still complete!
        let caller = Task { _ = await multi.pause() }
        try? await Task.sleep(for: .milliseconds(10))
        caller.cancel()

        var sawDeletion = false
        var sawEmptyHosts = false
        while !(sawDeletion && sawEmptyHosts), let u = await updates.next() {
            if case .event(let host, _, let payload) = u,
                host == "hA", payload["threadId"]?.stringValue == "t-paused-del"
            {
                sawDeletion = true
            }
            if case .hosts(let list) = u, list.isEmpty {
                sawEmptyHosts = true
            }
        }
        #expect(sawDeletion, "buffered deletion must drain even when pause caller is cancelled")
        #expect(pausedEndpoints.value == ["epA"])

        // Resume restarts the paused slot cleanly on the second socket.
        await multi.resume()
        second.deliver(hostsFrame([(id: "hA", name: "Mac A")]))
        var reopened = false
        while !reopened, let u = await updates.next() {
            if case .hosts(let list) = u, list.map(\.id) == ["hA"] { reopened = true }
        }
        #expect(reopened)
        await multi.close()
    }

    @Test func promoteSlotAdvancesTokenDrainsReplacedSlotAndPreservesEndpointOwnership() async throws {
        let oldOpener = ScriptedOpener()
        let oldSocket = ScriptedSocket()
        oldOpener.enqueue(oldSocket)

        let allocator = SlotTokenAllocator()
        let multi = MultiRelay(
            timing: fastTiming,
            allocator: allocator,
            initialSlots: [
                InitialSlotSpec(
                    token: allocator.allocate(hostId: "hA", endpointId: "epA"), hostId: "hA", endpointId: "epA",
                    connector: ScriptedConnector(oldOpener))
            ])
        let oldToken = try #require(multi.currentSlotToken(for: "hA"))
        await multi.start()
        var updates = multi.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))
        oldSocket.deliver(hostsFrame([(id: "hA", name: "Mac A")]))
        _ = await updates.next()

        // Hold promotion before drain to verify ownsEndpoint stays true across blocked promotion.
        let gate = AsyncGate()
        await multi.setBeforePromoteDrain { _ in await gate.wait() }

        let newOpener = ScriptedOpener()
        let newSocket = ScriptedSocket()
        newOpener.enqueue(newSocket)

        let newToken = multi.reserveSlotToken(for: "hA", endpointId: "epA")
        #expect(newToken > oldToken)
        #expect(multi.currentSlotToken(for: "hA") == newToken, "token advances synchronously before drain")
        #expect(multi.ownsEndpoint("epA"), "promotingEndpoints preserves endpoint ownership during blocked promotion")

        // Stale removePairing with oldToken is ignored.
        await multi.removePairing(hostId: "hA", expectedToken: oldToken)
        #expect(multi.ownsEndpoint("epA"))

        // Queue a deletion on oldSocket before releasing promotion gate.
        oldSocket.deliver(threadDeletedEvent(host: "hA", threadId: "t-before-repair"))
        let promoting = Task {
            await multi.promoteSlot(
                token: newToken, hostId: "hA", endpointId: "epA", connector: ScriptedConnector(newOpener))
        }
        gate.open()
        let promoted = await promoting.value
        #expect(promoted)
        #expect(oldSocket.isClosed)
        #expect(multi.ownsEndpoint("epA"))

        var sawOldDeletion = false
        while !sawOldDeletion, let u = await updates.next() {
            if case .event(let host, _, let payload) = u,
                host == "hA", payload["threadId"]?.stringValue == "t-before-repair"
            {
                sawOldDeletion = true
            }
        }
        #expect(sawOldDeletion, "replaced slot must drain buffered deletion before closing")
        await multi.close()
    }

    @Test func forgettingReservedReplacementRemovesPredecessorSlotAndReleasesOwnership() async throws {
        let oldOpener = ScriptedOpener()
        let oldSocket = ScriptedSocket()
        oldOpener.enqueue(oldSocket)

        let allocator = SlotTokenAllocator()
        let token1 = allocator.allocate(hostId: "hA", endpointId: "epA")
        let multi = MultiRelay(
            timing: fastTiming,
            allocator: allocator,
            initialSlots: [
                InitialSlotSpec(
                    token: token1, hostId: "hA", endpointId: "epA",
                    connector: ScriptedConnector(oldOpener))
            ])
        await multi.start()
        var updates = multi.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        // Reserve token 2 for replacement, then Forget clears token 2 before promotion starts.
        let token2 = multi.reserveSlotToken(for: "hA", endpointId: "epA")
        #expect(multi.clearSlotToken(for: "hA", expectedToken: token2))

        // Removing with token 2 must also remove its still-installed predecessor (token 1).
        await multi.removePairing(hostId: "hA", expectedToken: token2)
        #expect(oldSocket.isClosed, "predecessor slot must be closed when forgetting its reserved replacement")

        // Subsequent promotion for token 2 aborts cleanly and releases promotion ownership.
        let promoted = await multi.promoteSlot(
            token: token2, hostId: "hA", endpointId: "epA", connector: ScriptedConnector(ScriptedOpener()))
        #expect(!promoted)
        #expect(!multi.ownsEndpoint("epA"), "neither predecessor nor abandoned reservation may retain endpoint ownership")
        #expect(multi.currentSlotToken(for: "hA") == nil)
        await multi.close()
    }

    @Test func abandonReservationReleasesPromotionOwnershipWithoutLeaking() async {
        let multi = MultiRelay(timing: fastTiming)
        let token = multi.reserveSlotToken(for: "hA", endpointId: "epA")
        #expect(multi.ownsEndpoint("epA"))
        #expect(multi.currentSlotToken(for: "hA") == token)

        multi.abandonReservation(for: "hA", token: token)
        #expect(!multi.ownsEndpoint("epA"), "abandoned reservation must release promotion ownership")
        #expect(multi.currentSlotToken(for: "hA") == nil)
        await multi.close()
    }

    // MARK: - ThreadStore per-host state & cache pruning

    @Test @MainActor func threadStoreForgetHostsAndPruneUnownedCachedHostsRemovesDiskCache() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("rp-multi-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let staleId = UUID().uuidString.lowercased()
        let keptId = UUID().uuidString.lowercased()
        let staleHost = HostState(
            id: staleId, name: "Stale Mac", online: false, lastSeen: Date(),
            snapshot: Snapshot(
                warps: [], capabilities: Capabilities(sync: true, turns: true),
                sidebarThreads: []),
            warps: [], questionBatches: false, error: nil, syncGeneration: 0)
        let keptHost = HostState(
            id: keptId, name: "Kept Mac", online: false, lastSeen: Date(),
            snapshot: Snapshot(
                warps: [], capabilities: Capabilities(sync: true, turns: true),
                sidebarThreads: []),
            warps: [], questionBatches: false, error: nil, syncGeneration: 0)

        SavedSidebar.save(staleHost, in: dir, at: Date())
        SavedSidebar.save(keptHost, in: dir, at: Date())
        await SavedSidebar.drain()
        // Create dummy sqlite files beside sidebars.
        let staleDb = dir.appendingPathComponent("\(staleId).sqlite")
        let keptDb = dir.appendingPathComponent("\(keptId).sqlite")
        try Data("x".utf8).write(to: staleDb)
        try Data("y".utf8).write(to: keptDb)

        let relay = MultiRelay(timing: fastTiming)
        let store = ThreadStore(relay: relay, cacheDirectory: dir)
        #expect(Set(store.hosts.map(\.id)) == Set([staleId, keptId]))

        store.pruneUnownedCachedHosts(keeping: [keptId])
        #expect(store.hosts.map(\.id) == [keptId])
        try #require(await eventually {
            !store.pendingCacheClears.contains(staleId)
                && !FileManager.default.fileExists(atPath: dir.appendingPathComponent("\(staleId).sidebar.json").path)
                && !FileManager.default.fileExists(atPath: staleDb.path)
        })
        #expect(FileManager.default.fileExists(atPath: dir.appendingPathComponent("\(keptId).sidebar.json").path))
        #expect(FileManager.default.fileExists(atPath: keptDb.path))

        store.forgetHosts([keptId])
        #expect(store.hosts.isEmpty)
        try #require(await eventually {
            !store.pendingCacheClears.contains(keptId)
                && !FileManager.default.fileExists(atPath: dir.appendingPathComponent("\(keptId).sidebar.json").path)
                && !FileManager.default.fileExists(atPath: keptDb.path)
        })
    }

    @Test @MainActor func forgetHostsSerializesCacheTeardownAgainstReopeningSameHost() async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("rp-reopen-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let hostId = UUID().uuidString.lowercased()
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = { frame in
            guard let id = frame["id"], let host = frame["host"] else { return nil }
            switch frame["call"]?.stringValue {
            case "snapshot":
                return [
                    "type": "result", "host": host, "id": id,
                    "result": [
                        "threads": [], "items": [], "queued": [], "alerts": [:],
                        "capabilities": ["sync": true, "turns": true],
                    ],
                ]
            default:
                return ["type": "result", "host": host, "id": id, "result": [:]]
            }
        }
        opener.enqueue(socket)

        let relay = RelayClient(connector: ScriptedConnector(opener), timing: fastTiming)
        let store = ThreadStore(relay: relay, cacheDirectory: dir)
        let teardownBlocked = AsyncGate()
        let releaseTeardown = AsyncGate()
        defer { releaseTeardown.open() }
        store.beforeForgetCacheFinish = {
            teardownBlocked.open()
            await releaseTeardown.wait()
        }
        store.start()
        socket.deliver(hostsFrame([(id: hostId, name: "Mac A")]))
        try #require(await eventually { store.host(hostId)?.syncGeneration == 1 })

        // Forget hostId while teardown pauses before releasing `pendingCacheClears`.
        store.forgetHosts([hostId])
        await teardownBlocked.wait()

        // Re-announce the same host while teardown is still in flight: reopening its TurnCache
        // must be deferred until teardown completes so old clear/unlink cannot race a new cache.
        socket.deliver(hostsFrame([(id: hostId, name: "Mac A")]))
        try #require(await eventually { store.host(hostId)?.syncGeneration == 1 })

        // Release teardown: finishes cleanly and reopens a fresh cache for the re-added host.
        releaseTeardown.open()
        try #require(await eventually { store.host(hostId)?.online == true })
        store.stop()
    }

    @Test @MainActor func forgetHostsIgnoresNonUUIDTraversalHostIds() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("rp-trav-\(UUID().uuidString)", isDirectory: true)
        let dir = root.appendingPathComponent("river-pilot-sync", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }

        let victimId = UUID().uuidString.lowercased()
        let victimDb = dir.appendingPathComponent("\(victimId).sqlite")
        try Data("victim".utf8).write(to: victimDb)

        let store = ThreadStore(relay: MultiRelay(timing: fastTiming), cacheDirectory: dir)
        store.forgetHosts(["../river-pilot-sync/\(victimId)"])
        await SavedSidebar.drain()
        try? await Task.sleep(for: .milliseconds(50))
        #expect(FileManager.default.fileExists(atPath: victimDb.path), "non-UUID host IDs must never unlink files")
    }

    @Test func relayClientDrainAndCloseSealsIrohSessionBeforeShuttingDown() async throws {
        // Mimics native `Session`: `shutdown()` immediately discards queued events while `seal()`
        // lets `recv()` finish draining already-accepted events before returning `.cancelled`.
        let session = SealAwareIrohSession()
        let client = FakeClient()
        let daemon = IrohDaemonAddress(endpointId: "ep-seal", relays: [], lookup: .none, addrs: ["127.0.0.1:7842"])
        let connector = IrohConnector(
            client: client, daemon: { daemon }, accepts: { _ in true })
        let relay = RelayClient(connector: connector, timing: fastTiming)
        await relay.start()

        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        dial.give(
            .welcomed(
                session: session,
                welcome: IrohWelcome(
                    device: "d1", hostId: "h1", hostName: "Mac 1", relays: [], lookup: .none,
                    addrs: daemon.addrs, wss: nil)))

        var updates = relay.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        // Fill RelayClient's UpdateChannel so the reader suspends on sendData while a deletion
        // event still sits queued inside the IrohSession inbox.
        for i in 0..<(RelayClient.updateCapacity + 2) {
            session.enqueue(textEvent(host: "h1", threadId: "fill-\(i)", label: "fill"))
        }
        session.enqueue(threadDeletedEvent(host: "h1", threadId: "t-in-native-inbox"))
        while relay.bufferedUpdateCount < RelayClient.updateCapacity {
            try await Task.sleep(for: .milliseconds(5))
        }

        let draining = Task { await relay.drainAndClose() }
        var seen: [RelayUpdate] = []
        while let u = await updates.next() {
            seen.append(u)
        }
        await draining.value

        #expect(session.wasSealedBeforeShutdown, "drainAndClose must call seal() before shutdown()")
        let sawDeletion = seen.contains { u in
            if case .event(let host, _, let payload) = u {
                return host == "h1" && payload["threadId"]?.stringValue == "t-in-native-inbox"
            }
            return false
        }
        #expect(sawDeletion, "deletion queued in IrohSession inbox must drain before shutdown()")
    }

    @Test func cancelledCollectorUnderBackpressureNeverSuppressesAnotherComputersHostAnnouncement() async throws {
        let openerA = ScriptedOpener()
        let openerB = ScriptedOpener()
        let socketA = ScriptedSocket()
        let socketB = ScriptedSocket()
        openerA.enqueue(socketA)
        openerB.enqueue(socketB)

        let allocator = SlotTokenAllocator()
        let multi = MultiRelay(
            timing: fastTiming,
            allocator: allocator,
            initialSlots: [
                InitialSlotSpec(
                    token: allocator.allocate(hostId: "hA", endpointId: "epA"), hostId: "hA", endpointId: "epA",
                    connector: ScriptedConnector(openerA)),
                InitialSlotSpec(
                    token: allocator.allocate(hostId: "hB", endpointId: "epB"), hostId: "hB", endpointId: "epB",
                    connector: ScriptedConnector(openerB)),
            ])

        await multi.start()
        var updates = multi.updates.makeAsyncIterator()
        #expect(await updates.next() == .state(.open))

        socketA.deliver(hostsFrame([(id: "hA", name: "Mac A")]))
        _ = await updates.next()

        // Saturate MultiRelay's bounded output buffer so A's collector suspends on sendData
        // while holding/waiting on hostPublishMutex.
        for i in 0..<(MultiRelay.updateCapacity + 2) {
            socketA.deliver(textEvent(host: "hA", threadId: "sat-\(i)", label: "sat"))
        }
        try #require(await eventually { multi.bufferedUpdateCount == MultiRelay.updateCapacity })

        // Queue a new hosts frame on A AND B's first hosts announcement while backpressured,
        // then remove A (cancelling A's collector while it waits on the mutex/sendData).
        socketA.deliver(hostsFrame([(id: "hA", name: "Mac A 2")]))
        socketB.deliver(hostsFrame([(id: "hB", name: "Mac B")]))
        let removing = Task { await multi.removePairing(hostId: "hA") }

        var lastHosts: [HostInfo] = []
        var sawBOnly = false
        while !sawBOnly, let u = await updates.next() {
            if case .hosts(let list) = u {
                lastHosts = list
                if list.map(\.id) == ["hB"] { sawBOnly = true }
            }
        }
        await removing.value
        #expect(lastHosts.map(\.id) == ["hB"], "cancelling A's collector under backpressure must never suppress B's host announcement")
        await multi.close()
    }

    @Test func slotRetryingStaysSetAcrossBackgroundRetryAndClearsOnOpenOrReconnect() async throws {
        let clock = ManualClock()
        let attempts = OSAllocatedBox(0)
        let secondDialEntered = AsyncGate()
        let releaseSecondDial = AsyncGate()
        let thirdDialEntered = AsyncGate()
        let releaseThirdDial = AsyncGate()
        let liveSocket = ScriptedSocket()
        let connector = GatedRetryingConnector {
            let n: Int = {
                var current = 0
                attempts.mutate {
                    $0 += 1
                    current = $0
                }
                return current
            }()
            switch n {
            case 1:
                throw RelayError.connectTimedOut(seconds: 1)
            case 2:
                secondDialEntered.open()
                await releaseSecondDial.wait()
                throw RelayError.connectTimedOut(seconds: 1)
            default:
                thirdDialEntered.open()
                await releaseThirdDial.wait()
                return liveSocket
            }
        }
        let allocator = SlotTokenAllocator()
        let multi = MultiRelay(
            timing: fastTiming,
            sleep: { try await clock.sleep(for: $0) },
            clock: { clock.instant },
            allocator: allocator,
            initialSlots: [
                InitialSlotSpec(
                    token: allocator.allocate(hostId: "hA", endpointId: "epA"),
                    hostId: "hA", endpointId: "epA", connector: connector)
            ])
        var statuses = multi.statusUpdates.makeAsyncIterator()
        func waitStatus(_ match: (PairingConnectionStatus) -> Bool) async throws -> PairingConnectionStatus {
            while let next = await statuses.next() {
                if let status = next.slotStates["hA"], match(status) { return status }
            }
            throw RelayError.closed
        }
        defer {
            releaseSecondDial.open()
            releaseThirdDial.open()
        }

        await multi.start()
        // 1st dial fails -> .offline with retrying == true while backoff waits on `clock`.
        let failed = try await waitStatus {
            if case .offline = $0.state { return true }
            return false
        }
        #expect(failed.retrying == true)

        // Automatic backoff retry enters .connecting while keeping retrying == true so
        // SyncBanner never oscillates back to a spinner.
        try #require(await eventually { clock.sleeping.contains { $0 <= fastTiming.maxBackoff } })
        clock.advance(by: fastTiming.maxBackoff)
        await secondDialEntered.wait()
        let retryingConnect = try await waitStatus { $0.state == .connecting }
        #expect(retryingConnect.retrying == true)

        // Explicit reconnectHost clears retrying immediately while the dial is still connecting.
        await multi.reconnectHost("hA")
        let cleared = try #require(await statuses.next()?.slotStates["hA"])
        #expect(cleared.state == .connecting)
        #expect(cleared.retrying == false)

        // Let dial 2 fail, advance backoff to dial 3, and open cleanly -> state == .open, retrying == false.
        releaseSecondDial.open()
        _ = try await waitStatus {
            if case .offline = $0.state { return $0.retrying }
            return false
        }
        try #require(await eventually { clock.sleeping.contains { $0 <= fastTiming.maxBackoff } })
        clock.advance(by: fastTiming.maxBackoff)
        await thirdDialEntered.wait()
        releaseThirdDial.open()
        let opened = try await waitStatus { $0.state == .open }
        #expect(opened.retrying == false)

        await multi.close()
    }
}

private final class GatedRetryingConnector: RiverPilotConnector, @unchecked Sendable {
    let liveness: Liveness = .transport
    private let onConnect: @Sendable () async throws -> any RiverPilotConnection

    init(_ onConnect: @escaping @Sendable () async throws -> any RiverPilotConnection) {
        self.onConnect = onConnect
    }

    func connect() async throws -> any RiverPilotConnection {
        try await onConnect()
    }
}

/// Test double whose `shutdown()` discards queued inbox events (matching Rust `Session::shutdown`)
/// while `seal()` drains accepted events before ending `recv()` (matching Rust `Session::seal`).
private final class SealAwareIrohSession: IrohSession, @unchecked Sendable {
    private let lock = NSLock()
    private var queue: [IrohSessionEvent] = []
    private var waiter: CheckedContinuation<IrohSessionEvent, any Error>?
    private var sealed = false
    private var shutDown = false
    private var sealedBeforeShutdown = false

    var wasSealedBeforeShutdown: Bool { lock.withLock { sealedBeforeShutdown } }
    var hasEnded: Bool { lock.withLock { sealed || shutDown } }

    func enqueue(_ value: JSONValue) {
        let text = String(decoding: try! JSONCoding.encoder.encode(value), as: UTF8.self)
        let event = IrohSessionEvent.frame(text)
        let waiting: CheckedContinuation<IrohSessionEvent, any Error>? = lock.withLock {
            if sealed || shutDown { return nil }
            if let w = waiter {
                waiter = nil
                return w
            }
            queue.append(event)
            return nil
        }
        waiting?.resume(returning: event)
    }

    func recv() async throws -> IrohSessionEvent {
        try await withCheckedThrowingContinuation { continuation in
            let outcome: Result<IrohSessionEvent, any Error>? = lock.withLock {
                if shutDown { return .failure(PhoneCoreError.cancelled) }
                if !queue.isEmpty { return .success(queue.removeFirst()) }
                if sealed { return .failure(PhoneCoreError.cancelled) }
                waiter = continuation
                return nil
            }
            if let outcome { continuation.resume(with: outcome) }
        }
    }

    func send(_ text: String) async throws {}
    func ping() async throws {}
    var path: IrohPath { IrohPath(kind: .direct, remote: "127.0.0.1:7842") }

    func seal() {
        let waiting: CheckedContinuation<IrohSessionEvent, any Error>? = lock.withLock {
            if !shutDown { sealedBeforeShutdown = true }
            sealed = true
            guard queue.isEmpty, let w = waiter else { return nil }
            waiter = nil
            return w
        }
        waiting?.resume(throwing: PhoneCoreError.cancelled)
    }

    func shutdown() {
        let waiting: CheckedContinuation<IrohSessionEvent, any Error>? = lock.withLock {
            shutDown = true
            queue.removeAll()
            defer { waiter = nil }
            return waiter
        }
        waiting?.resume(throwing: PhoneCoreError.cancelled)
    }
}

private final class OSAllocatedBox<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var storage: T

    init(_ value: T) { self.storage = value }

    var value: T {
        get { lock.withLock { storage } }
        set { lock.withLock { storage = newValue } }
    }

    func mutate(_ edit: (inout T) -> Void) {
        lock.withLock { edit(&storage) }
    }
}

private final class AsyncGate: @unchecked Sendable {
    private let lock = NSLock()
    private var opened = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    func wait() async {
        let alreadyOpen = lock.withLock { opened }
        if alreadyOpen { return }
        await withCheckedContinuation { continuation in
            let resumeNow = lock.withLock {
                if opened { return true }
                waiters.append(continuation)
                return false
            }
            if resumeNow { continuation.resume() }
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
