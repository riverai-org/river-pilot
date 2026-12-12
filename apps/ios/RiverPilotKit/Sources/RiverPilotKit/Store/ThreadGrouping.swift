import Foundation

/// Why a thread wants the user's eyes, from most to least pressing.
public enum Attention: Int, Comparable, Sendable, CaseIterable {
    case waiting, running, unread, idle

    public static func < (lhs: Attention, rhs: Attention) -> Bool { lhs.rawValue < rhs.rawValue }

    public var label: String {
        switch self {
        case .waiting: "Waiting"
        case .running: "Running"
        case .unread: "Unread"
        case .idle: "Idle"
        }
    }
}

public struct ThreadRow: Identifiable, Hashable, Sendable {
    public var hostId: String
    public var hostName: String
    public var hostOnline: Bool
    public var thread: RiverPilotThread
    public var attention: Attention
    public var warpName: String?

    public init(hostId: String, hostName: String, hostOnline: Bool, thread: RiverPilotThread, attention: Attention, warpName: String? = nil) {
        self.hostId = hostId
        self.hostName = hostName
        self.hostOnline = hostOnline
        self.thread = thread
        self.attention = attention
        self.warpName = warpName
    }

    public var id: String { "\(hostId)/\(thread.id)" }
}

public struct WarpSection: Identifiable, Hashable, Sendable {
    public var id: String
    public var hostId: String
    public var warpId: String?
    public var placement: Placement
    public var title: String
    public var color: Int?
    public var rows: [ThreadRow]
}

public enum ThreadGrouping {
    /// An alert waits on the user as a question does, as on the desktop.
    public static func attention(_ thread: RiverPilotThread, items: [Item], alerts: Int = 0) -> Attention {
        if thread.status == .waiting || alerts > 0 || items.contains(where: { $0.threadId == thread.id && $0.isPendingRequest }) {
            return .waiting
        }
        if thread.status.isBusy || thread.compacting == true { return .running }
        if thread.unread { return .unread }
        return .idle
    }

    /// Each desktop owns its sidebar order, including positions of replicated threads.
    public static func byWarp(hosts: [HostState], orderingHost: String? = nil, placement: Placement? = nil) -> [WarpSection] {
        let owners = Dictionary(hosts.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var result: [WarpSection] = []
        var rowsBySection: [String: [ThreadRow]] = [:]
        // A sidebar row carries no last-used time; the owner's full snapshot
        // does, and folding quiet threads needs it.
        var lastUsed: [String: [String: String]] = [:]
        func lastUsedAt(_ id: String, owner: String) -> String? {
            if lastUsed[owner] == nil {
                lastUsed[owner] = Dictionary(
                    (owners[owner]?.snapshot?.threads ?? []).compactMap { thread in thread.lastUsedAt.map { (thread.id, $0) } },
                    uniquingKeysWith: { first, _ in first })
            }
            return lastUsed[owner]?[id]
        }
        for host in hosts.sorted(by: { $0.id < $1.id }) where orderingHost == nil || host.id == orderingHost {
            guard let snapshot = host.snapshot else { continue }
            let warps = Dictionary(host.warps.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            let sidebar = Dictionary((snapshot.sidebarThreads ?? []).map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            let threads = SidebarOrdering.threads(on: host).filter { placement == nil || $0.placement == placement }
            let byId = Dictionary(threads.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            // Threads in no warp share one section with the unwarped threads
            // right before them; a family stays in its root's section.
            var looseSection: [String: String] = [:]
            var run: (key: String, placement: Placement)?
            for thread in threads {
                let warp = thread.warp.flatMap { warps[$0] }
                var root = thread
                var visited: Set<String> = [root.id]
                while let parent = root.parent.flatMap({ byId[$0] }), visited.insert(parent.id).inserted { root = parent }
                let key: String
                if let warpId = thread.warp {
                    key = "\(host.id)/\(thread.placement.rawValue)/\(warpId)"
                    run = nil
                } else {
                    let joined = run.flatMap { $0.placement == thread.placement ? $0.key : nil }
                    key = looseSection[root.id] ?? joined ?? "\(host.id)/\(thread.placement.rawValue)/\(root.id)"
                    looseSection[root.id] = key
                    run = (key, thread.placement)
                }
                let ownerId = sidebar[thread.id]?.host ?? host.id
                let owner = owners[ownerId]
                let sidebarHostName = sidebar[thread.id]?.hostName
                    .map(AnyPairingLink.sanitizedPromptName)
                    .flatMap { $0.isEmpty ? nil : $0 }
                var thread = thread
                if thread.lastUsedAt == nil {
                    thread.lastUsedAt = lastUsedAt(thread.id, owner: ownerId) ?? lastUsedAt(thread.id, owner: host.id)
                }
                let row = ThreadRow(
                    hostId: ownerId, hostName: owner?.name ?? sidebarHostName ?? ownerId, hostOnline: owner?.online == true, thread: thread,
                    attention: attention(thread, items: owner?.snapshot?.items ?? [], alerts: owner?.snapshot?.alerts[thread.id] ?? 0),
                    warpName: warp?.name)
                if rowsBySection[key] == nil {
                    result.append(WarpSection(
                        id: key, hostId: host.id, warpId: thread.warp, placement: thread.placement,
                        title: warp?.name ?? (thread.warp == nil ? "Threads" : "Warp"), color: warp?.color, rows: []))
                }
                rowsBySection[key, default: []].append(row)
            }
        }
        for index in result.indices {
            result[index].rows = familyOrder(rowsBySection[result[index].id] ?? [])
        }
        return result
    }

    private static func familyOrder(_ rows: [ThreadRow]) -> [ThreadRow] {
        let byId = Dictionary(rows.map { ($0.thread.id, $0) }, uniquingKeysWith: { first, _ in first })
        var children: [String: [ThreadRow]] = [:]
        for row in rows {
            if let parent = row.thread.parent { children[parent, default: []].append(row) }
        }
        var emitted: Set<String> = []
        var result: [ThreadRow] = []
        for row in rows {
            var root = row
            var ancestors: Set<String> = [root.thread.id]
            while let parent = root.thread.parent.flatMap({ byId[$0] }), ancestors.insert(parent.thread.id).inserted {
                root = parent
            }
            var pending = [root]
            while let member = pending.popLast() {
                guard emitted.insert(member.thread.id).inserted else { continue }
                result.append(member)
                pending.append(contentsOf: (children[member.thread.id] ?? []).reversed())
            }
        }
        return result
    }

    public static func timeAgo(since: Date, now: Date) -> String {
        let minutes = Int(now.timeIntervalSince(since) / 60)
        if minutes < 1 { return "just now" }
        if minutes < 60 { return "\(minutes)m ago" }
        let hours = minutes / 60
        return hours < 24 ? "\(hours)h ago" : "\(hours / 24)d ago"
    }
}

/// Resolves whether a thread's owning host is unpaired and extracts a safe display name for it.
public enum ThreadHostAvailability {
    /// Whether `hostId` belongs to a computer not paired with (and not advertised to) this phone.
    ///
    /// A host present in `hosts` (online, syncing, or cached) or in `pairedHostIds` is known/paired,
    /// never unpaired: while a paired host is temporarily offline or reconnecting, callers keep the
    /// waiting/offline state instead of claiming it is not paired. When `pairedHostIds` is empty
    /// (single-relay test harnesses), a missing host is treated as unpaired only once the relay is
    /// open and another host has delivered its snapshot.
    public static func isUnpairedHost(
        hostId: String,
        hosts: [HostState],
        pairedHostIds: Set<String>,
        connection: ConnectionState
    ) -> Bool {
        if hosts.contains(where: { $0.id == hostId }) { return false }
        if pairedHostIds.contains(hostId) { return false }
        if !pairedHostIds.isEmpty { return true }
        return connection == .open && hosts.contains { $0.online && $0.snapshot != nil }
    }

    /// Display name for `hostId` from live host state, a saved pairing, or optional sidebar host
    /// metadata (`SidebarThread.hostName`, which current daemons do not yet emit), sanitized for
    /// display. Returns `nil` when only a raw host ID is known so callers fall back to "another
    /// computer" rather than exposing a UUID.
    public static func ownerHostName(
        hostId: String,
        threadId: String? = nil,
        hosts: [HostState],
        pairedName: String? = nil
    ) -> String? {
        func clean(_ raw: String?) -> String? {
            guard let raw else { return nil }
            let sanitized = AnyPairingLink.sanitizedPromptName(raw)
            return sanitized.isEmpty ? nil : sanitized
        }
        if let name = clean(hosts.first(where: { $0.id == hostId })?.name) { return name }
        if let name = clean(pairedName) { return name }
        if let threadId {
            for host in hosts {
                if let row = host.snapshot?.sidebarThreads?.first(where: { $0.id == threadId && $0.host == hostId }),
                    let name = clean(row.hostName)
                {
                    return name
                }
            }
        }
        for host in hosts {
            if let rows = host.snapshot?.sidebarThreads {
                for row in rows where row.host == hostId {
                    if let name = clean(row.hostName) { return name }
                }
            }
        }
        return nil
    }

    /// Title for `threadId` from any known host's snapshot or sidebar rows.
    public static func threadTitle(threadId: String, hosts: [HostState]) -> String? {
        for host in hosts {
            if let title = host.snapshot?.titles[threadId], !title.isEmpty { return title }
            if let title = host.snapshot?.sidebarThreads?.first(where: { $0.id == threadId })?.title, !title.isEmpty {
                return title
            }
        }
        return nil
    }
}

/// A message the phone sent that the host has not yet echoed back.
public struct PendingSend: Identifiable, Hashable, Sendable, Codable {
    public var item: Item
    public var error: String?
    /// The command that carries the send to a host that lists `commands`,
    /// kept in the `Outbox` until the host answers it.
    public var command: SendCommand?
    /// Its command went to the host at least once, so its outcome may be
    /// unknown.
    public var attempted = false
    /// An earlier build sent this command as `queue` before this build saw
    /// it. Its command goes again exactly as it went then, so a host that
    /// matches receipts exactly answers it; a host that steers every phone
    /// send steers it all the same. Every other send steers.
    public var sentAsQueue = false
    public var id: String { item.id }

    public init(item: Item, error: String? = nil, command: SendCommand? = nil) {
        self.item = item
        self.error = error
        self.command = command
    }

    private enum CodingKeys: String, CodingKey {
        case item, error, command, attempted, delivery
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        item = try container.decode(Item.self, forKey: .item)
        error = try container.decodeIfPresent(String.self, forKey: .error)
        command = try container.decodeIfPresent(SendCommand.self, forKey: .command)
        attempted = try container.decodeIfPresent(Bool.self, forKey: .attempted) ?? false
        let delivery = try container.decodeIfPresent(String.self, forKey: .delivery)
        sentAsQueue = command != nil && attempted && delivery != "steer"
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(item, forKey: .item)
        try container.encodeIfPresent(error, forKey: .error)
        try container.encodeIfPresent(command, forKey: .command)
        try container.encode(attempted, forKey: .attempted)
        try container.encode(sentAsQueue ? "queue" : "steer", forKey: .delivery)
    }
}

/// A send's command: an id the phone made and when the user asked. Every
/// repeat carries the same one, so the host runs the send once.
public struct SendCommand: Codable, Hashable, Sendable {
    public var id: String
    public var at: Date

    /// How long the host accepts a command after `at`.
    public static let lifetime: TimeInterval = 24 * 60 * 60
    /// How a host's receipt answers a repeat of a command it is still running (`core/src/receipts.rs`).
    static let stillInProgress = "command still in progress"
}

extension PendingSend {
    /// Drops sends the transcript or queue now carries.
    public static func undelivered(_ pending: [PendingSend], items: [Item], queued: [QueuedMessage]) -> [PendingSend] {
        guard !pending.isEmpty else { return pending }
        let received = Set(items.map(\.id))
        let enqueued = Set(queued.map(\.id))
        let remaining = pending.filter { !received.contains($0.item.id) && !enqueued.contains($0.item.id) }
        return remaining.count == pending.count ? pending : remaining
    }
}
