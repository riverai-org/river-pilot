import Foundation
import RiverPilotFixtureHost
import Testing

@testable import RiverPilotKit

private final class RecordingFileManager: FileManager, @unchecked Sendable {
    var createdProtections: [String: FileProtectionType] = [:]
    var setProtections: [String: FileProtectionType] = [:]
    var excludedAtMoveTime: [String: Bool] = [:]
    var movedNames: [String] = []
    var copiedNames: [String] = []
    var failMovingNames: Set<String> = []

    override func createDirectory(
        at url: URL, withIntermediateDirectories createIntermediates: Bool,
        attributes: [FileAttributeKey: Any]? = nil
    ) throws {
        if let protection = attributes?[.protectionKey] as? FileProtectionType {
            createdProtections[url.path] = protection
        }
        try super.createDirectory(at: url, withIntermediateDirectories: createIntermediates, attributes: attributes)
    }

    override func setAttributes(_ attributes: [FileAttributeKey: Any], ofItemAtPath path: String) throws {
        if let protection = attributes[.protectionKey] as? FileProtectionType {
            setProtections[path] = protection
        }
        try super.setAttributes(attributes, ofItemAtPath: path)
    }

    override func moveItem(at srcURL: URL, to dstURL: URL) throws {
        var check = srcURL
        check.removeAllCachedResourceValues()
        excludedAtMoveTime[srcURL.path] =
            (try? check.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup) ?? false
        if failMovingNames.contains(srcURL.lastPathComponent) {
            throw CocoaError(.fileWriteNoPermission)
        }
        movedNames.append(srcURL.lastPathComponent)
        try super.moveItem(at: srcURL, to: dstURL)
    }

    override func copyItem(at srcURL: URL, to dstURL: URL) throws {
        copiedNames.append(srcURL.lastPathComponent)
        try super.copyItem(at: srcURL, to: dstURL)
    }
}

@Suite(.timeLimit(.minutes(1)))
@MainActor
struct SavedSidebarCacheTests {
    private let macId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
    private let vmId = "b38929d5-fe84-478d-b119-971680a759c5"

    private func tempDir(_ label: String) throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("rp-\(label)-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    private func inode(of url: URL) throws -> UInt64 {
        let attrs = try FileManager.default.attributesOfItem(atPath: url.path)
        return try #require((attrs[.systemFileNumber] as? NSNumber)?.uint64Value)
    }

    private func hostState(
        id: String,
        name: String,
        threads: [RiverPilotThread] = [],
        sidebarThreads: [SidebarThread]? = nil,
        warps: [Warp] = [],
        capabilities: Capabilities? = nil
    ) -> HostState {
        HostState(
            id: id,
            name: name,
            online: true,
            lastSeen: Date(timeIntervalSince1970: 1_000),
            snapshot: Snapshot(
                threads: threads,
                warps: warps,
                capabilities: capabilities,
                sidebarThreads: sidebarThreads),
            warps: warps,
            questionBatches: false,
            error: nil,
            syncGeneration: 1)
    }

    @Test func prepareDirectoryExcludesFromBackupAndSetsFirstUnlockProtection() throws {
        let base = try tempDir("prepare")
        defer { try? FileManager.default.removeItem(at: base) }
        var target = base.appendingPathComponent("ApplicationSupport/river-pilot-sync", isDirectory: true)
        let recorder = RecordingFileManager()

        try SavedSidebar.prepareDirectory(target, fileManager: recorder)

        #expect(FileManager.default.fileExists(atPath: target.path))
        target.removeAllCachedResourceValues()
        let values = try target.resourceValues(forKeys: [.isExcludedFromBackupKey])
        #expect(values.isExcludedFromBackup == true)
        #expect(recorder.createdProtections[target.path] == .completeUntilFirstUserAuthentication)
        #expect(recorder.setProtections[target.path] == .completeUntilFirstUserAuthentication)
    }

    @Test func migrateRenamesLegacyFolderAtomicallyOnceWhenDestinationAbsent() async throws {
        let root = try tempDir("atomic-rename")
        defer { try? FileManager.default.removeItem(at: root) }
        let legacy = root.appendingPathComponent("Caches/river-pilot-sync", isDirectory: true)
        var dest = root.appendingPathComponent("ApplicationSupport/river-pilot-sync", isDirectory: true)
        try FileManager.default.createDirectory(at: legacy, withIntermediateDirectories: true)

        let macRow = SidebarThread(
            thread: RiverPilotThread(id: "t-mac", title: "Migrated Mac thread", position: 0),
            host: macId)
        SavedSidebar.save(hostState(id: macId, name: "Studio Mac", sidebarThreads: [macRow]), in: legacy, at: Date(timeIntervalSince1970: 100))
        await SavedSidebar.drain()

        let legacySidebar = legacy.appendingPathComponent("\(macId).sidebar.json")
        let legacyDb = legacy.appendingPathComponent("\(macId).sqlite")
        let legacyWal = legacy.appendingPathComponent("\(macId).sqlite-wal")
        let legacyShm = legacy.appendingPathComponent("\(macId).sqlite-shm")
        try Data("sqlite-bytes".utf8).write(to: legacyDb)
        try Data("wal-bytes".utf8).write(to: legacyWal)
        try Data("shm-bytes".utf8).write(to: legacyShm)
        let sidebarInode = try inode(of: legacySidebar)
        let dbInode = try inode(of: legacyDb)
        let walInode = try inode(of: legacyWal)
        let shmInode = try inode(of: legacyShm)

        // Corrupt JSON stays harmless because SavedSidebar.hosts skips it cleanly.
        let corruptId = UUID().uuidString.lowercased()
        try Data("{corrupt json".utf8).write(to: legacy.appendingPathComponent("\(corruptId).sidebar.json"))

        let recorder = RecordingFileManager()
        SavedSidebar.migrate(from: legacy, to: dest, fileManager: recorder)
        try SavedSidebar.prepareDirectory(dest, fileManager: recorder)

        // Exactly one directory rename, backup exclusion already applied BEFORE moveItem,
        // zero copyItem calls, and preserved inodes.
        #expect(recorder.copiedNames.isEmpty, "migration must rename once, never copy")
        #expect(recorder.movedNames == ["river-pilot-sync"])
        #expect(recorder.excludedAtMoveTime[legacy.path] == true, "legacyFolder must be excluded from backups before moveItem")
        #expect(recorder.setProtections[legacy.path] == .completeUntilFirstUserAuthentication)
        #expect(!FileManager.default.fileExists(atPath: legacy.path))

        dest.removeAllCachedResourceValues()
        #expect(try dest.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
        #expect(recorder.setProtections[dest.path] == .completeUntilFirstUserAuthentication)

        let restored = Dictionary(uniqueKeysWithValues: SavedSidebar.hosts(in: dest).map { ($0.id, $0) })
        #expect(restored[macId]?.thread("t-mac")?.title == "Migrated Mac thread")
        #expect(restored[corruptId] == nil, "hosts(in:) skips corrupt JSON without crashing")
        #expect(try inode(of: dest.appendingPathComponent("\(macId).sidebar.json")) == sidebarInode)
        #expect(try inode(of: dest.appendingPathComponent("\(macId).sqlite")) == dbInode)
        #expect(try inode(of: dest.appendingPathComponent("\(macId).sqlite-wal")) == walInode)
        #expect(try inode(of: dest.appendingPathComponent("\(macId).sqlite-shm")) == shmInode)
    }

    @Test func migrateFailureDeletesLegacyFolderAndStartsEmpty() async throws {
        let root = try tempDir("rename-fails")
        defer { try? FileManager.default.removeItem(at: root) }
        let legacy = root.appendingPathComponent("Caches/river-pilot-sync", isDirectory: true)
        let dest = root.appendingPathComponent("ApplicationSupport/river-pilot-sync", isDirectory: true)
        try FileManager.default.createDirectory(at: legacy, withIntermediateDirectories: true)

        let macRow = SidebarThread(
            thread: RiverPilotThread(id: "t-1", title: "Dropped on failed rename", position: 0),
            host: macId)
        SavedSidebar.save(hostState(id: macId, name: "Studio Mac", sidebarThreads: [macRow]), in: legacy, at: Date(timeIntervalSince1970: 100))
        await SavedSidebar.drain()
        try Data("sqlite-bytes".utf8).write(to: legacy.appendingPathComponent("\(macId).sqlite"))

        let recorder = RecordingFileManager()
        recorder.failMovingNames = ["river-pilot-sync"]
        SavedSidebar.migrate(from: legacy, to: dest, fileManager: recorder)
        try SavedSidebar.prepareDirectory(dest, fileManager: recorder)

        #expect(recorder.copiedNames.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: legacy.path))
        #expect(SavedSidebar.hosts(in: dest).isEmpty, "failed rename starts with an empty cache")
        #expect(!FileManager.default.fileExists(atPath: dest.appendingPathComponent("\(macId).sqlite").path))
    }

    @Test func migrateExclusionFailureAbortsRenameAndDeletesLegacyFolder() async throws {
        let root = try tempDir("exclude-fails")
        defer { try? FileManager.default.removeItem(at: root) }
        let legacy = root.appendingPathComponent("Caches/river-pilot-sync", isDirectory: true)
        let dest = root.appendingPathComponent("ApplicationSupport/river-pilot-sync", isDirectory: true)
        try FileManager.default.createDirectory(at: legacy, withIntermediateDirectories: true)

        let macRow = SidebarThread(
            thread: RiverPilotThread(id: "t-unexcluded", title: "Never move unexcluded", position: 0),
            host: macId)
        SavedSidebar.save(hostState(id: macId, name: "Studio Mac", sidebarThreads: [macRow]), in: legacy, at: Date(timeIntervalSince1970: 100))
        await SavedSidebar.drain()
        try Data("sqlite-bytes".utf8).write(to: legacy.appendingPathComponent("\(macId).sqlite"))

        let recorder = RecordingFileManager()
        SavedSidebar.migrate(from: legacy, to: dest, fileManager: recorder) { _ in
            throw CocoaError(.fileWriteNoPermission)
        }

        #expect(recorder.movedNames.isEmpty, "must never rename into Application Support when backup exclusion fails")
        #expect(!FileManager.default.fileExists(atPath: legacy.path), "legacy cache is removed best-effort on exclusion failure")
        #expect(!FileManager.default.fileExists(atPath: dest.path), "destination must not hold unexcluded migrated data")
    }

    @Test func rollbackThenReupgradeDeletesBothFoldersWithNoMixedHistory() async throws {
        let root = try tempDir("rollback-reupgrade")
        defer { try? FileManager.default.removeItem(at: root) }
        let legacy = root.appendingPathComponent("Caches/river-pilot-sync", isDirectory: true)
        let dest = root.appendingPathComponent("ApplicationSupport/river-pilot-sync", isDirectory: true)
        try FileManager.default.createDirectory(at: legacy, withIntermediateDirectories: true)
        try SavedSidebar.prepareDirectory(dest)

        // State in Application Support from before rollback: macId + forgotten vmId + old WAL.
        let preMac = SidebarThread(
            thread: RiverPilotThread(id: "t-old", title: "Before rollback", position: 0),
            host: macId)
        let preVm = SidebarThread(
            thread: RiverPilotThread(id: "t-vm", title: "Forgotten during rollback", position: 0),
            host: vmId)
        SavedSidebar.save(hostState(id: macId, name: "Studio Mac", sidebarThreads: [preMac]), in: dest, at: Date(timeIntervalSince1970: 100))
        SavedSidebar.save(hostState(id: vmId, name: "Build VM", sidebarThreads: [preVm]), in: dest, at: Date(timeIntervalSince1970: 100))
        await SavedSidebar.drain()
        try Data("old-mac-db".utf8).write(to: dest.appendingPathComponent("\(macId).sqlite"))
        try Data("old-mac-wal".utf8).write(to: dest.appendingPathComponent("\(macId).sqlite-wal"))

        // Older build ran during rollback: recreated Caches with a different SQLite history.
        let rollbackMac = SidebarThread(
            thread: RiverPilotThread(id: "t-new", title: "Updated during rollback", position: 0),
            host: macId)
        SavedSidebar.save(hostState(id: macId, name: "Studio Mac", sidebarThreads: [rollbackMac]), in: legacy, at: Date(timeIntervalSince1970: 200))
        await SavedSidebar.drain()
        try Data("newer-mac-db".utf8).write(to: legacy.appendingPathComponent("\(macId).sqlite"))

        // Re-upgrade sees both folders exist: never combines histories, drops both best-effort.
        let recorder = RecordingFileManager()
        SavedSidebar.migrate(from: legacy, to: dest, fileManager: recorder)
        try SavedSidebar.prepareDirectory(dest, fileManager: recorder)

        #expect(recorder.movedNames.isEmpty, "must not move files when destination already exists")
        #expect(recorder.copiedNames.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: legacy.path))
        #expect(SavedSidebar.hosts(in: dest).isEmpty, "rollback then re-upgrade starts cleanly empty")
        #expect(!FileManager.default.fileExists(atPath: dest.appendingPathComponent("\(macId).sqlite").path))
        #expect(!FileManager.default.fileExists(atPath: dest.appendingPathComponent("\(macId).sqlite-wal").path))
        #expect(!FileManager.default.fileExists(atPath: dest.appendingPathComponent("\(vmId).sidebar.json").path))

        // Next launch finds no legacy folder and preserves newly saved cache in dest.
        SavedSidebar.save(hostState(id: macId, name: "Studio Mac", sidebarThreads: [rollbackMac]), in: dest, at: Date(timeIntervalSince1970: 300))
        await SavedSidebar.drain()
        SavedSidebar.migrate(from: legacy, to: dest)
        #expect(SavedSidebar.hosts(in: dest).map(\.id) == [macId])
    }

    @Test func migrateSkipsMissingNonDirectoryAndSamePathCleanly() throws {
        let dest = try tempDir("dest-fallback")
        let missing = FileManager.default.temporaryDirectory.appendingPathComponent("rp-missing-\(UUID().uuidString)")
        let plainFile = FileManager.default.temporaryDirectory.appendingPathComponent("rp-file-\(UUID().uuidString)")
        try Data("plain file".utf8).write(to: plainFile)
        defer {
            try? FileManager.default.removeItem(at: dest)
            try? FileManager.default.removeItem(at: plainFile)
        }

        SavedSidebar.migrate(from: missing, to: dest)
        SavedSidebar.migrate(from: plainFile, to: dest)
        SavedSidebar.migrate(from: dest, to: dest)
        #expect(FileManager.default.fileExists(atPath: dest.path))
        #expect(FileManager.default.fileExists(atPath: plainFile.path))
        #expect(SavedSidebar.hosts(in: dest).isEmpty)
    }

    @Test func clearCacheAndForgetHostsCleanLeftoverLegacyCachesDirectory() async throws {
        let dest = try tempDir("active-cache")
        let legacy = try tempDir("legacy-leftover")
        defer {
            try? FileManager.default.removeItem(at: dest)
            try? FileManager.default.removeItem(at: legacy)
        }

        for id in [macId, vmId] {
            for name in ["\(id).sidebar.json", "\(id).sqlite", "\(id).sqlite-wal", "\(id).sqlite-shm"] {
                try Data("legacy".utf8).write(to: legacy.appendingPathComponent(name))
            }
        }
        let store = ThreadStore(
            relay: RelayClient(connector: ScriptedOpener(), timing: storeTiming),
            cacheDirectory: dest,
            legacyCacheDirectory: legacy)

        // Traversal host ID must never delete anything.
        store.forgetHosts(["../\(legacy.lastPathComponent)/\(vmId)"])
        await SavedSidebar.drain()
        #expect(FileManager.default.fileExists(atPath: legacy.appendingPathComponent("\(vmId).sqlite").path))

        // Forgetting macId cleans only macId's legacy files and keeps vmId's until cleared.
        store.forgetHosts([macId])
        await SavedSidebar.drain()
        for name in ["\(macId).sidebar.json", "\(macId).sqlite", "\(macId).sqlite-wal", "\(macId).sqlite-shm"] {
            #expect(!FileManager.default.fileExists(atPath: legacy.appendingPathComponent(name).path))
        }
        #expect(FileManager.default.fileExists(atPath: legacy.appendingPathComponent("\(vmId).sqlite").path))

        // clearCache removes the entire leftover legacy directory.
        try await store.clearCache()
        #expect(!FileManager.default.fileExists(atPath: legacy.path))

        // Forgetting the last remaining host in a legacy folder removes the now-empty folder too.
        try FileManager.default.createDirectory(at: legacy, withIntermediateDirectories: true)
        try Data("last".utf8).write(to: legacy.appendingPathComponent("\(vmId).sqlite"))
        store.forgetHosts([vmId])
        await SavedSidebar.drain()
        #expect(!FileManager.default.fileExists(atPath: legacy.path))
    }

    @Test func savePersistsSidebarWithoutTurnCacheCapsAndDeletesThreadsOnlyDaemons() async throws {
        let dir = try tempDir("save-nocaps")
        defer { try? FileManager.default.removeItem(at: dir) }

        let sidebarRow = SidebarThread(
            thread: RiverPilotThread(id: "t-no-sync", title: "No TurnCache daemon", position: 0, warp: "w-1"),
            host: macId)
        let noSyncHost = hostState(
            id: macId,
            name: "Studio Mac",
            sidebarThreads: [sidebarRow],
            warps: [Warp(id: "w-1", name: "Core", color: 1)],
            capabilities: Capabilities(sidebarOrder: true, sync: false, turns: false))

        let threadsOnlyHost = hostState(
            id: vmId,
            name: "Legacy VM",
            threads: [
                RiverPilotThread(id: "t-legacy-active", title: "Active legacy", placement: .active, position: 0),
                RiverPilotThread(id: "t-legacy-retired", title: "Retired legacy", placement: .retired, position: 1),
            ],
            sidebarThreads: nil,
            capabilities: nil)

        SavedSidebar.save(noSyncHost, in: dir, at: Date(timeIntervalSince1970: 500))
        SavedSidebar.save(threadsOnlyHost, in: dir, at: Date(timeIntervalSince1970: 600))
        await SavedSidebar.drain()

        let restored = Dictionary(uniqueKeysWithValues: SavedSidebar.hosts(in: dir).map { ($0.id, $0) })
        #expect(restored[macId]?.thread("t-no-sync")?.title == "No TurnCache daemon")
        #expect(restored[macId]?.warps.map(\.name) == ["Core"])
        #expect(restored[vmId]?.thread("t-legacy-active")?.title == "Active legacy")
        #expect(restored[vmId]?.thread("t-legacy-retired") == nil)

        // End-to-end deletion persistence on a threads-only daemon (no sidebarThreads, no sync/turns).
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = { frame in
            guard frame["call"]?.stringValue == "snapshot", let id = frame["id"] else { return nil }
            return [
                "type": "result",
                "host": .string(self.vmId),
                "id": id,
                "result": [
                    "threads": [
                        ["id": "t-keep", "title": "Keep me", "cwd": "/w", "model": "m", "placement": "active", "position": 0, "status": "idle", "unread": false],
                        ["id": "t-drop", "title": "Delete me", "cwd": "/w", "model": "m", "placement": "active", "position": 1, "status": "idle", "unread": false],
                    ],
                    "items": [],
                    "queued": [],
                    "alerts": [:],
                ],
            ]
        }
        opener.enqueue(socket)
        let store = ThreadStore(relay: RelayClient(connector: opener, timing: storeTiming), cacheDirectory: dir)
        store.start()
        #expect(await eventually { store.connection == .open })
        socket.deliver(["type": "hosts", "hosts": [["id": .string(vmId), "name": "Legacy VM", "protocol": 1, "version": "0.40.0"]]])
        try #require(await eventually { store.host(vmId)?.syncGeneration == 1 })
        await SavedSidebar.drain()

        // Delete one thread; saved sidebar updates without t-drop while keeping t-keep.
        socket.deliver([
            "type": "event", "host": .string(vmId), "event": "river-pilot-event",
            "payload": ["kind": "threadDeleted", "threadId": "t-drop", "deleted": true],
        ])
        #expect(await eventually { store.host(vmId)?.thread("t-drop") == nil })
        await SavedSidebar.drain()
        let afterFirstDelete = try #require(SavedSidebar.hosts(in: dir).first { $0.id == vmId })
        #expect(afterFirstDelete.thread("t-keep") != nil)
        #expect(afterFirstDelete.thread("t-drop") == nil)

        // Delete the final non-retired thread; stale saved sidebar file is removed.
        socket.deliver([
            "type": "event", "host": .string(vmId), "event": "river-pilot-event",
            "payload": ["kind": "threadDeleted", "threadId": "t-keep", "deleted": true],
        ])
        #expect(await eventually { store.host(vmId)?.thread("t-keep") == nil })
        await SavedSidebar.drain()
        #expect(!FileManager.default.fileExists(atPath: dir.appendingPathComponent("\(vmId).sidebar.json").path))
        store.stop()
    }
}
