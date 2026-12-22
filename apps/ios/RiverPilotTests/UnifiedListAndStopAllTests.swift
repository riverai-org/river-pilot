import Foundation
@testable import RiverPilotKit
import Testing

@testable import RiverPilot

private let uEpMac = "e11ffe93d0477008ac738d8fdac4772e96a30f34521aa5ad8bcfb200a099a771"
private let uEpVm = "f22ffe93d0477008ac738d8fdac4772e96a30f34521aa5ad8bcfb200a099a772"
private let uDaemonMac = IrohDaemonAddress(endpointId: uEpMac, relays: [], lookup: .none, addrs: ["192.0.2.50:7842"])
private let uDaemonVm = IrohDaemonAddress(endpointId: uEpVm, relays: [], lookup: .none, addrs: ["192.0.2.51:7842"])
private let uDeviceInfo = PhoneDeviceInfo(platform: "ios", model: "iPhone 17 Pro", os: "iOS 27.1", appVersion: "1.4 (812)")

nonisolated private final class UnifiedEndpoints: @unchecked Sendable {
    private let lock = NSLock()
    private var clients: [FakeClient] = []
    private var nextByte: UInt8 = 0x70

    func nextSecret() -> Data {
        lock.withLock { defer { nextByte &+= 1 }; return Data(repeating: nextByte, count: 32) }
    }
    func makeClient() -> FakeClient {
        let c = FakeClient()
        lock.withLock { clients.append(c) }
        return c
    }
    var count: Int { lock.withLock { clients.count } }
    func client(_ i: Int) -> FakeClient? { lock.withLock { clients.indices.contains(i) ? clients[i] : nil } }
}

nonisolated private final class ActionLog: @unchecked Sendable {
    private let lock = NSLock()
    private var entries: [(host: String, action: String)] = []
    func record(_ host: String, _ action: String) { lock.withLock { entries.append((host, action)) } }
    var all: [(host: String, action: String)] { lock.withLock { entries } }
}

nonisolated private final class SnapshotBox: @unchecked Sendable {
    private let lock = NSLock()
    private var current: JSONValue
    init(_ initial: JSONValue) { self.current = initial }
    func get() -> JSONValue { lock.withLock { current } }
    func set(_ next: JSONValue) { lock.withLock { current = next } }
}

@MainActor
private func waitFor(_ timeout: Duration = .seconds(5), _ condition: () -> Bool) async -> Bool {
    let deadline = ContinuousClock.now + timeout
    while ContinuousClock.now < deadline {
        if condition() { return true }
        try? await Task.sleep(for: .milliseconds(5))
    }
    return condition()
}

private func hostsFrame(_ pairs: [(id: String, name: String)]) -> String {
    let frame: JSONValue = [
        "type": "hosts",
        "hosts": .array(pairs.map { ["id": .string($0.id), "name": .string($0.name), "protocol": 1, "version": "1.0"] }),
    ]
    return String(decoding: try! JSONCoding.encoder.encode(frame), as: UTF8.self)
}

private func jsonFrame(_ frame: JSONValue) -> String {
    String(decoding: try! JSONCoding.encoder.encode(frame), as: UTF8.self)
}

@MainActor
@Suite(.timeLimit(.minutes(1)))
struct UnifiedListAndStopAllTests {
    private let macId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
    private let vmId = "b38929d5-fe84-478d-b119-971680a759c5"

    private func tempDir(_ label: String) throws -> URL {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("rp-unified-\(label)-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    @Test func twoPairedComputersDefaultToAllComputersAndScopeStopAllAndResume() async throws {
        let endpoints = UnifiedEndpoints()
        let log = ActionLog()
        let cache = try tempDir("two-hosts")
        defer { try? FileManager.default.removeItem(at: cache) }
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: uDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
                DirectPairing(iroh: uDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: uDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.unified.two.\(UUID().uuidString)")!,
            cacheDirectory: cache)

        // Default unified mode on fresh multi-computer launch.
        #expect(model.isUnifiedSidebar)
        #expect(model.isShowingAllComputers)
        let initialButton = HostButton(model: model)
        #expect(initialButton.displayName == "All computers")
        #expect(initialButton.selectedId == nil)

        model.start()
        #expect(await waitFor { endpoints.count >= 2 })
        var macDials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        var vmDials = try #require(endpoints.client(1)).dials.makeAsyncIterator()
        let macDial = try #require(await macDials.next())
        let vmDial = try #require(await vmDials.next())

        let macSession = FakeSession()
        let vmSession = FakeSession()
        defer { macSession.shutdown(); vmSession.shutdown() }
        let capturedMac = macId
        let capturedVm = vmId
        macSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": host, "id": id, "result": [
                    "threads": [["id": "t-mac", "title": "Mac work", "cwd": "/m", "model": "m", "placement": "active", "position": 0, "status": "running", "unread": false]],
                    "items": [], "queued": [], "alerts": [:],
                ]]
            }
            if frame["call"]?.stringValue == "act",
                let action = frame["args"]?["action"]?["action"]?.stringValue
            {
                log.record(capturedMac, action)
                if action == "stop_all" { return ["type": "result", "host": host, "id": id, "result": ["stopped": 1, "paused": 0, "failures": []]] }
                if action == "resume_all" { return ["type": "result", "host": host, "id": id, "result": ["resumed": 1, "failures": []]] }
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        vmSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": host, "id": id, "result": [
                    "threads": [["id": "t-vm", "title": "VM work", "cwd": "/v", "model": "m", "placement": "active", "position": 0, "status": "running", "unread": false]],
                    "items": [], "queued": [], "alerts": [:],
                ]]
            }
            if frame["call"]?.stringValue == "act",
                let action = frame["args"]?["action"]?["action"]?.stringValue
            {
                log.record(capturedVm, action)
                if action == "stop_all" { return ["type": "error", "host": host, "id": id, "error": "vm busy"] }
                if action == "resume_all" { return ["type": "result", "host": host, "id": id, "result": ["resumed": 2, "failures": []]] }
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        macDial.give(.welcomed(session: macSession, welcome: IrohWelcome(device: "dev-mac", hostId: macId, hostName: "Studio Mac", relays: [], lookup: .none, addrs: uDaemonMac.addrs, wss: nil)))
        vmDial.give(.welcomed(session: vmSession, welcome: IrohWelcome(device: "dev-vm", hostId: vmId, hostName: "Build VM", relays: [], lookup: .none, addrs: uDaemonVm.addrs, wss: nil)))
        macSession.deliver(.frame(hostsFrame([(id: macId, name: "Studio Mac")])))
        vmSession.deliver(.frame(hostsFrame([(id: vmId, name: "Build VM")])))

        #expect(await waitFor { model.store.host(self.macId)?.syncGeneration == 1 && model.store.host(self.vmId)?.syncGeneration == 1 })
        let connectedButton = HostButton(model: model)
        #expect(connectedButton.isConnected)
        #expect(connectedButton.displayName == "All computers")

        // Deterministic default host in unified mode matches unifiedOrderingHost.
        #expect(model.selectedHost?.id == model.unifiedOrderingHost)

        // Scoped Stop All / Resume requires choosing scope when >1 computer is online in unified mode.
        let scope = ThreadListStopAllScope.resolve(model: model)
        guard case .choose(let onlineHosts) = scope else {
            Issue.record("expected .choose, got \(scope)")
            return
        }
        #expect(onlineHosts.map(\.id) == [macId, vmId])

        // Unlinked pair: stopping only Mac leaves unlinked VM untouched.
        let macOnly = try #require(onlineHosts.first { $0.id == macId })
        let vmOnly = try #require(onlineHosts.first { $0.id == vmId })
        let singleMsg = await ThreadListStopAllScope.execute(isStop: true, targets: [macOnly], store: model.store)
        #expect(singleMsg.contains("Stopped 1 thread."))
        #expect(log.all.filter { $0.host == vmId }.isEmpty)

        // Single-host failure uses hostFailureReason (never leaks raw host UUID).
        let singleErr = await ThreadListStopAllScope.execute(isStop: true, targets: [vmOnly], store: model.store)
        #expect(singleErr == "Build VM did not confirm it: vm busy")
        #expect(!singleErr.contains(vmId))

        // Unlinked "All computers" hits both hosts, aggregates partial failure cleanly, and never pollutes store.error.
        let allStopMsg = await ThreadListStopAllScope.execute(isStop: true, targets: onlineHosts, store: model.store)
        #expect(allStopMsg.contains("Stopped 1 thread."))
        #expect(allStopMsg.contains("1 computer error: Build VM: vm busy."))
        #expect(!allStopMsg.contains(vmId))
        #expect(model.store.error == nil)

        // Resuming All computers aggregates resumed count across both unlinked hosts.
        let allResumeMsg = await ThreadListStopAllScope.execute(isStop: false, targets: onlineHosts, store: model.store)
        #expect(allResumeMsg == "Resumed 3 threads.")

        // (A) Symmetric broken link: Mac reports VM unreachable AND VM reports Mac unreachable
        // (by both UUID and name), while phone reaches both sequentially -> calls [Mac, VM],
        // totals stopped=3, and reports every route's failures honestly with sanitized host names (zero raw UUIDs).
        let linkedMac = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(),
            snapshot: Snapshot(
                threads: macOnly.snapshot?.threads ?? [],
                sidebarThreads: [
                    SidebarThread(thread: RiverPilotThread(id: "t-mac", title: "Mac work", status: .running), host: macId),
                    SidebarThread(thread: RiverPilotThread(id: "t-vm", title: "VM work", status: .running), host: vmId, hostName: "Build VM"),
                ]),
            warps: [], questionBatches: false, error: nil, syncGeneration: 1)
        macSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "act", let action = frame["args"]?["action"]?["action"]?.stringValue {
                log.record(capturedMac, action)
                return ["type": "result", "host": host, "id": id, "result": [
                    "stopped": 1, "paused": 0, "failures": [.string("\(capturedVm): not linked; its threads were not reached")],
                ]]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        vmSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "act", let action = frame["args"]?["action"]?["action"]?.stringValue {
                log.record(capturedVm, action)
                return ["type": "result", "host": host, "id": id, "result": [
                    "stopped": 2, "paused": 0,
                    "failures": [
                        .string("\(capturedMac): not linked; its threads were not reached"),
                        .string("Studio Mac: [link] Studio Mac is offline"),
                    ],
                ]]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        let beforeFallback = log.all.count
        let fallbackMsg = await ThreadListStopAllScope.execute(isStop: true, targets: [vmOnly, linkedMac], store: model.store)
        #expect(Array(log.all.dropFirst(beforeFallback)).map(\.host) == [macId, vmId])
        #expect(
            fallbackMsg
                == "Stopped 3 threads. Resume stopped threads brings them back. 3 computer errors: Build VM: not linked; its threads were not reached; Studio Mac: not linked; its threads were not reached; Studio Mac: [link] Studio Mac is offline.")
        #expect(!fallbackMsg.contains(macId) && !fallbackMsg.contains(vmId))

        // (A2) Same-named hosts: two "Work Laptop" routes where Route 1 succeeds with a daemon
        // failure for "Work Laptop" and Route 2 fails transport -> both failures are preserved honestly.
        macSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "act", let action = frame["args"]?["action"]?["action"]?.stringValue {
                log.record(capturedMac, action)
                return ["type": "result", "host": host, "id": id, "result": [
                    "stopped": 1, "paused": 0, "failures": [.string("Work Laptop: peer offline")],
                ]]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        vmSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "act", let action = frame["args"]?["action"]?["action"]?.stringValue {
                log.record(capturedVm, action)
                return ["type": "error", "host": host, "id": id, "error": "timed out"]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        var laptop1 = macOnly; laptop1.name = "Work Laptop"
        var laptop2 = vmOnly; laptop2.name = "Work Laptop"
        let sameNameMsg = await ThreadListStopAllScope.execute(isStop: true, targets: [laptop1, laptop2], store: model.store)
        #expect(
            sameNameMsg
                == "Stopped 1 thread. Resume stopped threads brings them back. 2 computer errors: Work Laptop: peer offline; Work Laptop: timed out.")

        // (B) Hub already stopped VM (Mac returns stopped=2, failures=[]; VM Wave 2 sees 0 left) -> total is 2 (no double-count).
        macSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "act", let action = frame["args"]?["action"]?["action"]?.stringValue {
                log.record(capturedMac, action)
                return ["type": "result", "host": host, "id": id, "result": ["stopped": 2, "paused": 0, "failures": []]]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        vmSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "act", let action = frame["args"]?["action"]?["action"]?.stringValue {
                log.record(capturedVm, action)
                return ["type": "result", "host": host, "id": id, "result": ["stopped": 0, "paused": 0, "failures": []]]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        let beforeAlreadyStopped = log.all.count
        let alreadyStoppedMsg = await ThreadListStopAllScope.execute(isStop: true, targets: [vmOnly, linkedMac], store: model.store)
        #expect(Array(log.all.dropFirst(beforeAlreadyStopped)).map(\.host) == [macId, vmId])
        #expect(alreadyStoppedMsg == "Stopped 2 threads. Resume stopped threads brings them back.")

        // Filtering to a single computer narrows scope to .immediate([mac]) and header to "Studio Mac".
        model.chooseOrderingHost(macId)
        #expect(!model.isUnifiedSidebar)
        #expect(HostButton(model: model).displayName == "Studio Mac")
        #expect(ThreadListStopAllScope.resolve(model: model) == .immediate([macOnly]))

        // Filtering to an offline/missing host disables Stop All / Resume and returns empty sections (never falls through to unified).
        model.chooseOrderingHost("offline-host")
        #expect(ThreadListStopAllScope.resolve(model: model) == .disabled)
        #expect(ThreadGrouping.byWarp(hosts: model.store.hosts, orderingHost: model.orderingHost, placement: .active).isEmpty)
    }

    @Test func multiHostEmptyStateAndSyncBannerStayHonestWithProxyRoute() async throws {
        let endpoints = UnifiedEndpoints()
        let cache = try tempDir("proxy-multi")
        defer { try? FileManager.default.removeItem(at: cache) }
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: uDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
                DirectPairing(iroh: uDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: uDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.unified.proxy.\(UUID().uuidString)")!,
            cacheDirectory: cache)
        model.start()
        #expect(await waitFor { endpoints.count >= 2 })
        var macDials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        let macDial = try #require(await macDials.next())
        let macSession = FakeSession()
        defer { macSession.shutdown() }
        let capturedMac = macId
        // Mac delivers empty synced snapshot; proxied VM holds its snapshot in flight.
        macSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot", host.stringValue == capturedMac {
                return ["type": "result", "host": host, "id": id, "result": ["threads": [], "items": [], "queued": [], "alerts": [:]]]
            }
            return nil
        }
        macDial.give(.welcomed(session: macSession, welcome: IrohWelcome(device: "dev-mac", hostId: macId, hostName: "Studio Mac", relays: [], lookup: .none, addrs: uDaemonMac.addrs, wss: nil)))
        macSession.deliver(.frame(hostsFrame([(id: macId, name: "Studio Mac"), (id: vmId, name: "Build VM")])))

        #expect(await waitFor {
            model.store.isSynced(host: self.macId)
                && model.store.hostConnections[self.vmId] == .open
                && model.store.isSyncing(host: self.vmId)
        })

        let syncedMac = try #require(model.store.host(macId))
        let syncingVm = try #require(model.store.host(vmId))
        let offlineDirect: [String: PairingConnectionStatus] = [
            macId: PairingConnectionStatus(state: .open, lastFailure: nil, suspended: false),
            vmId: PairingConnectionStatus(state: .offline("Direct unreachable"), lastFailure: nil, suspended: false),
        ]

        // Mac is synced empty while VM is syncing via proxy: never returns .empty ("No threads"), suppresses duplicate banner.
        let syncingEmpty = ThreadListEmptyState.resolve(
            hosts: [syncedMac, syncingVm], store: model.store, pairingStatuses: offlineDirect, hasPairings: true)
        #expect(syncingEmpty == .syncing)
        #expect(!SyncBanner.shouldShow(hasRows: false, emptyState: syncingEmpty))

        // Over rows, SyncBanner prefers open proxy route (Syncing Build VM…) over offline direct pairing.
        let syncingBanner = SyncBanner(store: model.store, hosts: [syncedMac, syncingVm], pairingStatuses: offlineDirect)
        #expect(syncingBanner.isBusy)
        #expect(syncingBanner.syncLabel == "Syncing Build VM…")

        // When VM is truly offline (no open proxy route), SyncBanner names "Build VM offline", and connecting with snapshot==nil returns .connecting.
        let offlineVm = HostState(
            id: "offline-vm-id", name: "Build VM", online: false, lastSeen: .distantPast, snapshot: nil,
            warps: [], questionBatches: false, error: nil, syncGeneration: 0)
        let connectingStatuses: [String: PairingConnectionStatus] = [
            macId: PairingConnectionStatus(state: .open, lastFailure: nil, suspended: false),
            "offline-vm-id": PairingConnectionStatus(state: .connecting, lastFailure: nil, suspended: false),
        ]
        let connectingEmpty = ThreadListEmptyState.resolve(
            hosts: [syncedMac, offlineVm], store: model.store, pairingStatuses: connectingStatuses, hasPairings: true)
        #expect(connectingEmpty == .connecting)
        #expect(!SyncBanner.shouldShow(hasRows: false, emptyState: connectingEmpty))

        let trulyOfflineStatuses: [String: PairingConnectionStatus] = [
            macId: PairingConnectionStatus(state: .open, lastFailure: nil, suspended: false),
            "offline-vm-id": PairingConnectionStatus(state: .offline("down"), lastFailure: nil, suspended: false),
        ]
        let offlineBanner = SyncBanner(store: model.store, hosts: [syncedMac, offlineVm], pairingStatuses: trulyOfflineStatuses)
        #expect(!offlineBanner.isBusy)
        #expect(offlineBanner.syncLabel == "Build VM offline")
    }

    @Test func stalledRouteTimesOutAndNavigationDuringStopAllCompletesAndPreservesNotice() async throws {
        let endpoints = UnifiedEndpoints()
        let log = ActionLog()
        let cache = try tempDir("timeout-and-nav")
        defer { try? FileManager.default.removeItem(at: cache) }
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: uDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
                DirectPairing(iroh: uDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: uDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.unified.timeout.\(UUID().uuidString)")!,
            cacheDirectory: cache)

        model.start()
        #expect(await waitFor { endpoints.count >= 2 })
        var macDials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        var vmDials = try #require(endpoints.client(1)).dials.makeAsyncIterator()
        let macDial = try #require(await macDials.next())
        let vmDial = try #require(await vmDials.next())

        let macSession = FakeSession()
        let vmSession = FakeSession()
        defer { macSession.shutdown(); vmSession.shutdown() }
        let capturedMac = macId
        let capturedVm = vmId

        // (a) Real stalled RelayClient route on Studio Mac (never replies to stop_all) times out
        // promptly and still stops Build VM.
        macSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": host, "id": id, "result": [
                    "threads": [["id": "t-mac", "title": "Mac work", "cwd": "/m", "model": "m", "placement": "active", "position": 0, "status": "running", "unread": false]],
                    "items": [], "queued": [], "alerts": [:],
                ]]
            }
            if frame["call"]?.stringValue == "act", let action = frame["args"]?["action"]?["action"]?.stringValue {
                log.record(capturedMac, action)
                return nil // Stalled route: never replies!
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        vmSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": host, "id": id, "result": [
                    "threads": [["id": "t-vm", "title": "VM work", "cwd": "/v", "model": "m", "placement": "active", "position": 0, "status": "running", "unread": false]],
                    "items": [], "queued": [], "alerts": [:],
                ]]
            }
            if frame["call"]?.stringValue == "act", let action = frame["args"]?["action"]?["action"]?.stringValue {
                log.record(capturedVm, action)
                if action == "stop_all" { return ["type": "result", "host": host, "id": id, "result": ["stopped": 1, "paused": 0, "failures": []]] }
                if action == "resume_all" { return ["type": "result", "host": host, "id": id, "result": ["resumed": 1, "failures": []]] }
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        macDial.give(.welcomed(session: macSession, welcome: IrohWelcome(device: "dev-mac", hostId: macId, hostName: "Studio Mac", relays: [], lookup: .none, addrs: uDaemonMac.addrs, wss: nil)))
        vmDial.give(.welcomed(session: vmSession, welcome: IrohWelcome(device: "dev-vm", hostId: vmId, hostName: "Build VM", relays: [], lookup: .none, addrs: uDaemonVm.addrs, wss: nil)))
        macSession.deliver(.frame(hostsFrame([(id: macId, name: "Studio Mac")])))
        vmSession.deliver(.frame(hostsFrame([(id: vmId, name: "Build VM")])))
        #expect(await waitFor { model.store.host(self.macId)?.syncGeneration == 1 && model.store.host(self.vmId)?.syncGeneration == 1 })

        let macHost = try #require(model.store.host(macId))
        let vmHost = try #require(model.store.host(vmId))
        let (ok, res) = await model.store.stopAll(hosts: [macHost, vmHost], perHostTimeout: .milliseconds(50))
        #expect(ok == 1)
        #expect(res == StoppedAll(stopped: 1, paused: 0, failures: ["Studio Mac: timed out"]))

        // (b) Navigating away from ThreadListView while multi-host Stop All is in flight on
        // AppModel does NOT cancel the second computer and preserves stopAllNotice.
        let pendingReply = Shared<String?>(nil)
        macSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "act", let action = frame["args"]?["action"]?["action"]?.stringValue {
                log.record(capturedMac, action)
                let reply: JSONValue = ["type": "result", "host": host, "id": id, "result": ["stopped": 1, "paused": 0, "failures": []]]
                pendingReply.value = String(decoding: try! JSONCoding.encoder.encode(reply), as: UTF8.self)
                return nil // Hold reply until after navigation!
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }

        let beforeNav = log.all.count
        let task = model.runStopOrResumeAll(isStop: true, targets: [macHost, vmHost])
        #expect(task != nil)
        #expect(model.stopAllBusy)
        #expect(await waitFor { pendingReply.value != nil })

        // Navigate away from the sidebar (push a thread, open Settings, switch tab).
        model.push(.thread(ThreadKey(host: macId, thread: "t-mac")))
        model.showingSettings = true
        model.selectedTab = .search
        #expect(model.stopAllBusy)

        // Release first host's reply while away: second computer still stops and notice stays on AppModel.
        if let frame = pendingReply.exchange(nil) { macSession.deliver(.frame(frame)) }
        await task?.value
        #expect(!model.stopAllBusy)
        #expect(Array(log.all.dropFirst(beforeNav)).map(\.host) == [macId, vmId])
        #expect(model.stopAllNotice == "Stopped 2 threads. Resume stopped threads brings them back.")

        model.clearStopAllNotice()
        #expect(model.stopAllNotice == nil)
    }

    @Test func proxiedPeerStopAllShowsSingleComputerCopyOwnCountsAndTargetsPeerOnly() async throws {
        let remoteId = "c49a30e6-0f95-489e-c22a-082791b860d6"
        let endpoints = UnifiedEndpoints()
        let log = ActionLog()
        let cache = try tempDir("proxied-stop-all")
        defer { try? FileManager.default.removeItem(at: cache) }
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        // Only Studio Mac is directly paired; Build VM is reachable solely via Mac's hub proxy.
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: uDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: uDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.unified.proxied-stop.\(UUID().uuidString)")!,
            cacheDirectory: cache)

        model.start()
        #expect(await waitFor { endpoints.count >= 1 })
        var macDials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        let macDial = try #require(await macDials.next())
        let macSession = FakeSession()
        defer { macSession.shutdown() }
        let capturedMac = macId
        let capturedVm = vmId
        macSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"], let hostStr = host.stringValue else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                if hostStr == capturedMac {
                    return ["type": "result", "host": host, "id": id, "result": [
                        "threads": [["id": "t-mac", "title": "Mac work", "cwd": "/m", "model": "m", "placement": "active", "position": 0, "status": "running", "unread": false]],
                        "sidebarThreads": [
                            ["id": "t-mac", "host": .string(capturedMac), "title": "Mac work", "placement": "active", "position": 0, "status": "running", "unread": false],
                            ["id": "t-vm", "host": .string(capturedVm), "hostName": "Build VM", "title": "VM work", "placement": "active", "position": 1, "status": "running", "unread": false],
                        ],
                        "items": [], "queued": [], "alerts": [:],
                    ]]
                }
                return ["type": "result", "host": host, "id": id, "result": [
                    "threads": [["id": "t-vm", "title": "VM work", "cwd": "/v", "model": "m", "placement": "active", "position": 0, "status": "running", "unread": false]],
                    "sidebarThreads": [
                        ["id": "t-vm", "host": .string(capturedVm), "title": "VM work", "placement": "active", "position": 0, "status": "running", "unread": false],
                        ["id": "t-mac", "host": .string(capturedMac), "hostName": "Studio Mac", "title": "Mac work", "placement": "active", "position": 1, "status": "running", "unread": false],
                        ["id": "t-remote", "host": .string(remoteId), "hostName": "Remote Box", "title": "Remote work", "placement": "active", "position": 2, "status": "running", "unread": false],
                    ],
                    "items": [], "queued": [], "alerts": [:],
                ]]
            }
            if frame["call"]?.stringValue == "act", let action = frame["args"]?["action"]?["action"]?.stringValue {
                log.record(hostStr, action)
                if action == "stop_all" { return ["type": "result", "host": host, "id": id, "result": ["stopped": 1, "paused": 0, "failures": []]] }
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        macDial.give(.welcomed(session: macSession, welcome: IrohWelcome(device: "dev-mac", hostId: macId, hostName: "Studio Mac", relays: [], lookup: .none, addrs: uDaemonMac.addrs, wss: nil)))
        macSession.deliver(.frame(hostsFrame([(id: macId, name: "Studio Mac"), (id: vmId, name: "Build VM")])))

        #expect(await waitFor {
            model.store.isSynced(host: self.macId) && model.store.isSynced(host: self.vmId)
        })

        #expect(model.directHostIds == Set([macId]))
        let scope = ThreadListStopAllScope.resolve(model: model)
        guard case .choose(let onlineHosts) = scope else {
            Issue.record("expected .choose, got \(scope)")
            return
        }
        #expect(onlineHosts.map(\.id) == [macId, vmId])

        let pairedNames = Dictionary(model.pairings.map { ($0.hostId, $0.hostName) }, uniquingKeysWith: { first, _ in first })
        let macHost = try #require(onlineHosts.first { $0.id == macId })
        let vmHost = try #require(onlineHosts.first { $0.id == vmId })

        // Directly paired hub includes its linked peer and keeps "and the hosts linked to it".
        #expect(StopAllReport.pickerLabel(host: macHost, allHosts: model.store.hosts, pairedHostNames: pairedNames, directHostIds: model.directHostIds) == "Studio Mac (+ Build VM)")
        #expect(StopAllReport.counts(for: [macHost], allHosts: model.store.hosts, directHostIds: model.directHostIds) == (running: 2, queued: 0))
        #expect(StopAllReport.confirmation(hosts: [macHost], allHosts: model.store.hosts, pairedHostNames: pairedNames, directHostIds: model.directHostIds).contains("and the hosts linked to it"))

        // Proxied peer shows only its own name/counts and single-computer confirmation without "linked".
        #expect(StopAllReport.pickerLabel(host: vmHost, allHosts: model.store.hosts, pairedHostNames: pairedNames, directHostIds: model.directHostIds) == "Build VM")
        #expect(StopAllReport.counts(for: [vmHost], allHosts: model.store.hosts, directHostIds: model.directHostIds) == (running: 1, queued: 0))
        let vmCopy = StopAllReport.confirmation(hosts: [vmHost], allHosts: model.store.hosts, pairedHostNames: pairedNames, directHostIds: model.directHostIds)
        #expect(vmCopy == "Every running turn on Build VM stops, and its persistent threads stop ticking. 1 turn is running on Build VM now. Resume stopped threads brings them back.")
        #expect(!vmCopy.contains("linked"))

        // Executing Stop All for Build VM sends stop_all to Build VM only.
        let resultMsg = await ThreadListStopAllScope.execute(isStop: true, targets: [vmHost], store: model.store, pairedNames: pairedNames)
        #expect(resultMsg == "Stopped 1 thread. Resume stopped threads brings them back.")
        #expect(log.all.map(\.host) == [vmId])
        #expect(log.all.map(\.action) == ["stop_all"])
    }

    @Test func pairingSecondComputerSwitchesToAllWhileThirdKeepsExplicitFilter() async throws {
        let ep3 = "033ffe93d0477008ac738d8fdac4772e96a30f34521aa5ad8bcfb200a099a773"
        let daemon3 = IrohDaemonAddress(endpointId: ep3, relays: [], lookup: .none, addrs: ["192.0.2.52:7842"])
        let id3 = "c4903ae6-0f95-489e-c220-082791b860d6"
        let code2 = Data(repeating: 0x62, count: 32).base64URL
        let code3 = Data(repeating: 0x63, count: 32).base64URL
        let link2 = "river-pilot://pair?v=2&node=\(uEpVm)&code=\(code2)&host=\(vmId)&name=Build%20VM"
        let link3 = "river-pilot://pair?v=2&node=\(ep3)&code=\(code3)&host=\(id3)&name=Lab%20Box"
        let capturedVm = vmId
        let endpoints = UnifiedEndpoints()
        let defaults = UserDefaults(suiteName: "ai.river.pilot.unified.third.\(UUID().uuidString)")!
        defaults.set(macId, forKey: "sidebarOrderingHost")
        let cache = try tempDir("third-host")
        defer { try? FileManager.default.removeItem(at: cache) }
        let core = PhoneCore(
            parseLink: { text in
                if text == link2 { return .v2(IrohPairingLink(daemon: uDaemonVm, code: code2, host: capturedVm, name: "Build VM")) }
                if text == link3 { return .v2(IrohPairingLink(daemon: daemon3, code: code3, host: id3, name: "Lab Box")) }
                return .v1(try PairingLink(parsing: text))
            },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: uDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: uDeviceInfo,
            defaults: defaults,
            cacheDirectory: cache)

        #expect(model.orderingHost == macId)
        model.start()
        #expect(await waitFor { endpoints.count >= 1 })

        // Pairing a 2nd computer switches orderingHost and saved default to All computers.
        model.pair(link: link2)
        #expect(await waitFor { endpoints.count >= 2 })
        var pairDials2 = try #require(endpoints.client(1)).dials.makeAsyncIterator()
        let pairDial2 = try #require(await pairDials2.next())
        pairDial2.give(.welcomed(session: FakeSession(), welcome: IrohWelcome(device: "dev-vm", hostId: vmId, hostName: "Build VM", relays: [], lookup: .none, addrs: uDaemonVm.addrs, wss: nil)))
        #expect(await waitFor { model.pairings.count == 2 })
        #expect(model.orderingHost == ThreadGrouping.allHosts)
        #expect(defaults.string(forKey: "sidebarOrderingHost") == ThreadGrouping.allHosts)

        // Explicitly select Studio Mac, then pair a 3rd computer: filter and saved default stay Studio Mac.
        model.chooseOrderingHost(macId)
        #expect(model.orderingHost == macId)
        #expect(defaults.string(forKey: "sidebarOrderingHost") == macId)

        model.pair(link: link3)
        #expect(await waitFor { endpoints.count >= 3 })
        var pairDials3 = try #require(endpoints.client(2)).dials.makeAsyncIterator()
        let pairDial3 = try #require(await pairDials3.next())
        pairDial3.give(.welcomed(session: FakeSession(), welcome: IrohWelcome(device: "dev-lab", hostId: id3, hostName: "Lab Box", relays: [], lookup: .none, addrs: daemon3.addrs, wss: nil)))
        #expect(await waitFor { model.pairings.count == 3 })
        #expect(model.orderingHost == macId)
        #expect(defaults.string(forKey: "sidebarOrderingHost") == macId)
    }

    @Test func sleepingDesktopStillOrdersAllComputersWhileTheVmServesTheThreads() async throws {
        let cache = try tempDir("desktop-order")
        defer { try? FileManager.default.removeItem(at: cache) }
        let warps = [Warp(id: "a", name: "A", color: 0), Warp(id: "b", name: "B", color: 1)]
        let layout: [(String, String?)] = [("b2", "b"), ("loose", nil), ("a", "a"), ("b1", "b"), ("gone", nil)]
        let desktop = layout.enumerated().map { i, row in
            SidebarThread(thread: RiverPilotThread(id: row.0, title: row.0, position: i, warp: row.1), host: vmId)
        }
        let capabilities = Capabilities(warpEdits: true, newThreads: true)
        let mac = HostState(
            id: macId, name: "Desktop", online: false, lastSeen: Date(),
            snapshot: Snapshot(capabilities: capabilities, sidebarThreads: desktop), warps: warps)
        SavedSidebar.save(mac, in: cache, at: mac.lastSeen)
        await SavedSidebar.drain()
        let owner = desktop.dropLast().sorted { $0.id < $1.id }.enumerated().map { i, row in
            RiverPilotThread(id: row.id, title: row.id, position: i, status: .running, warp: row.warp)
        }
        let vm = try JSONValue(encoding: Snapshot(
            threads: owner, warps: [warps[0], Warp(id: "b", name: "Renamed", color: 2)],
            capabilities: capabilities, sidebarThreads: owner.map { SidebarThread(thread: $0, host: vmId) }))
        let endpoints = UnifiedEndpoints()
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) }, newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: uDaemonMac, wss: nil, hostId: macId, hostName: "Desktop", device: "desktop"),
                DirectPairing(iroh: uDaemonVm, wss: nil, hostId: vmId, hostName: "VM", device: "vm"),
            ]),
            transportKeys: InMemoryTransportKeyStore(), removals: InMemoryPendingRemovalStore(),
            core: core, device: uDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.unified.order.\(UUID().uuidString)")!, cacheDirectory: cache)
        model.start()
        defer { model.store.stop() }
        try #require(await waitFor { endpoints.count >= 2 })
        var dials = try #require(endpoints.client(1)).dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        let session = FakeSession()
        defer { session.shutdown() }
        session.responder = { frame in
            guard let id = frame["id"], let host = frame["host"] else { return nil }
            return ["type": "result", "host": host, "id": id, "result": frame["call"] == "snapshot" ? vm : [:]]
        }
        dial.give(.welcomed(session: session, welcome: IrohWelcome(
            device: "vm", hostId: vmId, hostName: "VM", relays: [], lookup: .none, addrs: uDaemonVm.addrs, wss: nil)))
        session.deliver(.frame(hostsFrame([(id: vmId, name: "VM")])))
        try #require(await waitFor { model.store.isSynced(host: vmId) })
        func sections() -> [WarpSection] {
            ThreadGrouping.byWarp(hosts: model.store.hosts, orderingHost: model.orderingHost,
                                  placement: .active, preferredOrderingHost: model.unifiedOrderingHost)
        }
        #expect(model.unifiedOrderingHost == macId)
        let all = sections()
        #expect(all.map { $0.rows.map(\.thread.id) } == [["b2", "b1"], ["loose"], ["a"]])
        #expect(all.flatMap(\.rows).allSatisfy { $0.hostOnline && $0.thread.status == .running })
        let shared = try #require(all.first)
        #expect(shared.hostId == vmId)
        #expect(shared.title == "Renamed" && shared.color == 2)
        #expect(model.selectedHost?.id == vmId)
        model.chooseOrderingHost(vmId)
        #expect(sections().map(\.warpId) == ["a", "b", nil])
    }

    @Test func selectingOfflinePairedComputerWithoutSnapshotKeepsSelectionConsistentAcrossViews() async throws {
        let endpoints = UnifiedEndpoints()
        let cache = try tempDir("partial-offline")
        defer { try? FileManager.default.removeItem(at: cache) }
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: uDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
                DirectPairing(iroh: uDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: uDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.unified.offline.\(UUID().uuidString)")!,
            cacheDirectory: cache)

        model.start()
        #expect(await waitFor { endpoints.count >= 2 })
        var macDials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        let macDial = try #require(await macDials.next())
        let macSession = FakeSession()
        defer { macSession.shutdown() }
        macSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": host, "id": id, "result": ["threads": [], "items": [], "queued": [], "alerts": [:]]]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        macDial.give(.welcomed(session: macSession, welcome: IrohWelcome(device: "dev-mac", hostId: macId, hostName: "Studio Mac", relays: [], lookup: .none, addrs: uDaemonMac.addrs, wss: nil)))
        macSession.deliver(.frame(hostsFrame([(id: macId, name: "Studio Mac")])))
        #expect(await waitFor { model.store.isSynced(host: self.macId) })
        // Build VM stays offline with no cached snapshot (absent from store.hosts).
        #expect(model.store.host(vmId) == nil)

        // In unified mode, selectedHost falls back to online Studio Mac.
        #expect(model.isShowingAllComputers)
        #expect(model.selectedHost?.id == macId)

        // Explicitly select offline Build VM: selectedHost must NOT fall back to Studio Mac.
        model.chooseOrderingHost(vmId)
        #expect(!model.isShowingAllComputers)
        #expect(model.selectedHost == nil)
        let button = HostButton(model: model)
        #expect(button.selectedId == vmId)
        #expect(button.displayName == "Build VM")
        #expect(!button.isConnected)
        #expect(ThreadListStopAllScope.resolve(model: model) == .disabled)
        // Known entries still include offline Build VM placeholder alongside Studio Mac.
        #expect(model.knownComputerEntries.contains { $0.id == vmId && !$0.online })
        // Explicitly selected offline Build VM (with no cached HostState) must NOT redirect New Thread to online Studio Mac.
        #expect(NewMessageView.resolvedTargetHost(attempt: nil, text: "Check VM", warp: nil, chosen: nil, model: model) == nil)
    }

    @Test func newThreadRetryPinsToOriginalHostAcrossLostReplyAndUnifiedFailover() async throws {
        let endpoints = UnifiedEndpoints()
        let cache = try tempDir("new-thread-pin")
        defer { try? FileManager.default.removeItem(at: cache) }
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: uDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
                DirectPairing(iroh: uDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: uDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.unified.newthread.\(UUID().uuidString)")!,
            cacheDirectory: cache)

        model.start()
        #expect(await waitFor { endpoints.count >= 2 })
        var macDials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        var vmDials = try #require(endpoints.client(1)).dials.makeAsyncIterator()
        let macDial1 = try #require(await macDials.next())
        let vmDial = try #require(await vmDials.next())

        let createCalls = ActionLog()
        let macSession1 = FakeSession()
        let vmSession = FakeSession()
        defer { macSession1.shutdown(); vmSession.shutdown() }
        let capturedMac = macId
        let capturedVm = vmId

        let macSnap: JSONValue = [
            "threads": [["id": "t-w", "title": "Mac warp work", "cwd": "/m", "model": "m", "placement": "active", "position": 0, "status": "idle", "unread": false, "warp": "w-mac-only"]],
            "warps": [["id": "w-mac-only", "name": "Mac Project", "color": 1]],
            "items": [], "queued": [], "alerts": [:],
            "capabilities": ["newThreads": true],
        ]
        let vmSnap: JSONValue = [
            "threads": [], "warps": [], "items": [], "queued": [], "alerts": [:],
            "capabilities": ["newThreads": true],
        ]
        macSession1.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": host, "id": id, "result": macSnap]
            }
            if frame["call"]?.stringValue == "create_thread",
                let tid = frame["args"]?["id"]?.stringValue
            {
                // Accept create_thread on Mac, then drop the socket asynchronously so the reply is lost.
                createCalls.record(capturedMac, tid)
                Task { macSession1.end(.closed(code: 1006, reason: "network dropped")) }
                return nil
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        vmSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": host, "id": id, "result": vmSnap]
            }
            if frame["call"]?.stringValue == "create_thread",
                let tid = frame["args"]?["id"]?.stringValue
            {
                createCalls.record(capturedVm, tid)
                return ["type": "result", "host": host, "id": id, "result": ["id": .string(tid)]]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }

        macDial1.give(.welcomed(session: macSession1, welcome: IrohWelcome(device: "dev-mac", hostId: macId, hostName: "Studio Mac", relays: [], lookup: .none, addrs: uDaemonMac.addrs, wss: nil)))
        vmDial.give(.welcomed(session: vmSession, welcome: IrohWelcome(device: "dev-vm", hostId: vmId, hostName: "Build VM", relays: [], lookup: .none, addrs: uDaemonVm.addrs, wss: nil)))
        macSession1.deliver(.frame(hostsFrame([(id: macId, name: "Studio Mac")])))
        vmSession.deliver(.frame(hostsFrame([(id: vmId, name: "Build VM")])))
        #expect(await waitFor { model.store.isSynced(host: self.macId) && model.store.isSynced(host: self.vmId) })

        // Unified mode picks Studio Mac initially, with Mac-only warp chosen.
        #expect(model.isShowingAllComputers)
        let macWarp = Warp(id: "w-mac-only", name: "Mac Project", color: 1)
        let initialHost = try #require(NewThreadAttempt.resolvedHost(attempt: nil, text: "Ship release", warp: macWarp.id, model: model))
        #expect(initialHost.id == macId)
        #expect(NewThreadAttempt.resolvedWarp(macWarp, in: initialHost.warps)?.id == macWarp.id)

        // Even if the warp has no threads left in .active (e.g. moved to Backlog),
        // validating against the host's full warp list preserves the selection.
        let backlogOnlyHost = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(),
            snapshot: Snapshot(
                threads: [RiverPilotThread(id: "t-w", title: "Moved to backlog", placement: .backlog, warp: "w-mac-only")],
                warps: [macWarp]),
            warps: [macWarp], questionBatches: true, error: nil, syncGeneration: 1)
        #expect(NewThreadAttempt.resolvedWarp(macWarp, in: backlogOnlyHost.warps)?.id == macWarp.id)

        // Attempt starts on Studio Mac with macWarp; Mac accepts and drops before replying.
        let attempt = NewThreadAttempt.resolve(existing: nil, hostId: initialHost.id, text: "Ship release", warp: macWarp.id)
        do {
            _ = try await model.store.startThread(host: attempt.hostId, id: attempt.id, request: attempt.request, prompt: attempt.text, warp: attempt.warp)
            Issue.record("expected lost-reply error on Studio Mac")
        } catch {
            // Expected transport failure after Mac accepted the call.
        }
        #expect(await waitFor { model.store.host(self.macId)?.online == false })

        // Unified selectedHost now fails over to Build VM, yet the failed attempt stays pinned to offline Studio Mac.
        #expect(model.selectedHost?.id == vmId)
        let pinnedWhileOffline = NewThreadAttempt.resolvedHost(attempt: attempt, text: "Ship release", warp: macWarp.id, model: model)
        #expect(pinnedWhileOffline?.id == macId)
        #expect(pinnedWhileOffline?.online == false)

        // Editing the prompt targets Build VM, drops Mac-only warp, and creates fresh IDs (VM never receives w-mac-only).
        let editedHost = try #require(NewThreadAttempt.resolvedHost(attempt: attempt, text: "Different prompt", warp: macWarp.id, model: model))
        #expect(editedHost.id == vmId)
        let resolvedVmWarp = NewThreadAttempt.resolvedWarp(macWarp, in: editedHost.warps, attempt: attempt, text: "Different prompt")
        #expect(resolvedVmWarp == nil)
        let freshAttempt = NewThreadAttempt.resolve(existing: attempt, hostId: editedHost.id, text: "Different prompt", warp: resolvedVmWarp?.id)
        #expect(freshAttempt.hostId == vmId)
        #expect(freshAttempt.warp == nil)
        #expect(freshAttempt.id != attempt.id)
        #expect(freshAttempt.request != attempt.request)

        // When Studio Mac reconnects — even if w-mac-only was dissolved on Mac after the lost reply —
        // retrying the unchanged attempt preserves Mac's exact (hostId, id, request, warp) with zero duplicate creation.
        let macSnapDissolved: JSONValue = [
            "threads": [["id": "t-w", "title": "Mac warp work", "cwd": "/m", "model": "m", "placement": "active", "position": 0, "status": "idle", "unread": false]],
            "warps": [], "items": [], "queued": [], "alerts": [:],
            "capabilities": ["newThreads": true],
        ]
        let macDial2 = try #require(await macDials.next())
        let macSession2 = FakeSession()
        defer { macSession2.shutdown() }
        macSession2.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": host, "id": id, "result": macSnapDissolved]
            }
            if frame["call"]?.stringValue == "create_thread",
                let tid = frame["args"]?["id"]?.stringValue
            {
                createCalls.record(capturedMac, tid)
                return ["type": "result", "host": host, "id": id, "result": ["id": .string(tid)]]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        macDial2.give(.welcomed(session: macSession2, welcome: IrohWelcome(device: "dev-mac", hostId: macId, hostName: "Studio Mac", relays: [], lookup: .none, addrs: uDaemonMac.addrs, wss: nil)))
        macSession2.deliver(.frame(hostsFrame([(id: macId, name: "Studio Mac")])))
        #expect(await waitFor { model.store.host(self.macId)?.online == true && model.store.isSynced(host: self.macId) && model.store.host(self.macId)?.warps.isEmpty == true })

        let retryHost = try #require(NewThreadAttempt.resolvedHost(attempt: attempt, text: "Ship release", warp: macWarp.id, model: model))
        #expect(retryHost.id == macId)
        let retryWarp = NewThreadAttempt.resolvedWarp(macWarp, in: retryHost.warps, attempt: attempt, text: "Ship release")
        #expect(retryWarp?.id == macWarp.id)
        let retryAttempt = NewThreadAttempt.resolve(existing: attempt, hostId: retryHost.id, text: "Ship release", warp: retryWarp?.id)
        #expect(retryAttempt == attempt)
        let key = try await model.store.startThread(host: retryAttempt.hostId, id: retryAttempt.id, request: retryAttempt.request, prompt: retryAttempt.text, warp: retryAttempt.warp)
        #expect(key == ThreadKey(host: macId, thread: attempt.id))
        #expect(createCalls.all.map(\.host) == [macId, macId])
        #expect(createCalls.all.map(\.action) == [attempt.id, attempt.id])

        // Async defaultFolders arriving between first submission ("~") and Retry ("/Users/me")
        // must keep the original attempt's IDs and fallbackCwd unchanged until the user edits options/prompt.
        let initialWithTilde = NewThreadAttempt.resolve(
            existing: nil, hostId: macId, text: "Run checks", warp: nil,
            options: NewThreadOptions(), fallbackCwd: "~")
        let retriedAfterDefaults = NewThreadAttempt.resolve(
            existing: initialWithTilde, hostId: macId, text: "Run checks", warp: nil,
            options: NewThreadOptions(), fallbackCwd: "/Users/me")
        #expect(retriedAfterDefaults == initialWithTilde)
        #expect(retriedAfterDefaults.asked.args["cwd"]?.stringValue == "~")

        // NewThreadDraftState survives folding/unfolding remounts by `draftID` on `AppModel`,
        // and switching computers after a failed send restores `submittedText` to an editable draft
        // while clearing host-specific attachments.
        model.compose(in: macWarp, on: macId)
        guard case .newThread(let route)? = model.paths[.threads]?.first else {
            Issue.record("expected .newThread route")
            return
        }
        let draftState1 = model.newThreadDraft(id: route.draftID, warp: macWarp, host: macId)
        draftState1.chosenFolder = "/Users/me/repo"
        draftState1.submittedText = "Fix flaky check"
        draftState1.submittedAttachments = [Attachment(path: "/tmp/a.png", name: "a.png", mediaType: "image/png")]
        draftState1.session.draft.attachments = draftState1.submittedAttachments
        draftState1.failure = "The computer did not respond in time."

        let draftState2 = model.newThreadDraft(id: route.draftID)
        #expect(draftState2 === draftState1)
        #expect(draftState2.chosenFolder == "/Users/me/repo")

        draftState2.switchHost(to: vmId)
        #expect(draftState2.chosenHost == vmId)
        #expect(draftState2.chosenWarp == nil)
        #expect(draftState2.chosenFolder == nil)
        #expect(draftState2.submittedText == nil)
        #expect(draftState2.failure == nil)
        #expect(draftState2.session.draft.text == "Fix flaky check")
        #expect(draftState2.session.draft.attachments.isEmpty)

        // Starting a warp-scoped thread during cold-start `SavedSidebar` sync (when `snapshot.threads`
        // is still empty) omits `fallbackCwd` so the host's `warpProject` resolves the warp's workspace,
        // while unwarped threads pass the default folder (`~`).
        let coldWarpFallback = NewMessageView.implicitFallbackCwd(
            chosenFolder: nil, warp: macWarp, defaultFolder: "/Users/me")
        #expect(coldWarpFallback == nil)
        let coldWarpAttempt = NewThreadAttempt.resolve(
            existing: nil, hostId: macId, text: "In warp", warp: macWarp.id,
            options: NewThreadOptions(), fallbackCwd: coldWarpFallback)
        #expect(coldWarpAttempt.asked.call == "create_thread")
        #expect(coldWarpAttempt.asked.args["cwd"] == nil)
        #expect(coldWarpAttempt.asked.args["warp"]?.stringValue == macWarp.id)

        let unwarpedFallback = NewMessageView.implicitFallbackCwd(
            chosenFolder: nil, warp: nil, defaultFolder: nil)
        #expect(unwarpedFallback == "~")
    }

    @Test func syncBannerAndEmptyStateStayOfflineDuringBackgroundRetriesInsteadOfSpinning() async throws {
        let endpoints = UnifiedEndpoints()
        let cache = try tempDir("retrying-banner")
        defer { try? FileManager.default.removeItem(at: cache) }
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: uDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
                DirectPairing(iroh: uDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: uDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.unified.retrying.\(UUID().uuidString)")!,
            cacheDirectory: cache)
        model.start()
        #expect(await waitFor { endpoints.count >= 2 })

        // Build VM opens and syncs live while Studio Mac stays on its initial dial (retrying == false).
        var macDials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        var vmDials = try #require(endpoints.client(1)).dials.makeAsyncIterator()
        let macFirstDial = try #require(await macDials.next())
        let vmDial = try #require(await vmDials.next())
        let vmSession = FakeSession()
        defer { vmSession.shutdown() }
        vmSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": host, "id": id, "result": ["threads": [], "items": [], "queued": [], "alerts": [:]]]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        vmDial.give(.welcomed(session: vmSession, welcome: IrohWelcome(device: "dev-vm", hostId: vmId, hostName: "Build VM", relays: [], lookup: .none, addrs: uDaemonVm.addrs, wss: nil)))
        vmSession.deliver(.frame(hostsFrame([(id: vmId, name: "Build VM")])))
        #expect(await waitFor { model.store.isSynced(host: self.vmId) })

        let offlineHub = HostState(
            id: macId, name: "Studio Mac", online: false, lastSeen: .distantPast,
            snapshot: nil, warps: [], questionBatches: false, error: nil, syncGeneration: 0)
        let syncedVm = try #require(model.store.host(vmId))

        // Initial connect (retrying == false) shows busy "Connecting to Studio Mac…" and .connecting empty state.
        #expect(model.pairingStatuses[macId]?.state == .connecting)
        #expect(model.pairingStatuses[macId]?.retrying == false)
        let freshBanner = SyncBanner(
            store: model.store, hosts: [offlineHub, syncedVm], pairingStatuses: model.pairingStatuses)
        #expect(freshBanner.isBusy == true)
        #expect(freshBanner.syncLabel == "Connecting to Studio Mac…")
        #expect(
            ThreadListEmptyState.resolve(
                hosts: [offlineHub], store: model.store, pairingStatuses: model.pairingStatuses,
                fallbackHostId: macId, hasPairings: true) == .connecting)

        // Fail Studio Mac's initial dial and wait for automatic backoff to enter its 2nd dial (.connecting):
        // retrying stays true so SyncBanner calmly reports "Studio Mac offline" with no spinner, and
        // single-host empty state stays .offline (keeping Retry visible).
        macFirstDial.fail(.unreachable("laptop lid closed"))
        let macSecondDial = try #require(await macDials.next())
        _ = macSecondDial
        #expect(await waitFor {
            model.pairingStatuses[self.macId]?.state == .connecting
                && model.pairingStatuses[self.macId]?.retrying == true
        })
        let retryingBanner = SyncBanner(
            store: model.store, hosts: [offlineHub, syncedVm], pairingStatuses: model.pairingStatuses)
        #expect(retryingBanner.isBusy == false)
        #expect(retryingBanner.syncLabel == "Studio Mac offline")
        #expect(
            ThreadListEmptyState.resolve(
                hosts: [offlineHub], store: model.store, pairingStatuses: model.pairingStatuses,
                fallbackHostId: macId, hasPairings: true) == .offline(retryHostId: macId))
        #expect(
            ThreadListEmptyState.resolve(
                hosts: [], store: model.store, pairingStatuses: model.pairingStatuses,
                fallbackHostId: macId, hasPairings: true) == .offline(retryHostId: macId))

        // Explicit Retry clears retrying back to false so the user sees immediate Connecting feedback.
        model.reconnect(hostId: macId)
        #expect(await waitFor { model.pairingStatuses[self.macId]?.retrying == false })
        let retryClickBanner = SyncBanner(
            store: model.store, hosts: [offlineHub, syncedVm], pairingStatuses: model.pairingStatuses)
        #expect(retryClickBanner.isBusy == true)
        #expect(retryClickBanner.syncLabel == "Connecting to Studio Mac…")
    }

    @Test func proxiedHostStaysOfflineDuringHubBackgroundRetriesInsteadOfSpinning() async throws {
        let endpoints = UnifiedEndpoints()
        let cache = try tempDir("retrying-proxied-banner")
        defer { try? FileManager.default.removeItem(at: cache) }
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        // Only Studio Mac is directly paired; Build VM is a proxied host absent from pairingStatuses.
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: uDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: uDeviceInfo,
            defaults: UserDefaults(suiteName: "ai.river.pilot.unified.retrying-proxied.\(UUID().uuidString)")!,
            cacheDirectory: cache)
        model.start()
        #expect(await waitFor { endpoints.count >= 1 })

        var macDials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        let macFirstDial = try #require(await macDials.next())
        let offlineHub = HostState(
            id: macId, name: "Studio Mac", online: false, lastSeen: .distantPast,
            snapshot: nil, warps: [], questionBatches: false, error: nil, syncGeneration: 0)
        let offlineProxiedVm = HostState(
            id: vmId, name: "Build VM", online: false, lastSeen: .distantPast,
            snapshot: nil, warps: [], questionBatches: false, error: nil, syncGeneration: 0)

        // Fail Studio Mac's first dial and wait for background backoff retry to enter .connecting
        // with retrying == true (and aggregate store.connection == .connecting).
        macFirstDial.fail(.unreachable("laptop lid closed"))
        let macSecondDial = try #require(await macDials.next())
        _ = macSecondDial
        #expect(await waitFor {
            model.pairingStatuses[self.macId]?.state == .connecting
                && model.pairingStatuses[self.macId]?.retrying == true
                && model.store.connection == .connecting
        })
        #expect(model.pairingStatuses[vmId] == nil)
        #expect(model.store.hostConnections[vmId] == nil)

        let proxiedMultiBanner = SyncBanner(
            store: model.store, hosts: [offlineHub, offlineProxiedVm], pairingStatuses: model.pairingStatuses)
        #expect(proxiedMultiBanner.isBusy == false)
        #expect(proxiedMultiBanner.syncLabel == "Offline")
        let proxiedSingleBanner = SyncBanner(
            store: model.store, hosts: [offlineProxiedVm], pairingStatuses: model.pairingStatuses)
        #expect(proxiedSingleBanner.isBusy == false)
        #expect(proxiedSingleBanner.syncLabel == "Offline")
        #expect(
            ThreadListEmptyState.resolve(
                hosts: [offlineProxiedVm], store: model.store, pairingStatuses: model.pairingStatuses,
                fallbackHostId: macId, hasPairings: true) == .offline(retryHostId: vmId))
        #expect(
            ThreadListEmptyState.resolve(
                hosts: [], store: model.store, pairingStatuses: model.pairingStatuses,
                fallbackHostId: nil, hasPairings: true) == .offline(retryHostId: nil))

        // Explicit Retry on the hub clears retrying so proxied views show Connecting again.
        model.reconnect(hostId: macId)
        #expect(await waitFor { model.pairingStatuses[self.macId]?.retrying == false })
        let retryBanner = SyncBanner(
            store: model.store, hosts: [offlineProxiedVm], pairingStatuses: model.pairingStatuses)
        #expect(retryBanner.isBusy == true)
        #expect(retryBanner.syncLabel == "Connecting…")
        #expect(
            ThreadListEmptyState.resolve(
                hosts: [offlineProxiedVm], store: model.store, pairingStatuses: model.pairingStatuses,
                fallbackHostId: macId, hasPairings: true) == .connecting)
    }

    @Test func notifierFlushPreservesFinalBackgroundDrainAndBriefStaysUnreadWhileHidden() async throws {
        final class RecordingPoster: NotificationPosting {
            var posted: [LocalNote] = []
            var badges: [Int] = []
            func allowed() async -> Bool {
                try? await Task.sleep(for: .milliseconds(15))
                return true
            }
            func post(_ note: LocalNote) async { posted.append(note) }
            func setBadge(_ count: Int) async { badges.append(count) }
        }

        let endpoints = UnifiedEndpoints()
        let cache = try tempDir("notifier-drain-lifecycle")
        defer { try? FileManager.default.removeItem(at: cache) }
        let suite = "ai.river.pilot.unified.notifier-drain.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }

        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore([
                DirectPairing(iroh: uDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
            ]),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: uDeviceInfo,
            defaults: defaults,
            cacheDirectory: cache)

        let poster = RecordingPoster()
        let notifier = Notifier(model: model, poster: poster, appActive: { false })
        model.start()
        #expect(await waitFor { endpoints.count >= 1 })

        var macDials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        let macDial = try #require(await macDials.next())
        let macSession = FakeSession()
        let snapBox = SnapshotBox([
            "threads": [
                [
                    "id": "t-live",
                    "title": "Canary rollout",
                    "cwd": "/repo",
                    "model": "gpt-6",
                    "status": "running",
                    "unread": false,
                    "placement": "active",
                    "position": 0,
                ],
                [
                    "id": "t-bg",
                    "title": "Nightly soak",
                    "cwd": "/repo",
                    "model": "gpt-6",
                    "status": "running",
                    "unread": false,
                    "placement": "active",
                    "position": 1,
                ],
            ],
            "items": [],
            "queued": [],
            "alerts": [:],
            "capabilities": ["documents": true, "newThreads": true],
        ])
        macSession.responder = { frame in
            guard frame["type"]?.stringValue == "call", let id = frame["id"], let host = frame["host"] else { return nil }
            switch frame["call"]?.stringValue {
            case "snapshot":
                return ["type": "result", "host": host, "id": id, "result": snapBox.get()]
            case "read_brief":
                return [
                    "type": "result", "host": host, "id": id,
                    "result": ["id": "b-live", "title": "Weekly brief", "text": "Summary", "at": "2026-12-19T12:00:00Z", "revision": 2],
                ]
            default:
                return ["type": "result", "host": host, "id": id, "result": [:]]
            }
        }

        macDial.give(.welcomed(session: macSession, welcome: IrohWelcome(device: "dev-mac", hostId: macId, hostName: "Studio Mac", relays: [], lookup: .none, addrs: uDaemonMac.addrs, wss: nil)))
        macSession.deliver(.frame(hostsFrame([(id: macId, name: "Studio Mac")])))
        #expect(await waitFor { model.store.isSynced(host: self.macId) })

        // Seed baseline on live connected snapshot (`0` initial notifications).
        await notifier.flush()
        #expect(poster.posted.isEmpty)

        // Verify hidden-tab `BriefDetailView.openIfVisible` over a live `read_brief` RPC leaves unread intact,
        // and marks read only once visible!
        let briefSummary = BriefSummary(id: "b-live", title: "Weekly brief", at: "2026-12-19T12:00:00Z", revision: 2)
        let listedBrief = Listed(host: macId, owner: macId, doc: briefSummary, documentId: "b-live", at: briefSummary.at)
        #expect(model.briefMarks.isUnread(listedBrief))
        await BriefDetailView.openIfVisible(
            isVisible: { false },
            preloaded: nil,
            current: { DocRef(host: self.macId, id: "b-live") },
            index: model.documents,
            marks: model.briefMarks,
            store: model.store,
            setError: { _ in })
        #expect(model.briefMarks.isUnread(listedBrief))
        await BriefDetailView.openIfVisible(
            isVisible: { true },
            preloaded: nil,
            current: { DocRef(host: self.macId, id: "b-live") },
            index: model.documents,
            marks: model.briefMarks,
            store: model.store,
            setError: { _ in })
        #expect(!model.briefMarks.isUnread(listedBrief))

        // Deliver a question event immediately followed by an empty `hosts` frame (matching `MultiRelay.pause()`
        // draining events and marking the host offline before `beforeBackgroundSuspend -> notifier.flush()`):
        macSession.deliver(.frame(jsonFrame([
            "type": "event",
            "host": .string(macId),
            "event": "river-pilot-event",
            "payload": [
                "kind": "item",
                "threadId": "t-live",
                "item": [
                    "id": "q-drain",
                    "threadId": "t-live",
                    "kind": "question",
                    "text": "Proceed with deploy?",
                    "state": "pending",
                ],
            ],
        ])))
        macSession.deliver(.frame(hostsFrame([])))
        #expect(await waitFor { model.store.host(self.macId)?.online == false })

        // Concurrent `flush()` calls serialize cleanly and post the drained question exactly once!
        async let f1: Void = notifier.flush()
        async let f2: Void = notifier.flush()
        _ = await (f1, f2)
        #expect(poster.posted.map(\.id) == ["needsYou/\(macId)/t-live"])

        // Reconnect >15 minutes later (`syncGeneration == 2`) with a new pending question stamped 20 minutes ago:
        // must still be announced on background resync without re-notifying `t-live`!
        snapBox.set([
            "threads": [
                [
                    "id": "t-live",
                    "title": "Canary rollout",
                    "cwd": "/repo",
                    "model": "gpt-6",
                    "status": "waiting",
                    "unread": true,
                    "placement": "active",
                    "position": 0,
                ],
                [
                    "id": "t-bg",
                    "title": "Nightly soak",
                    "cwd": "/repo",
                    "model": "gpt-6",
                    "status": "waiting",
                    "unread": true,
                    "lastUsedAt": "2020-01-01T00:00:00Z",
                    "placement": "active",
                    "position": 1,
                ],
            ],
            "items": [
                [
                    "id": "q-drain",
                    "threadId": "t-live",
                    "kind": "question",
                    "text": "Proceed with deploy?",
                    "state": "pending",
                ],
                [
                    "id": "q-bg",
                    "threadId": "t-bg",
                    "kind": "question",
                    "text": "Promote soak checkpoint?",
                    "state": "pending",
                    "at": "2020-01-01T00:00:00Z",
                ],
            ],
            "queued": [],
            "alerts": [:],
            "capabilities": ["documents": true, "newThreads": true],
        ])
        macSession.deliver(.frame(hostsFrame([(id: macId, name: "Studio Mac")])))
        #expect(await waitFor { model.store.host(self.macId)?.syncGeneration == 2 })
        await notifier.flush()
        #expect(poster.posted.map(\.id) == ["needsYou/\(macId)/t-live", "needsYou/\(macId)/t-bg"])
    }
}
