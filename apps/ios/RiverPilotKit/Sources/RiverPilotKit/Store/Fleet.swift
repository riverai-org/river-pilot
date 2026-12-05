import Foundation

/// Where a thread stands, as the root header's bar counts it:
/// the most pressing state that applies, read from its status, its pending
/// requests and its alerts.
public enum FleetState: Int, CaseIterable, Comparable, Sendable {
    /// A question, an approval or an alert waits on the user.
    case needsYou
    /// The turn failed or lost its connection.
    case stopped
    /// A turn is running or compacting, or waits on its subthreads.
    case working
    /// Idle with a reply the user has not read.
    case finished
    /// Everything else, a thread the user stopped included.
    case quiet

    public static func < (lhs: Self, rhs: Self) -> Bool { lhs.rawValue < rhs.rawValue }

    public init(_ thread: RiverPilotThread, needsYou: Bool) {
        if needsYou || thread.status == .waiting {
            self = .needsYou
        } else if thread.status == .failed || thread.status == .disconnected {
            self = .stopped
        } else if thread.status.isBusy || thread.compacting == true {
            self = .working
        } else if thread.unread {
            self = .finished
        } else {
            self = .quiet
        }
    }
}

/// One thread with its owner and what waits on the user in it.
public struct FleetThread: Identifiable, Hashable, Sendable {
    public let hostId: String
    public let hostName: String
    public let thread: RiverPilotThread
    /// Its pending questions and approvals, oldest first.
    public let requests: [Item]
    public let alerts: Int
    public let warpName: String?
    public let warpColor: Int?
    /// Its subthreads with a turn running.
    public let runningChildren: Int
    /// Its tool calls' names by call ID, to say which tool runs.
    public let toolNames: [String: String]

    public init(
        hostId: String, hostName: String, thread: RiverPilotThread, requests: [Item] = [], alerts: Int = 0,
        warpName: String? = nil, warpColor: Int? = nil, runningChildren: Int = 0, toolNames: [String: String] = [:]
    ) {
        self.hostId = hostId
        self.hostName = hostName
        self.thread = thread
        self.requests = requests
        self.alerts = alerts
        self.warpName = warpName
        self.warpColor = warpColor
        self.runningChildren = runningChildren
        self.toolNames = toolNames
    }

    public var id: String { "\(hostId)/\(thread.id)" }
    public var key: ThreadKey { ThreadKey(host: hostId, thread: thread.id) }
    public var state: FleetState { FleetState(thread, needsYou: !requests.isEmpty || alerts > 0) }
    public var activity: ThreadActivity {
        ThreadActivity(
            thread: thread, requests: requests, alerts: alerts, runningChildren: runningChildren, toolNames: toolNames)
    }
}

/// How many threads are in each state.
public struct FleetCount: Hashable, Sendable {
    private var counts: [FleetState: Int] = [:]

    public init(_ threads: [FleetThread] = []) {
        for thread in threads { counts[thread.state, default: 0] += 1 }
    }

    public subscript(state: FleetState) -> Int {
        get { counts[state] ?? 0 }
        set { counts[state] = newValue }
    }

    public var total: Int { counts.values.reduce(0, +) }
}

public enum Fleet {
    /// The thread that acts for the user, as the desktop finds it: the one
    /// marked as a delegate and not retired. The preferred host, the Mac the
    /// app shows, goes first; then the others, in order.
    public static func chief(hosts: [HostState], preferring preferred: String? = nil) -> ThreadKey? {
        let ordered = hosts.sorted { ($0.id == preferred ? 0 : 1, $0.id) < ($1.id == preferred ? 0 : 1, $1.id) }
        for host in ordered {
            if let thread = host.snapshot?.threads.first(where: { $0.delegate == true && $0.placement != .retired }) {
                return ThreadKey(host: host.id, thread: thread.id)
            }
        }
        return nil
    }

    /// Every thread each host owns, counted once, by its owner: the active
    /// list, and a backlog thread only while something in it waits on the
    /// user. `backlog` adds every backlog thread, for search. The order is
    /// the hosts', then each desktop's sidebar order.
    public static func threads(hosts: [HostState], backlog: Bool = false) -> [FleetThread] {
        hosts.sorted { $0.id < $1.id }.flatMap { host -> [FleetThread] in
            guard let snapshot = host.snapshot else { return [] }
            let own =
                snapshot.threads.isEmpty
                ? (snapshot.sidebarThreads ?? []).filter { $0.host == host.id }.map(\.thread)
                : snapshot.threads
            let requests = Dictionary(grouping: snapshot.items.filter(\.isPendingRequest), by: \.threadId)
            let tools = Dictionary(grouping: snapshot.items.filter { $0.tool != nil }, by: \.threadId)
            // The host's warps, which a live `river-pilot-warps` event updates; the snapshot's are as it was taken.
            let warps = Dictionary(host.warps.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            var running: [String: Int] = [:]
            for thread in own where thread.status.isBusy {
                if let parent = thread.parent { running[parent, default: 0] += 1 }
            }
            return own.sorted(by: sidebarOrder).compactMap { thread in
                let waiting = (requests[thread.id] ?? []).sorted { ($0.at ?? "") < ($1.at ?? "") }
                let alerts = snapshot.alerts[thread.id] ?? 0
                switch thread.placement {
                case .active: break
                case .backlog: guard backlog || !waiting.isEmpty || alerts > 0 else { return nil }
                case .retired: return nil
                }
                let warp = thread.warp.flatMap { warps[$0] }
                return FleetThread(
                    hostId: host.id, hostName: host.name, thread: thread, requests: waiting, alerts: alerts,
                    warpName: warp?.name, warpColor: warp?.color, runningChildren: running[thread.id] ?? 0,
                    toolNames: ThreadActivity.toolNames(tools[thread.id] ?? []))
            }
        }
    }

    private static func sidebarOrder(_ lhs: RiverPilotThread, _ rhs: RiverPilotThread) -> Bool {
        if lhs.placement != rhs.placement { return lhs.placement == .active }
        if lhs.position != rhs.position { return lhs.position < rhs.position }
        return lhs.id < rhs.id
    }
}

enum ISODate {
    static func parse(_ text: String?) -> Date? {
        guard let text, !text.isEmpty else { return nil }
        return (try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(text))
            ?? (try? Date.ISO8601FormatStyle().parse(text))
    }
}

extension Item {
    /// When the item was made, if it says.
    public var date: Date? { ISODate.parse(at) }
}

extension RiverPilotThread {
    /// When the thread was last used, if its row says.
    public var lastUsed: Date? { ISODate.parse(lastUsedAt) }
}
