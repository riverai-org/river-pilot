import Foundation

public struct SidebarThread: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var host: String
    /// Optional display name of the owning host; omitted by current daemons until a future daemon release populates it.
    public var hostName: String?
    public var title: String
    public var placement: Placement
    public var position: Int?
    public var role: ThreadRole?
    public var delegation: String?
    public var lastUsedAt: String?
    public var sidebarPending: Bool?
    public var warp: String?
    public var parent: String?
    public var status: ThreadStatus
    public var unread: Bool
    public var compacting: Bool?
    public var indicator: ThreadIndicator?
    public var delegate: Bool?

    public init(thread: RiverPilotThread, host: String, hostName: String? = nil) {
        id = thread.id
        self.host = host
        self.hostName = hostName
        title = thread.title
        placement = thread.placement
        position = thread.position
        role = thread.role
        delegation = thread.delegation
        lastUsedAt = thread.lastUsedAt
        sidebarPending = thread.sidebarPending
        warp = thread.warp
        parent = thread.parent
        status = thread.status
        unread = thread.unread
        compacting = thread.compacting
        indicator = thread.indicator
        delegate = thread.delegate
    }

    public var thread: RiverPilotThread {
        var row = RiverPilotThread(
            id: id, title: title, placement: placement, position: position, lastUsedAt: lastUsedAt, status: status,
            unread: unread, warp: warp, parent: parent, compacting: compacting)
        row.role = role
        row.delegation = delegation
        row.sidebarPending = sidebarPending
        row.indicator = indicator
        row.delegate = delegate
        return row
    }
}

public struct SidebarUpdate: Codable, Hashable, Sendable {
    public var id: String
    public var thread: SidebarThread?
    public var removed: Bool?
    public var deleted: Bool?
    public var status: ThreadStatus?
    public var compacting: Bool?

    public init(
        id: String, thread: SidebarThread? = nil, removed: Bool? = nil, deleted: Bool? = nil,
        status: ThreadStatus? = nil, compacting: Bool? = nil
    ) {
        self.id = id
        self.thread = thread
        self.removed = removed
        self.deleted = deleted
        self.status = status
        self.compacting = compacting
    }
}

public enum SidebarReducer {
    public static func apply(_ initial: Snapshot, event: RuntimeEvent) -> Snapshot {
        guard let updates = event.sidebar, !updates.isEmpty, var list = initial.sidebarThreads else { return initial }
        // Fast path when every update modifies an existing entry in place without adding/removing IDs.
        var needsFullRebuild = false
        var changedAny = false
        for update in updates {
            if update.removed == true || update.deleted == true {
                needsFullRebuild = true
                break
            }
            if let incoming = update.thread, incoming.id == update.id {
                if incoming.placement == .retired {
                    needsFullRebuild = true
                    break
                }
                if let idx = list.firstIndex(where: { $0.id == update.id }) {
                    if list[idx] != incoming {
                        list[idx] = incoming
                        changedAny = true
                    }
                } else {
                    needsFullRebuild = true
                    break
                }
            } else if let idx = list.firstIndex(where: { $0.id == update.id }) {
                var thread = list[idx]
                if let status = update.status {
                    thread.status = status
                    if status.endsTurn { thread.compacting = false }
                }
                if let compacting = update.compacting { thread.compacting = compacting }
                if thread != list[idx] {
                    list[idx] = thread
                    changedAny = true
                }
            }
        }
        if !needsFullRebuild {
            guard changedAny else { return initial }
            var state = initial
            state.sidebarThreads = list
            return state
        }

        var threads = Dictionary(currentPairs(initial.sidebarThreads ?? []), uniquingKeysWith: { first, _ in first })
        for update in updates {
            if update.removed == true || update.deleted == true {
                threads[update.id] = nil
            } else if let thread = update.thread, thread.id == update.id {
                threads[update.id] = thread.placement == .retired ? nil : thread
            } else if var thread = threads[update.id] {
                if let status = update.status {
                    thread.status = status
                    if status.endsTurn { thread.compacting = false }
                }
                if let compacting = update.compacting { thread.compacting = compacting }
                threads[update.id] = thread
            }
        }
        var state = initial
        state.sidebarThreads = threads.values.sorted { $0.id < $1.id }
        return state
    }

    private static func currentPairs(_ list: [SidebarThread]) -> [(String, SidebarThread)] {
        list.map { ($0.id, $0) }
    }
}

public enum SidebarOrdering {
    public static func threads(on host: HostState) -> [RiverPilotThread] {
        ThreadGrouping.byWarp(hosts: [host], orderingHost: host.id).flatMap(\.rows).map(\.thread)
    }
}
