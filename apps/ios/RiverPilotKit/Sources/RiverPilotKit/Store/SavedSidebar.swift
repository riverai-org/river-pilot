import Foundation

/// A host's thread list as last seen: its name and a `Snapshot` that holds
/// only `sidebarThreads`, `warps` and `capabilities`. Kept beside the host's
/// `TurnCache` file, so a launch lists threads before any connection.
struct SavedSidebar: Codable, Sendable {
    var name: String
    var seen: Date
    var snapshot: Snapshot

    private static let suffix = ".sidebar.json"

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
                return HostState(
                    id: id, name: saved.name, online: false, lastSeen: saved.seen, snapshot: saved.snapshot,
                    warps: saved.snapshot.warps ?? [], questionBatches: false, error: nil, syncGeneration: 0)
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

    /// Writes `host`'s list to `folder` when the host serves one and the
    /// `sync` and `turns` a `TurnCache` needs, and removes it otherwise, so
    /// a host that stopped serving them lists nothing it no longer shows.
    static func save(_ host: HostState, in folder: URL, at: Date) {
        guard UUID(uuidString: host.id) != nil, let snapshot = host.snapshot else { return }
        let file = folder.appendingPathComponent(host.id + suffix)
        guard let rows = snapshot.sidebarThreads, snapshot.capabilities?.sync == true, snapshot.capabilities?.turns == true
        else {
            writer.async {
                do {
                    try FileManager.default.removeItem(at: file)
                } catch CocoaError.fileNoSuchFile {
                } catch {
                    TurnCache.log.error("removing \(file.path, privacy: .public): \(String(describing: error), privacy: .public)")
                }
            }
            return
        }
        let saved = SavedSidebar(
            name: host.name, seen: at,
            snapshot: Snapshot(warps: host.warps, capabilities: snapshot.capabilities, sidebarThreads: rows))
        writer.async {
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
