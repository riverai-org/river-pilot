import Foundation

/// A host's thread list as last seen: its name and a `Snapshot` that holds
/// only `sidebarThreads`, `warps` and `capabilities`. Kept beside the host's
/// `TurnCache` file in non-purgeable Application Support storage (excluded from
/// backups), so a launch lists threads before any connection.
public struct SavedSidebar: Codable, Sendable {
    var name: String
    var seen: Date
    var snapshot: Snapshot
    enum Order: Codable, Sendable {
        case desktop
        case proxy([SidebarPosition], hubCopy: Bool)
    }
    var order: Order?

    private static let suffix = ".sidebar.json"
    private static let sqliteSuffix = ".sqlite"
    private static let sqliteCompanions = ["", "-wal", "-shm"]
    private static var protection: [FileAttributeKey: Any] {
        [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
    }

    private static func defaultExcludeFromBackup(_ folder: URL) throws {
        var target = folder
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try target.setResourceValues(values)
        target.removeAllCachedResourceValues()
        guard try target.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true else {
            throw CocoaError(.fileWriteUnknown)
        }
    }

    private static func protectAndExclude(
        _ folder: URL,
        fileManager: FileManager,
        excludeFromBackup: (URL) throws -> Void
    ) throws {
        try fileManager.setAttributes(protection, ofItemAtPath: folder.path)
        try excludeFromBackup(folder)
    }

    /// Creates `folder` with first-unlock file protection and excludes it from backups.
    public static func prepareDirectory(_ folder: URL, fileManager: FileManager = .default) throws {
        try fileManager.createDirectory(at: folder, withIntermediateDirectories: true, attributes: protection)
        try protectAndExclude(folder, fileManager: fileManager, excludeFromBackup: defaultExcludeFromBackup)
    }

    /// Moves the legacy `Caches/river-pilot-sync` folder to `folder` in one atomic
    /// same-volume directory rename when `folder` does not yet exist. First-unlock
    /// protection and backup exclusion are applied and verified on `legacyFolder`
    /// *before* the rename so unexcluded cache files never enter Application Support.
    /// If `folder` already exists (for example after a rollback and re-upgrade) or
    /// exclusion/rename fails, deletes both cache folders best-effort so the app
    /// starts with an empty cache and never mixes files across histories.
    public static func migrate(from legacyFolder: URL, to folder: URL, fileManager: FileManager = .default) {
        migrate(
            from: legacyFolder,
            to: folder,
            fileManager: fileManager,
            excludeFromBackup: defaultExcludeFromBackup)
    }

    static func migrate(
        from legacyFolder: URL,
        to folder: URL,
        fileManager: FileManager = .default,
        excludeFromBackup: (URL) throws -> Void
    ) {
        guard legacyFolder.resolvingSymlinksInPath().standardizedFileURL
            != folder.resolvingSymlinksInPath().standardizedFileURL
        else { return }
        var isDir: ObjCBool = false
        guard fileManager.fileExists(atPath: legacyFolder.path, isDirectory: &isDir), isDir.boolValue else {
            return
        }
        if !fileManager.fileExists(atPath: folder.path) {
            do {
                try protectAndExclude(legacyFolder, fileManager: fileManager, excludeFromBackup: excludeFromBackup)
                try fileManager.createDirectory(
                    at: folder.deletingLastPathComponent(),
                    withIntermediateDirectories: true)
                try fileManager.moveItem(at: legacyFolder, to: folder)
                return
            } catch {
                TurnCache.log.error(
                    "migrating legacy cache folder \(legacyFolder.path, privacy: .public): \(String(describing: error), privacy: .public)"
                )
            }
        }
        try? fileManager.removeItem(at: folder)
        removeLegacyDirectory(legacyFolder, fileManager: fileManager)
    }

    /// Removes one forgotten host's leftover cache files from `legacyFolder`, and removes
    /// `legacyFolder` itself if nothing remains.
    static func removeLegacyHost(_ hostId: String, in legacyFolder: URL) {
        guard UUID(uuidString: hostId) != nil else { return }
        let fm = FileManager.default
        var isDir: ObjCBool = false
        guard fm.fileExists(atPath: legacyFolder.path, isDirectory: &isDir), isDir.boolValue else { return }
        let files = [hostId + suffix] + sqliteCompanions.map { "\(hostId)\(sqliteSuffix)\($0)" }
        for name in files {
            try? fm.removeItem(at: legacyFolder.appendingPathComponent(name))
        }
        if let remaining = try? fm.contentsOfDirectory(atPath: legacyFolder.path), remaining.isEmpty {
            try? fm.removeItem(at: legacyFolder)
        }
    }

    /// Removes the entire legacy cache directory if it exists as a directory,
    /// propagating errors other than `fileNoSuchFile` so `clearCache()` never
    /// reports false success when legacy data remains on disk.
    static func removeLegacyDirectoryThrowing(_ legacyFolder: URL, fileManager: FileManager = .default) throws {
        var isDir: ObjCBool = false
        guard fileManager.fileExists(atPath: legacyFolder.path, isDirectory: &isDir), isDir.boolValue else {
            return
        }
        do {
            try fileManager.removeItem(at: legacyFolder)
        } catch CocoaError.fileNoSuchFile {
        }
    }

    /// Best-effort removal of the legacy cache directory.
    static func removeLegacyDirectory(_ legacyFolder: URL, fileManager: FileManager = .default) {
        do {
            try removeLegacyDirectoryThrowing(legacyFolder, fileManager: fileManager)
        } catch {
            TurnCache.log.error("removing legacy cache folder \(legacyFolder.path, privacy: .public): \(String(describing: error), privacy: .public)")
        }
    }

    /// Every host saved in `folder`, offline and with no live snapshot yet.
    static func hosts(in folder: URL) -> [HostState] {
        let names: [String]
        do {
            names = try FileManager.default.contentsOfDirectory(atPath: folder.path)
        } catch {
            TurnCache.log.error("listing saved sidebars in \(folder.path, privacy: .public): \(String(describing: error), privacy: .public)")
            return []
        }
        return names.sorted().compactMap { name in
            guard name.hasSuffix(suffix) else { return nil }
            let id = String(name.dropLast(suffix.count))
            guard UUID(uuidString: id) != nil else { return nil }
            do {
                let saved = try JSONCoding.decoder.decode(Self.self, from: Data(contentsOf: folder.appendingPathComponent(name)))
                var host = HostState(
                    id: id, name: saved.name, online: false, lastSeen: saved.seen, snapshot: saved.snapshot,
                    warps: saved.snapshot.warps ?? [])
                switch saved.order {
                case .desktop: break
                case .proxy(let positions, let hubCopy):
                    host.savedOrder = positions
                    host.hubCopy = hubCopy
                case nil:
                    // Older caches made sidebar rows from owner-only snapshots too. Only
                    // a row from another computer proves this was a desktop's layout:
                    // an away copy could have kept the desktop's capabilities.
                    if saved.snapshot.sidebarThreads?.contains(where: { $0.host != id }) != true {
                        host.savedOrder = []
                    }
                }
                return host
            } catch {
                TurnCache.log.error("reading the saved sidebar \(name, privacy: .public): \(String(describing: error), privacy: .public)")
                return nil
            }
        }
    }

    /// Writes, in call order and off the caller's thread.
    static let writer = DispatchQueue(label: "ai.river.pilot.saved-sidebar")

    /// Returns once every write asked for before it has finished.
    static func drain() async {
        await withCheckedContinuation { done in writer.async { done.resume() } }
    }

    /// A desktop may order other computers' threads even when it owns none.
    /// Distinguish rows made from owner-only snapshots from a desktop's own sidebar.
    static func save(_ host: HostState, in folder: URL, at: Date) {
        guard UUID(uuidString: host.id) != nil, let snapshot = host.snapshot else { return }
        let hostId = host.id
        let hostName = host.name
        let warps = host.warps
        let savedOrder = host.savedOrder
        let hubCopy = host.hubCopy
        let hasSidebarOrder = host.hasSidebarOrder
        let file = folder.appendingPathComponent(host.id + suffix)
        // Build `rows` and serialize off `@MainActor` so large thread snapshots never hitch the UI.
        writer.async {
            let rows: [SidebarThread]
            let order: Order
            if let sidebar = snapshot.sidebarThreads {
                rows = sidebar
                order = savedOrder.map { .proxy($0, hubCopy: hubCopy) } ?? .desktop
            } else {
                rows = snapshot.threads.filter { $0.placement != .retired }.map { SidebarThread(thread: $0, host: hostId) }
                guard !rows.isEmpty || hasSidebarOrder else {
                    do {
                        try FileManager.default.removeItem(at: file)
                    } catch CocoaError.fileNoSuchFile {
                    } catch {
                        TurnCache.log.error("removing \(file.path, privacy: .public): \(String(describing: error), privacy: .public)")
                    }
                    return
                }
                order = .proxy(savedOrder ?? [], hubCopy: hubCopy)
            }
            let saved = SavedSidebar(
                name: hostName, seen: at,
                snapshot: Snapshot(warps: warps, capabilities: snapshot.capabilities, sidebarThreads: rows),
                order: order)
            do {
                try JSONCoding.encoder.encode(saved).write(
                    to: file, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            } catch {
                TurnCache.log.error("saving \(file.path, privacy: .public): \(String(describing: error), privacy: .public)")
            }
        }
    }

    /// Removes `hostId`'s saved sidebar on the writer queue so a queued save
    /// cannot recreate it after deletion.
    static func delete(hostId: String, in folder: URL) {
        guard UUID(uuidString: hostId) != nil else { return }
        let file = folder.appendingPathComponent(hostId + suffix)
        writer.async {
            do {
                try FileManager.default.removeItem(at: file)
            } catch CocoaError.fileNoSuchFile {
            } catch {
                TurnCache.log.error("removing \(file.path, privacy: .public): \(String(describing: error), privacy: .public)")
            }
        }
    }
}
