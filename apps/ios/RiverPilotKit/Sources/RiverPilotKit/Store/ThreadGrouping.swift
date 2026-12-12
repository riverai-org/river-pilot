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
    public var resolvedParentKey: ThreadKey??

    public init(
        hostId: String, hostName: String, hostOnline: Bool, thread: RiverPilotThread,
        attention: Attention, warpName: String? = nil, resolvedParentKey: ThreadKey?? = nil
    ) {
        self.hostId = hostId
        self.hostName = hostName
        self.hostOnline = hostOnline
        self.thread = thread
        self.attention = attention
        self.warpName = warpName
        self.resolvedParentKey = resolvedParentKey
    }

    public var id: String { "\(hostId)/\(thread.id)" }
    public var key: ThreadKey { ThreadKey(host: hostId, thread: thread.id) }
}

/// Resolves a child's `parent` ID to its owning `ThreadKey`: same-host always wins;
/// falls back to a cross-host key only when exactly one distinct host holds that thread ID.
struct ParentLookup {
    private let present: Set<ThreadKey>
    private let uniqueByThreadId: [String: ThreadKey]

    init<S: Sequence>(keys: S) where S.Element == ThreadKey {
        var present: Set<ThreadKey> = []
        var unique: [String: ThreadKey] = [:]
        var ambiguous: Set<String> = []
        for key in keys {
            guard present.insert(key).inserted else { continue }
            if ambiguous.contains(key.thread) { continue }
            if let existing = unique[key.thread] {
                if existing != key {
                    unique[key.thread] = nil
                    ambiguous.insert(key.thread)
                }
            } else {
                unique[key.thread] = key
            }
        }
        self.present = present
        self.uniqueByThreadId = unique
    }

    func resolveParentKey(childHostId: String, parentId: String) -> ThreadKey? {
        let sameHost = ThreadKey(host: childHostId, thread: parentId)
        if present.contains(sameHost) { return sameHost }
        return uniqueByThreadId[parentId]
    }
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
    public static let allHosts = "all"

    public static func isAllHosts(_ hostId: String?) -> Bool { hostId == nil || hostId == "" || hostId == allHosts }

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
    public static func byWarp(
        hosts: [HostState], orderingHost: String? = nil, placement: Placement? = nil,
        preferredOrderingHost: String? = nil, pairedHostNames: [String: String] = [:]
    ) -> [WarpSection] {
        let owners = Dictionary(hosts.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var directOwned: [ThreadKey: RiverPilotThread] = [:], retiredByOwner: [String: Set<String>] = [:]
        for h in hosts {
            guard let s = h.snapshot else { continue }
            var retired = Set(s.retiredTitles?.keys.map { $0 } ?? [])
            for t in s.threads {
                if t.placement == .retired { retired.insert(t.id) }
                let k = ThreadKey(host: h.id, thread: t.id); if directOwned[k] == nil { directOwned[k] = t }
            }
            for r in s.sidebarThreads ?? [] where r.host == h.id {
                let k = ThreadKey(host: h.id, thread: r.id); if directOwned[k] == nil { directOwned[k] = r.thread }
            }
            retiredByOwner[h.id] = retired
        }
        let unified = isAllHosts(orderingHost)
        let orderedHosts = hosts.filter { $0.snapshot != nil && (unified || $0.id == orderingHost) }.sorted {
            ($0.id == preferredOrderingHost ? 0 : 1, $0.online ? 0 : 1, $0.id)
                < ($1.id == preferredOrderingHost ? 0 : 1, $1.online ? 0 : 1, $1.id)
        }
        let warpsById = Dictionary((orderedHosts + hosts.sorted { $0.id < $1.id }).flatMap(\.warps).map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        var allKeys: Set<ThreadKey> = []
        var seenKeys: Set<ThreadKey> = []
        var resolvedByKey: [ThreadKey: RiverPilotThread] = [:]
        var entriesByHost: [(hostIndex: Int, host: HostState, entries: [(host: String, hostName: String?, thread: RiverPilotThread)])] = []
        for (hostIndex, host) in orderedHosts.enumerated() {
            guard let snapshot = host.snapshot else { continue }
            let rawEntries: [(host: String, hostName: String?, thread: RiverPilotThread)] =
                (snapshot.sidebarThreads?.map { ($0.host, $0.hostName, $0.thread) }
                    ?? snapshot.threads.map { (host.id, nil, $0) })
                .filter { $0.thread.placement != .retired }
                .sorted {
                    if $0.thread.placement != $1.thread.placement { return $0.thread.placement == .active }
                    if $0.thread.position != $1.thread.position { return $0.thread.position < $1.thread.position }
                    return ($0.thread.id, $0.host) < ($1.thread.id, $1.host)
                }
            var resolved: [(host: String, hostName: String?, thread: RiverPilotThread)] = []
            for (ownerId, entryHostName, raw) in rawEntries {
                let dedupKey = ThreadKey(host: ownerId, thread: raw.id)
                if seenKeys.contains(dedupKey) { continue }
                let direct = directOwned[dedupKey]
                if unified, ownerId != host.id, direct?.placement == .retired || retiredByOwner[ownerId]?.contains(raw.id) == true { continue }
                var thread = direct ?? raw
                if direct != nil {
                    thread.position = raw.position
                    if !unified {
                        thread.placement = raw.placement
                        thread.warp = raw.warp
                        thread.parent = raw.parent
                    }
                }
                guard thread.placement != .retired else { continue }
                allKeys.insert(dedupKey)
                guard placement == nil || thread.placement == placement else { continue }
                seenKeys.insert(dedupKey)
                resolvedByKey[dedupKey] = thread
                resolved.append((ownerId, entryHostName, thread))
            }
            entriesByHost.append((hostIndex, host, resolved))
        }
        let parents = ParentLookup(keys: allKeys)
        struct LooseKey: Hashable { let root: ThreadKey; let placement: Placement }
        var result: [WarpSection] = []
        var rowsBySection: [String: [ThreadRow]] = [:]
        var sectionByKey: [ThreadKey: String] = [:]
        var looseSection: [LooseKey: String] = [:]
        var sectionIndex: [String: Int] = [:], lastLoose: [Placement: String] = [:]
        for (hostIndex, host, resolvedEntries) in entriesByHost {
            let warps = Dictionary(host.warps.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            // Threads in no warp share one section with the unwarped threads
            // right before them; a family stays in its root's section.
            var run: (key: String, placement: Placement)?
            for (ownerId, entryHostName, thread) in resolvedEntries {
                let dedupKey = ThreadKey(host: ownerId, thread: thread.id)
                var curKey = dedupKey
                var curThread = thread
                var visited: Set<ThreadKey> = [curKey]
                var ancestorSection: String?
                var ancestorWarp: String?
                while let pid = curThread.parent,
                    let parentKey = parents.resolveParentKey(childHostId: curKey.host, parentId: pid)
                {
                    if ancestorSection == nil, let sec = sectionByKey[parentKey],
                        let idx = sectionIndex[sec], result[idx].placement == thread.placement
                    {
                        ancestorSection = sec
                    }
                    guard let parent = resolvedByKey[parentKey] else { break }
                    if ancestorWarp == nil, parent.placement == thread.placement, let w = parent.warp {
                        ancestorWarp = w
                    }
                    guard visited.insert(parentKey).inserted else { break }
                    curKey = parentKey
                    curThread = parent
                }
                let rootKey = curKey
                let effectiveWarp = thread.warp ?? ancestorWarp
                let rowWarp = thread.warp.flatMap { warps[$0] ?? warpsById[$0] }
                let sectionWarp = effectiveWarp.flatMap { warps[$0] ?? warpsById[$0] }
                let key: String
                if let warpId = effectiveWarp {
                    key = unified ? "all/\(thread.placement.rawValue)/warp/\(warpId)" : "\(host.id)/\(thread.placement.rawValue)/\(warpId)"
                    run = nil
                } else {
                    let looseKey = LooseKey(root: rootKey, placement: thread.placement)
                    let trailing = (unified && hostIndex > 0) ? lastLoose[thread.placement].flatMap { k in sectionIndex[k].flatMap { result[$0].warpId == nil ? k : nil } } : nil
                    let joined = run.flatMap { $0.placement == thread.placement ? $0.key : nil }
                    key = ancestorSection ?? looseSection[looseKey] ?? joined ?? trailing
                        ?? (unified ? "all/\(thread.placement.rawValue)/loose/\(host.id)/\(rootKey.thread)" : "\(host.id)/\(thread.placement.rawValue)/\(rootKey.thread)")
                    let isLoose = sectionIndex[key].map { result[$0].warpId == nil } ?? true
                    if isLoose { looseSection[looseKey] = key; run = (key, thread.placement) } else { run = nil }
                }
                if sectionByKey[dedupKey] == nil { sectionByKey[dedupKey] = key }
                let owner = owners[ownerId]
                let hostName = ThreadHostAvailability.cleanHostDisplayName(owner?.name)
                    ?? ThreadHostAvailability.cleanHostDisplayName(pairedHostNames[ownerId])
                    ?? ThreadHostAvailability.cleanHostDisplayName(entryHostName)
                    ?? ThreadHostAvailability.ownerHostName(hostId: ownerId, threadId: thread.id, hosts: hosts, pairedName: pairedHostNames[ownerId]) ?? ""
                let resolvedParent = thread.parent.flatMap { parents.resolveParentKey(childHostId: ownerId, parentId: $0) }
                let row = ThreadRow(
                    hostId: ownerId, hostName: hostName, hostOnline: owner?.online == true, thread: thread,
                    attention: attention(thread, items: owner?.snapshot?.items ?? [], alerts: owner?.snapshot?.alerts[thread.id] ?? 0),
                    warpName: rowWarp?.name, resolvedParentKey: .some(resolvedParent))
                if rowsBySection[key] == nil {
                    let sectionHostId: String = !unified || effectiveWarp == nil ? host.id
                        : ([host, owner].compactMap { $0 }.first { h in h.warps.contains { $0.id == effectiveWarp } && h.snapshot?.capabilities?.warpEdits == true }?.id
                            ?? orderedHosts.first { h in h.warps.contains { $0.id == effectiveWarp } && h.snapshot?.capabilities?.warpEdits == true }?.id
                            ?? orderedHosts.first { h in h.warps.contains { $0.id == effectiveWarp } }?.id
                            ?? (warps[effectiveWarp!] != nil ? host.id : ownerId))
                    sectionIndex[key] = result.count
                    lastLoose[thread.placement] = key
                    result.append(WarpSection(
                        id: key, hostId: sectionHostId, warpId: effectiveWarp, placement: thread.placement,
                        title: sectionWarp?.name ?? (effectiveWarp == nil ? "Threads" : "Warp"), color: sectionWarp?.color, rows: []))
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
        let byKey = Dictionary(rows.map { ($0.key, $0) }, uniquingKeysWith: { first, _ in first })
        func parentOf(_ r: ThreadRow) -> ThreadRow? {
            r.resolvedParentKey.flatMap { $0 }.flatMap { byKey[$0] }
        }
        var children: [String: [ThreadRow]] = [:]
        for row in rows {
            if let parent = parentOf(row) { children[parent.id, default: []].append(row) }
        }
        var emitted: Set<String> = []
        var result: [ThreadRow] = []
        for row in rows where !emitted.contains(row.id) {
            var root = row
            var ancestors: Set<String> = [root.id]
            while let parent = parentOf(root) {
                if !ancestors.insert(parent.id).inserted { root = row; break }
                root = parent
            }
            var pending = [root]
            while let member = pending.popLast() {
                guard emitted.insert(member.id).inserted else { continue }
                result.append(member)
                pending.append(contentsOf: (children[member.id] ?? []).reversed())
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
    public static func cleanHostDisplayName(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let sanitized = AnyPairingLink.sanitizedPromptName(raw)
        return sanitized.isEmpty || UUID(uuidString: sanitized) != nil ? nil : sanitized
    }

    public static func ownerHostName(
        hostId: String,
        threadId: String? = nil,
        hosts: [HostState],
        pairedName: String? = nil
    ) -> String? {
        func clean(_ raw: String?) -> String? { cleanHostDisplayName(raw) }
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

/// Confirmation and result summaries for Stop All and Resume across one or multiple computers.
public enum StopAllReport {
    private static func count(_ n: Int, _ one: String, _ many: String) -> String { "\(n) \(n == 1 ? one : many)" }
    private static func sanitizeFailure(_ raw: String, hosts: [HostState], pairedHostNames: [String: String]) -> (isThread: Bool, text: String) {
        if let idx = raw.firstIndex(of: ":") {
            let head = String(raw[..<idx]).trimmingCharacters(in: .whitespacesAndNewlines)
            let rest = String(raw[raw.index(after: idx)...]).trimmingCharacters(in: .whitespacesAndNewlines)
            if UUID(uuidString: head) != nil {
                let knownHost = pairedHostNames[head] != nil || hosts.contains { $0.id == head || linkedHostIds(for: $0).contains(head) }
                if knownHost {
                    let label = ThreadHostAvailability.ownerHostName(hostId: head, hosts: hosts, pairedName: pairedHostNames[head]) ?? "Another computer"
                    return (false, "\(label): \(rest)")
                }
                return (true, "A thread: \(rest)")
            }
            if let clean = ThreadHostAvailability.cleanHostDisplayName(head) { return (false, "\(clean): \(rest)") }
        }
        let clean = AnyPairingLink.sanitizedPromptName(raw)
        return (false, clean.isEmpty ? "Unknown error" : clean)
    }
    private static func missed(_ failures: [String], hosts: [HostState] = [], pairedHostNames: [String: String] = [:]) -> String {
        guard !failures.isEmpty else { return "" }
        let items = failures.map { sanitizeFailure($0, hosts: hosts, pairedHostNames: pairedHostNames) }
        let hostErrs = items.filter { !$0.isThread }.map(\.text), threadErrs = items.filter(\.isThread).map(\.text)
        return (hostErrs.isEmpty ? "" : " \(count(hostErrs.count, "computer error", "computer errors")): \(hostErrs.joined(separator: "; ")).")
            + (threadErrs.isEmpty ? "" : " \(count(threadErrs.count, "thread error", "thread errors")): \(threadErrs.joined(separator: "; ")).")
    }
    private static func isDirect(_ hostId: String, directHostIds: Set<String>?) -> Bool { directHostIds?.contains(hostId) ?? true }
    public static func linkedHostIds(for host: HostState, directHostIds: Set<String>? = nil) -> Set<String> {
        isDirect(host.id, directHostIds: directHostIds) ? Set((host.snapshot?.sidebarThreads ?? []).map(\.host)).subtracting([host.id]) : []
    }
    public static func pickerLabel(
        host: HostState, allHosts: [HostState], pairedHostNames: [String: String] = [:], directHostIds: Set<String>? = nil
    ) -> String {
        let base = ThreadHostAvailability.cleanHostDisplayName(host.name) ?? ThreadHostAvailability.cleanHostDisplayName(pairedHostNames[host.id]) ?? "A computer"
        let linked = linkedHostIds(for: host, directHostIds: directHostIds).sorted()
        guard !linked.isEmpty else { return base }
        let names = linked.compactMap { ThreadHostAvailability.ownerHostName(hostId: $0, hosts: allHosts, pairedName: pairedHostNames[$0]) }
        return names.count == linked.count && names.count <= 2 ? "\(base) (+ \(names.joined(separator: ", ")))" : "\(base) and linked computers"
    }
    public static func counts(
        for targets: [HostState], allHosts: [HostState], directHostIds: Set<String>? = nil
    ) -> (running: Int, queued: Int) {
        let directTargets = targets.filter { isDirect($0.id, directHostIds: directHostIds) }
        let coveredIds = Set(targets.flatMap { Array(linkedHostIds(for: $0, directHostIds: directHostIds)) + [$0.id] })
        let known = allHosts.filter { coveredIds.contains($0.id) && $0.snapshot != nil }, knownIds = Set(known.map(\.id))
        let runningKnown = known.reduce(0) { $0 + ($1.snapshot?.threads.filter(\.isRunning).count ?? 0) }
        var seen: Set<ThreadKey> = [], runningLinked = 0
        for r in directTargets.flatMap({ $0.snapshot?.sidebarThreads ?? [] }) where !knownIds.contains(r.host) {
            if seen.insert(ThreadKey(host: r.host, thread: r.id)).inserted, r.status.isBusy { runningLinked += 1 }
        }
        return (runningKnown + runningLinked, known.reduce(0) { $0 + ($1.snapshot?.queued.count ?? 0) })
    }
    public static func confirmation(host: String, running: Int, queued: Int, includesLinked: Bool = true) -> String {
        let scope = includesLinked ? "\(host) and the hosts linked to it" : host
        return ["Every running turn on \(scope) stops, and its persistent threads stop ticking.",
                "\(count(running, "turn is", "turns are")) running on \(host) now.",
                queued > 0 ? "\(count(queued, "queued message stays", "queued messages stay")) queued." : nil,
                "Resume stopped threads brings them back."].compactMap { $0 }.joined(separator: " ")
    }
    public static func confirmation(
        hosts: [HostState], allHosts: [HostState]? = nil, pairedHostNames: [String: String] = [:], directHostIds: Set<String>? = nil
    ) -> String {
        let pool = allHosts ?? hosts, (running, queued) = counts(for: hosts, allHosts: pool, directHostIds: directHostIds)
        if hosts.count == 1 {
            return confirmation(
                host: pickerLabel(host: hosts[0], allHosts: pool, pairedHostNames: pairedHostNames, directHostIds: directHostIds),
                running: running, queued: queued, includesLinked: isDirect(hosts[0].id, directHostIds: directHostIds))
        }
        return ["Every running turn on all \(hosts.count) computers stops, and their persistent threads stop ticking.",
                "\(count(running, "turn is", "turns are")) running now.",
                queued > 0 ? "\(count(queued, "queued message stays", "queued messages stay")) queued." : nil,
                "Resume stopped threads brings them back."].compactMap { $0 }.joined(separator: " ")
    }
    public static func stopped(_ r: StoppedAll, hosts: [HostState] = [], pairedHostNames: [String: String] = [:]) -> String {
        let total = r.stopped + r.paused
        let suffix = missed(r.failures, hosts: hosts, pairedHostNames: pairedHostNames)
        if total == 0 {
            return suffix.isEmpty ? "Nothing is running." : "Couldn't confirm Stop all.\(suffix)"
        }
        return "Stopped \(count(total, "thread", "threads")). Resume stopped threads brings them back.\(suffix)"
    }
    public static func stoppedAll(succeeded: Int, result: StoppedAll, hosts: [HostState] = [], pairedHostNames: [String: String] = [:]) -> String { succeeded == 0 ? "Could not stop threads: \(result.failures.map { sanitizeFailure($0, hosts: hosts, pairedHostNames: pairedHostNames).text }.joined(separator: "; "))." : stopped(result, hosts: hosts, pairedHostNames: pairedHostNames) }
    public static func resumed(_ r: ResumedAll, hosts: [HostState] = [], pairedHostNames: [String: String] = [:]) -> String {
        let suffix = missed(r.failures, hosts: hosts, pairedHostNames: pairedHostNames)
        if r.resumed == 0 {
            return suffix.isEmpty ? "Nothing was stopped by Stop all." : "Couldn't confirm Resume.\(suffix)"
        }
        return "Resumed \(count(r.resumed, "thread", "threads")).\(suffix)"
    }
    public static func resumedAll(succeeded: Int, result: ResumedAll, hosts: [HostState] = [], pairedHostNames: [String: String] = [:]) -> String { succeeded == 0 ? "Could not resume threads: \(result.failures.map { sanitizeFailure($0, hosts: hosts, pairedHostNames: pairedHostNames).text }.joined(separator: "; "))." : resumed(result, hosts: hosts, pairedHostNames: pairedHostNames) }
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
