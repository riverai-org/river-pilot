import Foundation
@testable import RiverPilotKit
import Testing

@testable import RiverPilot

private let syncEpVm = "f82ffe93d0477008ac738d8fdac4772e96a30f34521aa5ad8bcfb200a099a772"
private let syncDaemonVm = IrohDaemonAddress(
    endpointId: syncEpVm, relays: [], lookup: .none, addrs: ["192.0.2.40:7842"])
private let syncDeviceInfo = PhoneDeviceInfo(
    platform: "ios", model: "iPhone 17 Pro", os: "iOS 27.1", appVersion: "1.4 (812)")

nonisolated private final class LockedBox<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var storage: T
    init(_ initial: T) { storage = initial }
    var value: T {
        get { lock.withLock { storage } }
        set { lock.withLock { storage = newValue } }
    }
}

nonisolated private final class SyncEndpointBox: @unchecked Sendable {
    private let lock = NSLock()
    private var clients: [FakeClient] = []
    private var nextByte: UInt8 = 0x50

    func nextSecret() -> Data {
        lock.withLock {
            defer { nextByte &+= 1 }
            return Data(repeating: nextByte, count: 32)
        }
    }

    func makeClient() -> FakeClient {
        let client = FakeClient()
        lock.withLock { clients.append(client) }
        return client
    }

    var count: Int { lock.withLock { clients.count } }
    func client(_ index: Int) -> FakeClient? {
        lock.withLock { clients.indices.contains(index) ? clients[index] : nil }
    }
}

@MainActor
private func waitUntil(_ timeout: Duration = .seconds(5), _ condition: () -> Bool) async -> Bool {
    let deadline = ContinuousClock.now + timeout
    while ContinuousClock.now < deadline {
        if condition() { return true }
        try? await Task.sleep(for: .milliseconds(5))
    }
    return condition()
}

private func encodeHostsFrame(_ pairs: [(id: String, name: String)]) -> String {
    let frame: JSONValue = [
        "type": "hosts",
        "hosts": .array(
            pairs.map { ["id": .string($0.id), "name": .string($0.name), "protocol": 1, "version": "1.0"] }
        ),
    ]
    return String(decoding: try! JSONCoding.encoder.encode(frame), as: UTF8.self)
}

@MainActor
@Suite(.timeLimit(.minutes(1)))
struct SyncUiTests {
    private let vmId = "b38929d5-fe84-478d-b119-971680a759c5"

    private func tempDir(_ label: String) throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("rp-sync-ui-\(label)-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    @Test func hostButtonStaysSyncingPastEightSecondsWhileOpenAndActivelySyncing() async throws {
        let endpoints = SyncEndpointBox()
        let cache = try tempDir("syncing")
        defer { try? FileManager.default.removeItem(at: cache) }
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: syncDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: syncDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.syncui.syncing.\(UUID().uuidString)")!,
            cacheDirectory: cache)
        model.start()

        #expect(await waitUntil { endpoints.count >= 1 })
        var dials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        let session = FakeSession()
        defer { session.shutdown() }
        // Hold snapshot RPC open indefinitely to simulate a >8s initial sync.
        session.responder = { _ in nil }
        dial.give(
            .welcomed(
                session: session,
                welcome: IrohWelcome(
                    device: "dev-vm", hostId: vmId, hostName: "Build VM", relays: [], lookup: .none,
                    addrs: syncDaemonVm.addrs, wss: nil)))
        session.deliver(.frame(encodeHostsFrame([(id: vmId, name: "Build VM")])))

        #expect(await waitUntil {
            model.store.connectionState(for: self.vmId) == .open
                && model.store.host(self.vmId)?.online == true
                && model.store.isSyncing(host: self.vmId)
        })

        let button = HostButton(model: model)
        #expect(button.available == true, "open and actively syncing must not flip to Offline after 8s")
        #expect(button.isSyncing == true)
        #expect(button.isConnected == false)

        var notice = ConnectionNotice()
        let t0 = Date(timeIntervalSince1970: 1_000)
        notice.update(available: button.available, at: t0)
        #expect(!notice.isVisible(at: t0.addingTimeInterval(15)))

        let vmHost = try #require(model.store.host(vmId))
        let empty = ThreadListEmptyState.resolve(
            host: vmHost, store: model.store, pairingStatuses: model.pairingStatuses, hasPairings: true)
        #expect(empty == .syncing)
        // P3 #7: when empty state already displays Syncing, SyncBanner must be suppressed.
        #expect(!SyncBanner.shouldShow(hasRows: false, emptyState: empty))
    }

    @Test func hostButtonStillShowsOfflinePastEightSecondsWhenUnreachableNonOpenOrErrored() async throws {
        let cache1 = try tempDir("offline1")
        let cache2 = try tempDir("offline2")
        defer {
            try? FileManager.default.removeItem(at: cache1)
            try? FileManager.default.removeItem(at: cache2)
        }
        let t0 = Date(timeIntervalSince1970: 2_000)

        // Case 1: Disconnected / !online host.
        let disconnected = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: syncDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            device: syncDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.syncui.offline1.\(UUID().uuidString)")!,
            cacheDirectory: cache1)
        let disconnectedButton = HostButton(model: disconnected)
        #expect(disconnectedButton.available == false)
        var notice = ConnectionNotice()
        notice.update(available: disconnectedButton.available, at: t0)
        #expect(notice.isVisible(at: t0.addingTimeInterval(9)))

        // Case 2: Non-open connection (store starts in .connecting) is never reachable.
        let nonOpenStore = ThreadStore(relay: MultiRelay())
        let fakeOnline = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: t0, snapshot: Snapshot(),
            warps: [], questionBatches: false, error: nil, syncGeneration: 1)
        #expect(!HostButton.isHostReachable(fakeOnline, store: nonOpenStore))

        // Case 3: Open connection whose snapshot call errors flips to Offline after 8s.
        let endpoints = SyncEndpointBox()
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let errored = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: syncDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: syncDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.syncui.offline2.\(UUID().uuidString)")!,
            cacheDirectory: cache2)
        errored.start()

        #expect(await waitUntil { endpoints.count >= 1 })
        var dials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        let session = FakeSession()
        defer { session.shutdown() }
        session.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            return ["type": "error", "host": host, "id": id, "error": "snapshot failed"]
        }
        dial.give(
            .welcomed(
                session: session,
                welcome: IrohWelcome(
                    device: "dev-vm", hostId: vmId, hostName: "Build VM", relays: [], lookup: .none,
                    addrs: syncDaemonVm.addrs, wss: nil)))
        session.deliver(.frame(encodeHostsFrame([(id: vmId, name: "Build VM")])))

        #expect(await waitUntil { errored.store.host(self.vmId)?.error != nil })
        let erroredButton = HostButton(model: errored)
        #expect(erroredButton.available == false)
        var errNotice = ConnectionNotice()
        errNotice.update(available: erroredButton.available, at: t0)
        #expect(errNotice.isVisible(at: t0.addingTimeInterval(9)))
    }

    @Test func emptyStateNeverClaimsNoThreadsWithoutSyncedSnapshotAndSuppressesDuplicateBanner() throws {
        let store = ThreadStore(relay: MultiRelay())
        let connectingStatuses: [String: PairingConnectionStatus] = [
            vmId: PairingConnectionStatus(state: .connecting, lastFailure: nil, suspended: false),
        ]
        let offlineStatuses: [String: PairingConnectionStatus] = [
            vmId: PairingConnectionStatus(state: .offline("unreachable"), lastFailure: nil, suspended: false),
        ]
        let openStatuses: [String: PairingConnectionStatus] = [
            vmId: PairingConnectionStatus(state: .open, lastFailure: nil, suspended: false),
        ]

        // Cold launch with host == nil never shows .empty while connecting or offline.
        #expect(
            ThreadListEmptyState.resolve(
                host: nil, store: store, pairingStatuses: connectingStatuses,
                fallbackHostId: vmId, hasPairings: true) == .connecting)
        #expect(
            ThreadListEmptyState.resolve(
                host: nil, store: store, pairingStatuses: offlineStatuses,
                fallbackHostId: vmId, hasPairings: true) == .offline(retryHostId: vmId))

        let noSnapshotHost = HostState(
            id: vmId, name: "Build VM", online: false, lastSeen: .distantPast, snapshot: nil,
            warps: [], questionBatches: false, error: nil, syncGeneration: 0)
        #expect(
            ThreadListEmptyState.resolve(
                host: noSnapshotHost, store: store, pairingStatuses: connectingStatuses, hasPairings: true)
                == .connecting)
        #expect(
            ThreadListEmptyState.resolve(
                host: noSnapshotHost, store: store, pairingStatuses: offlineStatuses, hasPairings: true)
                == .offline(retryHostId: vmId))

        let syncingHost = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: .distantPast, snapshot: nil,
            warps: [], questionBatches: false, error: nil, syncGeneration: 0)
        #expect(
            ThreadListEmptyState.resolve(
                host: syncingHost, store: store, pairingStatuses: openStatuses, hasPairings: true)
                == .syncing)

        let erroredHost = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: .distantPast, snapshot: nil,
            warps: [], questionBatches: false, error: "snapshot failed", syncGeneration: 0)
        #expect(
            ThreadListEmptyState.resolve(
                host: erroredHost, store: store, pairingStatuses: openStatuses, hasPairings: true)
                == .unavailable(retryHostId: vmId))

        let syncedEmptyHost = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: Date(), snapshot: Snapshot(),
            warps: [], questionBatches: false, error: nil, syncGeneration: 1)
        #expect(
            ThreadListEmptyState.resolve(
                host: syncedEmptyHost, store: store, pairingStatuses: openStatuses, hasPairings: true)
                == .empty)

        // P3 #7: banner is suppressed when empty state already renders Syncing/Connecting/Offline/Unavailable,
        // and shown when cached rows exist or when snapshot is synced empty.
        #expect(!SyncBanner.shouldShow(hasRows: false, emptyState: .syncing))
        #expect(!SyncBanner.shouldShow(hasRows: false, emptyState: .connecting))
        #expect(!SyncBanner.shouldShow(hasRows: false, emptyState: .unavailable(retryHostId: vmId)))
        #expect(!SyncBanner.shouldShow(hasRows: false, emptyState: .offline(retryHostId: vmId)))
        #expect(SyncBanner.shouldShow(hasRows: false, emptyState: .empty))
        #expect(SyncBanner.shouldShow(hasRows: true, emptyState: .syncing))
        #expect(SyncBanner.shouldShow(hasRows: true, emptyState: .connecting))
    }

    @Test func cachedThreadsStayVisibleWithBusySyncBannerWhileLiveSnapshotInFlight() async throws {
        let cache = try tempDir("cached-sync")
        defer { try? FileManager.default.removeItem(at: cache) }

        let cachedRow = SidebarThread(
            thread: RiverPilotThread(id: "t-cached", title: "Cached VM task", position: 0),
            host: vmId)
        let savedHost = HostState(
            id: vmId, name: "Build VM", online: false, lastSeen: Date(timeIntervalSince1970: 100),
            snapshot: Snapshot(
                warps: [], capabilities: Capabilities(sidebarOrder: true, sync: true, turns: true),
                sidebarThreads: [cachedRow]),
            warps: [], questionBatches: false, error: nil, syncGeneration: 0)
        SavedSidebar.save(savedHost, in: cache, at: Date(timeIntervalSince1970: 100))
        await SavedSidebar.drain()

        let endpoints = SyncEndpointBox()
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: syncDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: syncDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.syncui.cached.\(UUID().uuidString)")!,
            cacheDirectory: cache)

        // Cached thread is immediately available before the network connects.
        #expect(model.store.host(vmId)?.thread("t-cached")?.title == "Cached VM task")
        model.start()

        #expect(await waitUntil { endpoints.count >= 1 })
        var dials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        let session = FakeSession()
        defer { session.shutdown() }
        let snapshotCallId = LockedBox<JSONValue?>(nil)
        session.responder = { frame in
            if frame["type"]?.stringValue == "call", frame["call"]?.stringValue == "snapshot" {
                snapshotCallId.value = frame["id"]
            }
            return nil
        }
        dial.give(
            .welcomed(
                session: session,
                welcome: IrohWelcome(
                    device: "dev-vm", hostId: vmId, hostName: "Build VM", relays: [], lookup: .none,
                    addrs: syncDaemonVm.addrs, wss: nil)))
        session.deliver(.frame(encodeHostsFrame([(id: vmId, name: "Build VM")])))

        #expect(await waitUntil {
            model.store.isSyncing(host: self.vmId) && snapshotCallId.value != nil
        })

        // Cached thread remains visible while live snapshot is in flight, and SyncBanner is shown & busy.
        let syncingHost = try #require(model.store.host(vmId))
        #expect(syncingHost.thread("t-cached")?.title == "Cached VM task")
        let sections = ThreadGrouping.byWarp(hosts: model.store.hosts, orderingHost: vmId, placement: .active)
        #expect(!sections.isEmpty)
        let banner = SyncBanner(store: model.store, host: syncingHost, pairingStatuses: model.pairingStatuses)
        #expect(SyncBanner.shouldShow(hasRows: !sections.isEmpty, emptyState: .syncing))
        #expect(banner.isBusy == true)
        #expect(banner.syncLabel == "Syncing…")
        #expect(HostButton(model: model).isSyncing == true)

        // Once the snapshot completes, banner clears to "Up to date" and HostButton becomes Connected.
        let reply: JSONValue = [
            "type": "result",
            "host": .string(vmId),
            "id": try #require(snapshotCallId.value),
            "result": ["threads": [], "items": [], "queued": [], "alerts": [:]],
        ]
        session.deliver(.frame(String(decoding: try JSONCoding.encoder.encode(reply), as: UTF8.self)))
        #expect(await waitUntil {
            !model.store.isSyncing(host: self.vmId) && model.store.host(self.vmId)?.syncGeneration == 1
        })
        let syncedHost = try #require(model.store.host(vmId))
        let settledBanner = SyncBanner(store: model.store, host: syncedHost, pairingStatuses: model.pairingStatuses)
        #expect(settledBanner.isBusy == false)
        #expect(settledBanner.syncLabel == "Up to date")
        #expect(HostButton(model: model).isConnected == true)
    }

    @Test func offlineDirectPairingWithOpenProxyRouteResolvesSyncingNotOffline() async throws {
        // Computer A (vmId) has an offline direct pairing while Computer B (macId)
        // proxies A so MultiRelay keeps hostConnections[vmId] == .open.
        let macId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
        let macEp = "a8200f04e1588119bd849e9aebd5883fa7b41a45632bb6be9cdac311b100b882"
        let macDaemon = IrohDaemonAddress(
            endpointId: macEp, relays: [], lookup: .none, addrs: ["192.0.2.12:7842"])
        let vmPairing = DirectPairing(iroh: syncDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm")
        let macPairing = DirectPairing(iroh: macDaemon, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac")

        let endpoints = SyncEndpointBox()
        let cache = try tempDir("proxy-sync")
        defer { try? FileManager.default.removeItem(at: cache) }
        let suiteName = "ai.river.pilot.syncui.proxy.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([vmPairing, macPairing]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: syncDeviceInfo,
            defaults: defaults,
            cacheDirectory: cache)
        model.start()

        #expect(await waitUntil { endpoints.count >= 2 })
        var macDials = try #require(endpoints.client(1)).dials.makeAsyncIterator()
        let macDial = try #require(await macDials.next())

        // Direct dial to VM stays down/offline, while Mac connects and advertises both Mac and VM (proxy).
        let macSession = FakeSession()
        defer { macSession.shutdown() }
        macSession.responder = { _ in nil } // Hold VM snapshot in flight
        macDial.give(
            .welcomed(
                session: macSession,
                welcome: IrohWelcome(
                    device: "dev-mac", hostId: macId, hostName: "Studio Mac", relays: [], lookup: .none,
                    addrs: macDaemon.addrs, wss: nil)))
        macSession.deliver(.frame(encodeHostsFrame([
            (id: macId, name: "Studio Mac"),
            (id: vmId, name: "Build VM"),
        ])))

        #expect(await waitUntil {
            model.store.hostConnections[self.vmId] == .open
                && model.store.isSyncing(host: self.vmId)
        })

        let vmHost = try #require(model.store.host(vmId))
        let offlineDirect: [String: PairingConnectionStatus] = [
            vmId: PairingConnectionStatus(state: .offline("Direct unreachable"), lastFailure: nil, suspended: false),
        ]
        #expect(HostButton.isHostReachable(vmHost, store: model.store))
        #expect(
            ThreadListEmptyState.resolve(
                host: vmHost,
                store: model.store,
                pairingStatuses: offlineDirect,
                fallbackHostId: vmId,
                hasPairings: true) == .syncing)
        let banner = SyncBanner(store: model.store, host: vmHost, pairingStatuses: offlineDirect)
        #expect(banner.isBusy == true)
        #expect(banner.syncLabel == "Syncing…")
    }
}
