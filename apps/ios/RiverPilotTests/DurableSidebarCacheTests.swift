import Foundation
@testable import RiverPilotKit
import Testing

@testable import RiverPilot

@MainActor
@Suite(.timeLimit(.minutes(1)))
struct DurableSidebarCacheTests {
    private let hostId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
    private let forgottenId = "b38929d5-fe84-478d-b119-971680a759c5"
    private let epId = "a71ffe93d0477008ac738d8fdac4772e96a30f34521aa5ad8bcfb200a099a771"
    private let deviceInfo = PhoneDeviceInfo(platform: "ios", model: "iPhone 17 Pro", os: "iOS 27.1", appVersion: "1.4 (812)")

    private func tempDir(_ label: String) throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("rp-app-\(label)-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    private func makeModel(
        pairings: [DirectPairing],
        defaults: UserDefaults,
        appSupportDir: URL,
        legacyDir: URL
    ) -> AppModel {
        let core = PhoneCore(
            parseLink: { .v1(try PairingLink(parsing: $0)) },
            newTransportSecret: { Data(repeating: 0x11, count: 32) },
            makeClient: { _, _, _ in FakeClient() })
        return AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore(pairings),
            transportKeys: InMemoryTransportKeyStore(byEndpoint: [epId: Data(repeating: 0x22, count: 32)]),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: deviceInfo,
            defaults: defaults,
            cacheDirectory: appSupportDir,
            legacyCacheDirectory: legacyDir)
    }

    @Test func appModelMigratesHandlesRollbackReupgradeAndCleansLegacy() async throws {
        let root = try tempDir("durable-cache")
        defer { try? FileManager.default.removeItem(at: root) }
        var appSupportDir = root.appendingPathComponent("ApplicationSupport/river-pilot-sync", isDirectory: true)
        let legacyDir = root.appendingPathComponent("Caches/river-pilot-sync", isDirectory: true)
        try FileManager.default.createDirectory(at: legacyDir, withIntermediateDirectories: true)

        func cachedHost(id: String, name: String, threadId: String, title: String) -> HostState {
            let row = SidebarThread(thread: RiverPilotThread(id: threadId, title: title, position: 0), host: id)
            return HostState(
                id: id,
                name: name,
                online: false,
                lastSeen: Date(timeIntervalSince1970: 500),
                snapshot: Snapshot(warps: [], capabilities: Capabilities(sidebarOrder: true), sidebarThreads: [row]),
                warps: [],
                questionBatches: false,
                error: nil,
                syncGeneration: 0)
        }

        // First upgrade: legacy Caches holds two hosts + SQLite DB.
        SavedSidebar.save(cachedHost(id: hostId, name: "Studio Mac", threadId: "t-initial", title: "Initial thread"), in: legacyDir, at: Date(timeIntervalSince1970: 500))
        SavedSidebar.save(cachedHost(id: forgottenId, name: "Build VM", threadId: "t-vm", title: "VM thread"), in: legacyDir, at: Date(timeIntervalSince1970: 500))
        await SavedSidebar.drain()
        let legacyDb = legacyDir.appendingPathComponent("\(hostId).sqlite")
        try Data("sqlite-data".utf8).write(to: legacyDb)
        let legacyInode = try #require(
            (try FileManager.default.attributesOfItem(atPath: legacyDb.path)[.systemFileNumber] as? NSNumber)?.uint64Value
        )

        let suiteName = "ai.river.pilot.tests.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }
        let daemon = IrohDaemonAddress(endpointId: epId, relays: [], lookup: .none, addrs: ["192.168.1.10:7842"])
        let pairing = DirectPairing(iroh: daemon, wss: nil, hostId: hostId, hostName: "Studio Mac", device: "d1")

        let first = makeModel(pairings: [pairing], defaults: defaults, appSupportDir: appSupportDir, legacyDir: legacyDir)

        appSupportDir.removeAllCachedResourceValues()
        let values = try appSupportDir.resourceValues(forKeys: [.isExcludedFromBackupKey])
        #expect(values.isExcludedFromBackup == true)
        #if !targetEnvironment(simulator)
            let attrs = try FileManager.default.attributesOfItem(atPath: appSupportDir.path)
            #expect(attrs[.protectionKey] as? FileProtectionType == .completeUntilFirstUserAuthentication)
        #endif

        #expect(first.store.host(hostId)?.thread("t-initial")?.title == "Initial thread")
        #expect(first.store.host(forgottenId)?.thread("t-vm")?.title == "VM thread")
        let migratedInode = try #require(
            (try FileManager.default.attributesOfItem(
                atPath: appSupportDir.appendingPathComponent("\(hostId).sqlite").path)[.systemFileNumber] as? NSNumber)?.uint64Value
        )
        #expect(migratedInode == legacyInode)
        #expect(!FileManager.default.fileExists(atPath: legacyDir.path))

        // Simulated rollback -> older build recreates Caches, updates hostId, and forgets forgottenId.
        try FileManager.default.createDirectory(at: legacyDir, withIntermediateDirectories: true)
        SavedSidebar.save(cachedHost(id: hostId, name: "Studio Mac", threadId: "t-rollback", title: "Rollback thread"), in: legacyDir, at: Date(timeIntervalSince1970: 800))
        await SavedSidebar.drain()

        // Re-upgrade when both folders exist drops both cache folders so no stale
        // or cross-history files mix and forgotten hosts never resurrect.
        let reupgraded = makeModel(pairings: [pairing], defaults: defaults, appSupportDir: appSupportDir, legacyDir: legacyDir)
        #expect(reupgraded.store.hosts.isEmpty, "rollback then re-upgrade starts with an empty cache instead of mixing histories")
        #expect(reupgraded.store.host(forgottenId) == nil, "host forgotten on older build must not resurrect")
        #expect(!FileManager.default.fileExists(atPath: legacyDir.path))
        #expect(FileManager.default.fileExists(atPath: appSupportDir.path))

        // Fresh state saved after re-upgrade persists across subsequent launches when legacyDir is absent.
        SavedSidebar.save(cachedHost(id: hostId, name: "Studio Mac", threadId: "t-after", title: "After re-upgrade"), in: appSupportDir, at: Date(timeIntervalSince1970: 900))
        await SavedSidebar.drain()
        let third = makeModel(pairings: [pairing], defaults: defaults, appSupportDir: appSupportDir, legacyDir: legacyDir)
        #expect(third.store.host(hostId)?.thread("t-after")?.title == "After re-upgrade")

        // Leftover legacy files are cleaned by forget(hostId:) and clearCache().
        try FileManager.default.createDirectory(at: legacyDir, withIntermediateDirectories: true)
        let strayFile = legacyDir.appendingPathComponent("\(hostId).sqlite")
        try Data("leftover".utf8).write(to: strayFile)
        await third.forget(hostId: hostId)
        await SavedSidebar.drain()
        #expect(!FileManager.default.fileExists(atPath: strayFile.path))
        #expect(!FileManager.default.fileExists(atPath: legacyDir.path))

        try FileManager.default.createDirectory(at: legacyDir, withIntermediateDirectories: true)
        try Data("leftover2".utf8).write(to: legacyDir.appendingPathComponent("stray.tmp"))
        try await third.store.clearCache()
        #expect(!FileManager.default.fileExists(atPath: legacyDir.path))
    }

    @Test func emptyKeychainPairingsClearsStaleApplicationSupportCacheWhenLegacyPurged() async throws {
        let root = try tempDir("empty-pairings")
        defer { try? FileManager.default.removeItem(at: root) }
        let appSupportDir = root.appendingPathComponent("ApplicationSupport/river-pilot-sync", isDirectory: true)
        let legacyDir = root.appendingPathComponent("Caches/river-pilot-sync", isDirectory: true)
        try SavedSidebar.prepareDirectory(appSupportDir)

        // Pre-rollback cache in Application Support while Caches was purged by iOS after
        // the user forgot their only computer on an older build.
        let row = SidebarThread(
            thread: RiverPilotThread(id: "t-stale", title: "Pre-rollback thread", position: 0),
            host: hostId)
        let host = HostState(
            id: hostId, name: "Studio Mac", online: false, lastSeen: Date(timeIntervalSince1970: 500),
            snapshot: Snapshot(warps: [], capabilities: Capabilities(sidebarOrder: true), sidebarThreads: [row]),
            warps: [], questionBatches: false, error: nil, syncGeneration: 0)
        SavedSidebar.save(host, in: appSupportDir, at: Date(timeIntervalSince1970: 500))
        await SavedSidebar.drain()
        try Data("stale-db".utf8).write(to: appSupportDir.appendingPathComponent("\(hostId).sqlite"))

        let suiteName = "ai.river.pilot.tests.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suiteName)!
        defer { defaults.removePersistentDomain(forName: suiteName) }

        let model = makeModel(pairings: [], defaults: defaults, appSupportDir: appSupportDir, legacyDir: legacyDir)
        #expect(model.store.hosts.isEmpty, "stale Application Support cache must not resurrect when Keychain pairings are empty")
        #expect(!FileManager.default.fileExists(atPath: appSupportDir.appendingPathComponent("\(hostId).sidebar.json").path))
        #expect(!FileManager.default.fileExists(atPath: appSupportDir.appendingPathComponent("\(hostId).sqlite").path))
    }
}
