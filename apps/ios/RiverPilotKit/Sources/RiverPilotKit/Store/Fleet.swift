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
    public fileprivate(set) var childWork: ChildWork?
    /// Its tool calls' names by call ID, to say which tool runs.
    public let toolNames: [String: String]
    /// The last message its agent sent the user while this phone listened.
    public let notice: ThreadNotice?

    public init(
        hostId: String, hostName: String, thread: RiverPilotThread, requests: [Item] = [], alerts: Int = 0,
        warpName: String? = nil, warpColor: Int? = nil, runningChildren: Int = 0, toolNames: [String: String] = [:],
        notice: ThreadNotice? = nil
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
        self.notice = notice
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

    /// Fast O(N) count of active/backlog threads waiting on the user, avoiding `ownedThreads`
    /// dictionary/sorting/activity allocations on every `TabDock` render.
    public static func waitingThreadCount(hosts: [HostState]) -> Int {
        var total = 0
        for host in hosts {
            guard let snapshot = host.snapshot else { continue }
            let own = snapshot.threads.isEmpty
                ? (snapshot.sidebarThreads ?? []).filter { $0.host == host.id }.map(\.thread)
                : snapshot.threads
            var pendingThreadIds: Set<String> = []
            for item in snapshot.items where item.isPendingRequest {
                pendingThreadIds.insert(item.threadId)
            }
            for thread in own where thread.placement != .retired {
                let hasPending = pendingThreadIds.contains(thread.id)
                let alerts = snapshot.alerts[thread.id] ?? 0
                if thread.placement == .backlog, !hasPending, alerts <= 0 { continue }
                if hasPending || alerts > 0 || thread.status == .waiting {
                    total += 1
                }
            }
        }
        return total
    }

    /// Every thread each host owns, counted once, by its owner: the active
    /// list, and a backlog thread only while something in it waits on the
    /// user. `backlog` adds every backlog thread, for search.
    public static func ownedThreads(hosts: [HostState], backlog: Bool = false) -> [FleetThread] {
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
            return own.compactMap { thread in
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
                    toolNames: ThreadActivity.toolNames(tools[thread.id] ?? []), notice: snapshot.notices?[thread.id])
            }
        }
    }

    /// Apply the sidebar order only for lists, not for lookups or counts.
    public static func threads(
        hosts: [HostState], backlog: Bool = false, orderingHost: String? = nil, preferredOrderingHost: String? = nil, liveHosts: Set<String>? = nil
    ) -> [FleetThread] {
        let owned = ownedThreads(hosts: hosts, backlog: backlog)
        // Unlinked computers still appear in search. Append them in unified sidebar order.
        var order: [ThreadKey: Int] = [:]
        var work: [ThreadKey: ChildWork] = [:]
        func append(_ display: String?) {
            for section in ThreadGrouping.byWarp(hosts: hosts, orderingHost: display, preferredOrderingHost: preferredOrderingHost, liveHosts: liveHosts) {
                for row in section.rows where order[row.key] == nil {
                    order[row.key] = order.count
                    work[row.key] = row.childWork
                }
            }
        }
        append(orderingHost)
        if !ThreadGrouping.isAllHosts(orderingHost), owned.contains(where: { order[$0.key] == nil }) { append(nil) }
        return owned.map { thread in
            var row = thread
            row.childWork = work[row.key]
            return row
        }.sorted { (order[$0.key] ?? .max) < (order[$1.key] ?? .max) }
    }
}

public enum ISODate {
    private enum FastParseResult {
        case parsed(Date)
        case invalid
        case unsupported
    }

    public static func parse(_ text: String?) -> Date? {
        guard let text, !text.isEmpty else { return nil }
        switch parseFastASCII(text) {
        case .parsed(let date):
            return date
        case .invalid:
            return nil
        case .unsupported:
            return (try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(text))
                ?? (try? Date.ISO8601FormatStyle().parse(text))
        }
    }

    /// Zero-allocation ASCII parser for standard RFC3339 / ISO-8601 timestamps
    /// (`YYYY-MM-DD[T ]HH:MM:SS[.fraction][Z|±HH[:MM]]`), ~200x faster than constructing `Date.ISO8601FormatStyle`.
    private static func parseFastASCII(_ text: String) -> FastParseResult {
        return text.utf8.withContiguousStorageIfAvailable { buf -> FastParseResult in
            parseUTF8Bytes(buf)
        } ?? Array(text.utf8).withUnsafeBufferPointer { buf in
            parseUTF8Bytes(buf)
        }
    }

    private static func parseUTF8Bytes(_ b: UnsafeBufferPointer<UInt8>) -> FastParseResult {
        let n = b.count
        guard n >= 20,
              b[4] == 0x2D, b[7] == 0x2D,
              (b[10] == 0x54 || b[10] == 0x74 || b[10] == 0x20),
              b[13] == 0x3A, b[16] == 0x3A
        else { return .unsupported }

        @inline(__always)
        func digit(_ idx: Int) -> Int? {
            let v = Int(b[idx]) &- 0x30
            return (v >= 0 && v <= 9) ? v : nil
        }
        @inline(__always)
        func two(_ idx: Int) -> Int? {
            guard let tens = digit(idx), let ones = digit(idx + 1) else { return nil }
            return tens * 10 + ones
        }
        @inline(__always)
        func four(_ idx: Int) -> Int? {
            guard let hi = two(idx), let lo = two(idx + 2) else { return nil }
            return hi * 100 + lo
        }

        guard let year = four(0),
              let month = two(5),
              let day = two(8),
              let hour = two(11),
              let minute = two(14),
              let second = two(17)
        else { return .unsupported }

        guard (1...12).contains(month),
              day >= 1,
              (0...23).contains(hour),
              (0...59).contains(minute),
              (0...60).contains(second)
        else { return .invalid }

        // Validate day against month length (including Gregorian leap years).
        let isLeap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
        let maxDay: Int = switch month {
        case 2: isLeap ? 29 : 28
        case 4, 6, 9, 11: 30
        default: 31
        }
        guard day <= maxDay else { return .invalid }

        var i = 19
        var fracSeconds: Double = 0.0
        if i < n && (b[i] == 0x2E || b[i] == 0x2C) {
            i += 1
            let fracStart = i
            var scale = 0.1
            while i < n, let d = digit(i) {
                if i - fracStart < 9 {
                    fracSeconds += Double(d) * scale
                    scale *= 0.1
                }
                i += 1
            }
            guard i > fracStart else { return .invalid }
        }

        var tzOffsetSeconds = 0
        if i < n && (b[i] == 0x5A || b[i] == 0x7A) {
            i += 1
        } else if i + 3 <= n && (b[i] == 0x2B || b[i] == 0x2D) {
            let sign = b[i] == 0x2D ? -1 : 1
            i += 1
            guard let tzHour = two(i), tzHour <= 23 else { return .invalid }
            i += 2
            var tzMin = 0
            if i < n {
                if b[i] == 0x3A { i += 1 }
                guard i + 2 <= n, let m = two(i), m <= 59 else { return .invalid }
                tzMin = m
                i += 2
            }
            tzOffsetSeconds = sign * (tzHour * 3600 + tzMin * 60)
        } else {
            return .unsupported
        }
        guard i == n else { return .unsupported }

        // Howard Hinnant's civil-to-days since 1970-01-01 (`days_from_civil`).
        let y = year - (month <= 2 ? 1 : 0)
        let era = (y >= 0 ? y : y - 399) / 400
        let yoe = y - era * 400
        let doy = (153 * (month + (month > 2 ? -3 : 9)) + 2) / 5 + day - 1
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy
        let days = era * 146_097 + doe - 719_468

        let epochSeconds = Double(days * 86_400 + hour * 3600 + minute * 60 + second - tzOffsetSeconds) + fracSeconds
        return .parsed(Date(timeIntervalSince1970: epochSeconds))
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
