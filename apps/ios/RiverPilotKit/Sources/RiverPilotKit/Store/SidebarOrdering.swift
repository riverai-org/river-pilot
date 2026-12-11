import Foundation

public struct SidebarThread: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var host: String
    /// Optional display name of the owning host; omitted by current daemons until a future daemon release populates it.
    public var hostName: String?
    public var title: String
    public var placement: Placement
    public var position: Int
    public var warp: String?
    public var parent: String?
    public var status: ThreadStatus
    public var unread: Bool
    public var compacting: Bool?

    public init(thread: RiverPilotThread, host: String, hostName: String? = nil) {
        id = thread.id
        self.host = host
        self.hostName = hostName
        title = thread.title
        placement = thread.placement
        position = thread.position
        warp = thread.warp
        parent = thread.parent
        status = thread.status
        unread = thread.unread
        compacting = thread.compacting
    }

    public var thread: RiverPilotThread {
        RiverPilotThread(
            id: id, title: title, placement: placement, position: position, status: status,
            unread: unread, warp: warp, parent: parent, compacting: compacting)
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
        guard let updates = event.sidebar, let current = initial.sidebarThreads else { return initial }
        var threads = Dictionary(current.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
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
}

public enum SidebarOrdering {
    public static func threads(on host: HostState) -> [RiverPilotThread] {
        let threads = host.snapshot?.sidebarThreads?.map(\.thread) ?? host.snapshot?.threads ?? []
        return threads.filter { $0.placement != .retired }.sorted {
            if $0.placement != $1.placement { return $0.placement == .active }
            if $0.position != $1.position { return $0.position < $1.position }
            return $0.id < $1.id
        }
    }
}
