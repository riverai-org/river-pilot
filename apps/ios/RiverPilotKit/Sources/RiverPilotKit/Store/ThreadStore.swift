import Foundation
import Observation
import os

/// One River Pilot host as the phone sees it.
public struct HostState: Identifiable, Hashable, Sendable {
    public var id: String
    public var name: String
    public var online: Bool
    public var lastSeen: Date
    public var snapshot: Snapshot?
    public var warps: [Warp]
    public var questionBatches: Bool
    /// The host resolves a question batch without answering it.
    public var questionDismiss = false
    public var error: String?
    /// Counts successful snapshots; a transcript loaded under an older
    /// generation is reloaded.
    public var syncGeneration: Int

    public init(
        id: String, name: String, online: Bool, lastSeen: Date, snapshot: Snapshot? = nil,
        warps: [Warp] = [], questionBatches: Bool = false, questionDismiss: Bool = false,
        error: String? = nil, syncGeneration: Int = 0
    ) {
        self.id = id
        self.name = name
        self.online = online
        self.lastSeen = lastSeen
        self.snapshot = snapshot
        self.warps = warps
        self.questionBatches = questionBatches
        self.questionDismiss = questionDismiss
        self.error = error
        self.syncGeneration = syncGeneration
    }

    /// A thread's row; for a retired thread the snapshot sent as a title,
    /// which the host sends only for a read thread, a retired, read, idle
    /// row with that title.
    public func thread(_ id: String) -> RiverPilotThread? {
        snapshot?.threads.first { $0.id == id } ?? snapshot?.sidebarThreads?.first { $0.id == id }?.thread
            ?? snapshot?.retiredTitles?[id].map { RiverPilotThread(id: id, title: $0, placement: .retired) }
    }

    /// This host owns `id`: its snapshot lists the thread as its own, or
    /// as a retired title, or, in a saved list that holds no `threads`, its
    /// sidebar row names it.
    public func owns(_ id: String) -> Bool {
        snapshot?.threads.contains { $0.id == id } == true || snapshot?.retiredTitles?[id] != nil
            || snapshot?.sidebarThreads?.contains { $0.id == id && $0.host == self.id } == true
    }
}

/// One thread's loaded transcript, and the window of its entries the
/// conversation renders: every entry whose last item is at or after
/// `floor`, widened to hold the entry of `scrollAnchor`. Rows arriving
/// below never push one out; only `pinToNewest` and `revealEarlier` move
/// the window's top. Two states are equal when they hold the same
/// `revision`, which every mutation replaces with a new one, so comparing
/// a transcript of any length costs one integer comparison.
public struct TranscriptState: Hashable, Sendable {
    /// The entries a window pinned to the newest holds, and a reveal adds.
    public static let window = 100

    public var items: [Item] = [] {
        didSet {
            (entries, entrySeqs) = TranscriptEntry.grouped(items)
            reframe()
        }
    }
    public private(set) var entries: [TranscriptEntry] = [] { didSet { revise() } }
    /// The seq of each entry's last item, `Int.max` for none: a work group
    /// that began long ago but holds new items is new.
    private var entrySeqs: [Int] = []
    /// The entries the conversation renders, the newest last.
    public private(set) var shown: ArraySlice<TranscriptEntry> = [] { didSet { revise() } }
    /// The oldest seq an entry's last item may have to be shown; `nil` until
    /// more than `window` entries are loaded.
    public private(set) var floor: Int?
    public var loaded = false { didSet { revise() } }
    public var loading = false { didSet { revise() } }
    public var before: Int? { didSet { revise() } }
    public var error: String? { didSet { revise() } }
    public var generation = -1 { didSet { revise() } }
    public var scrollAnchor: TranscriptAnchor? { didSet { reframe() } }
    public private(set) var revision = 0

    public init() {}

    /// Loaded entries lie above the window.
    public var hidesEarlier: Bool { shown.startIndex > 0 }

    /// Adds up to `window` loaded entries above the window.
    public mutating func revealEarlier() {
        guard hidesEarlier else { return }
        floor = entrySeqs[max(0, shown.startIndex - Self.window)]
        reframe()
    }

    /// Shows only the newest `window` entries, besides the anchored one.
    public mutating func pinToNewest() {
        floor = entries.count > Self.window ? entrySeqs[entries.count - Self.window] : nil
        reframe()
    }

    /// Widens the window to every entry from `seq`.
    mutating func show(from seq: Int) {
        floor = Swift.min(floor ?? seq, seq)
        reframe()
    }

    /// The oldest seq that keeps every entry shown now in the window: `.min`
    /// when every loaded entry shows.
    var shownFloor: Int {
        guard shown.startIndex > 0, !entrySeqs.isEmpty else { return .min }
        var index = Swift.min(shown.startIndex, entrySeqs.count - 1)
        while index >= 0 {
            if entrySeqs[index] < .max { return entrySeqs[index] }
            index -= 1
        }
        return .min
    }

    private mutating func reframe() {
        if floor == nil, entries.count > Self.window { floor = entrySeqs[entries.count - Self.window] }
        var start = entries.count
        if let floor {
            while start > 0, entrySeqs[start - 1] >= floor { start -= 1 }
        } else {
            start = 0
        }
        if let anchor = scrollAnchor, let index = entries[..<start].lastIndex(where: { $0.id == anchor.entryID }) {
            start = index
        }
        shown = entries[start...]
    }

    private static let revisions = OSAllocatedUnfairLock(initialState: 0)

    private mutating func revise() {
        revision = Self.revisions.withLock { last in
            last += 1
            return last
        }
    }

    public static func == (lhs: Self, rhs: Self) -> Bool { lhs.revision == rhs.revision }

    public func hash(into hasher: inout Hasher) { hasher.combine(revision) }
}

public struct ThreadKey: Hashable, Sendable {
    public var host: String
    public var thread: String

    public init(host: String, thread: String) {
        self.host = host
        self.thread = thread
    }
}

/// Everything the UI renders: connection, hosts and their snapshots,
/// transcripts, and sends in flight. Drives `RelayClient`.
@MainActor
@Observable
public final class ThreadStore {
    public private(set) var connection: ConnectionState = .connecting
    public private(set) var hostConnections: [String: ConnectionState] = [:]
    public private(set) var hosts: [HostState] = []
    /// Hosts whose initial or refreshed snapshot call is currently in flight.
    public private(set) var syncingHosts: Set<String> = []
    public private(set) var transcripts: [ThreadKey: TranscriptState] = [:]
    public private(set) var pending: [ThreadKey: [PendingSend]] = [:]
    public var error: String?
    public private(set) var dashboardRevision = 0
    /// Invoked on `@MainActor` whenever a host finishes loading a snapshot.
    public var onHostSynced: ((String) -> Void)?
    private var stopped = false

    private let relay: any RelayTransport
    private let now: @Sendable () -> Date
    /// Where each host's `TurnCache` file lives; `nil` keeps nothing on disk.
    private let cacheDirectory: URL?
    /// Legacy purgeable `Caches` folder cleaned on `clearCache()` and `forgetHosts(_:)`.
    private let legacyCacheDirectory: URL?
    private var turnCaches: [String: TurnCache] = [:]
    private var cacheLag: [String: Int] = [:]
    private let outbox: Outbox?
    /// The send each thread has in flight; a thread's sends go one at a
    /// time, in order, as the host queues them in the order they arrive.
    private var delivering: [ThreadKey: String] = [:]
    /// Command ids not yet in the outbox file; none is sent before it is.
    private var unsaved: Set<String> = []
    /// The sync generation in which a send's command last got an error frame.
    private var refusedIn: [String: Int] = [:]
    /// Repeats of each send the host answered as still running, for its backoff.
    private var inProgress: [String: Int] = [:]
    private let commandRetry: Duration
    private var linkConstrained = false
    /// Every cache opened, held weakly: one `turnCaches` dropped stays open
    /// while a task still holds it.
    private var openedCaches: [(host: String, cache: WeakTurnCache)] = []
    private var budgetGeneration = 0
    /// Monotonic per-host cache generation bumped on `forgetHosts` and `turnCache` creation so
    /// asynchronous file cleanup never unlinks a replacement database and stale pumps are ignored.
    private var cacheGenerations: [String: Int] = [:]
    /// Hosts whose forgotten `TurnCache` is currently retiring/clearing; `turnCache(_:)` defers
    /// reopening the same filename until teardown finishes.
    private(set) var pendingCacheClears: Set<String> = []
    /// Test hook invoked inside `forgetHosts` after retiring/clearing live caches and before
    /// unlinking / clearing `pendingCacheClears`.
    var beforeForgetCacheFinish: (@Sendable () async -> Void)?
    /// The ids of the items an unloaded transcript took from its host's
    /// cache and nothing has written since. The cache's next answer
    /// replaces exactly these.
    private var cachedItems: [ThreadKey: Set<String>] = [:]
    private var syncs: [String: Sync] = [:]
    private(set) var loads: [ThreadKey: TranscriptLoad] = [:]
    private var activeTranscripts: Set<ThreadKey> = []
    private var cachedOrder: [ThreadKey] = []
    private var cachedBytes: [ThreadKey: Int] = [:]
    private let cacheCountLimit = 8
    private let cacheByteLimit = 8 * 1_024 * 1_024
    private let anchorPageLimit = 20
    private var deferredReloads: Set<ThreadKey> = []

    final class TranscriptLoad {
        var task: Task<Void, Never>?
        var stagedItems: [Item] = []
        var stagedBytes = 0
    }
    private var bufferedTranscriptEvents: [ThreadKey: [RuntimeEvent]] = [:]
    private var deletedThreads: Set<String> = []
    private var pump: Task<Void, Never>?
    private var hostConnectionPump: Task<Void, Never>?
    /// Hosts currently suppressed while an asynchronous `MultiRelay.removePairing` and its
    /// buffered-update drain complete, keyed by monotonic suppression generation so a re-pairing
    /// or newer suppression is never cleared by an older forget completion.
    private var suppressedHosts: [String: UInt64] = [:]
    private var suppressionGeneration: UInt64 = 0

    private final class Sync {
        var ready = false
        var buffered: [RuntimeEvent] = []
        var warps: [Warp]?
    }

    /// What a stopped store hands the store that replaces it: its unsent
    /// sends, as it last gave them to the outbox.
    public struct OutboxHandover: Sendable {
        fileprivate let entries: [Outbox.Entry]
    }

    /// `handover`, from the store this one replaces, stands in for reading
    /// the outbox file: the new store never waits on the old one's writes,
    /// which still land before any it makes.
    public init(
        relay: any RelayTransport, cacheDirectory: URL? = nil, legacyCacheDirectory: URL? = nil,
        outbox: Outbox? = nil, handover: OutboxHandover? = nil,
        commandRetry: Duration = .seconds(5), now: @escaping @Sendable () -> Date = { Date() }
    ) {
        self.commandRetry = commandRetry
        self.relay = relay
        self.cacheDirectory = cacheDirectory
        if let legacy = legacyCacheDirectory,
            cacheDirectory.map({
                legacy.resolvingSymlinksInPath().standardizedFileURL
                    != $0.resolvingSymlinksInPath().standardizedFileURL
            }) ?? true
        {
            self.legacyCacheDirectory = legacy
        } else {
            self.legacyCacheDirectory = nil
        }
        var outbox = outbox
        var loaded: [Outbox.Entry] = []
        var failure: String?
        do {
            loaded = try handover?.entries ?? outbox?.load() ?? []
        } catch let unreadable as OutboxError {
            failure = unreadable.description
        } catch {
            failure = "Unsent messages could not be read; until the app restarts, Send needs a connection: \(error)"
            outbox = nil
        }
        self.outbox = outbox
        self.now = now
        self.error = failure
        for entry in loaded {
            pending[ThreadKey(host: entry.host, thread: entry.send.item.threadId), default: []].append(entry.send)
        }
        hosts = cacheDirectory.map(SavedSidebar.hosts(in:)) ?? []
        if let handover, !handover.entries.isEmpty { confirm(handover) }
    }

    /// Makes the sends `handover` brought this store's own to save: the old
    /// store's last write may not have landed, or may fail, and a command
    /// must be on disk, attempted flag and all, before it goes on the wire.
    /// They wait as unsaved until this store's own snapshot, queued behind
    /// the old store's writes, has saved; its failure marks them here.
    private func confirm(_ handover: OutboxHandover) {
        unsaved.formUnion(handover.entries.compactMap { $0.send.command?.id })
        let keys = Set(handover.entries.map { ThreadKey(host: $0.host, thread: $0.send.item.threadId) })
        let saved = saveOutbox()
        Task { [weak self] in
            guard await saved.value == nil else { return }
            for key in keys { self?.drain(key) }
        }
    }

    /// Saves every host's list as shown, for the next launch: a live
    /// snapshot's, or a saved one with this session's deletions applied.
    public func saveSidebars() {
        guard let cacheDirectory else { return }
        for host in hosts {
            SavedSidebar.save(host, in: cacheDirectory, at: host.online ? now() : host.lastSeen)
        }
    }

    /// Starts the client and applies its updates until `stop()`.
    public func start() {
        guard pump == nil else { return }
        let updates = relay.updates
        let connections = relay.hostConnections
        hostConnectionPump = Task { [weak self] in
            for await map in connections {
                guard let self else { return }
                self.hostConnections = map
            }
        }
        pump = Task { [weak self] in
            await self?.relay.start()
            for await update in updates {
                guard let self else { return }
                self.apply(update)
            }
        }
    }

    /// Stops for good: the client closes, and the outbox file is no longer
    /// written, so a store that replaces this one owns it alone.
    /// Stops this store and hands its unsent sends, in memory, to the store
    /// that replaces it.
    public func stopHandingOver() -> OutboxHandover {
        let handover = OutboxHandover(entries: outboxEntries())
        stop()
        return handover
    }

    public func stop() {
        stopped = true
        pump?.cancel()
        pump = nil
        hostConnectionPump?.cancel()
        hostConnectionPump = nil
        Task { await relay.close() }
    }

    public func reconnectNow() {
        Task { await relay.reconnectNow() }
    }

    /// Live connection state for a specific host: uses per-host state when provided by
    /// `MultiRelay`, falling back to aggregate `connection` for single-connection transports.
    public func connectionState(for hostId: String) -> ConnectionState {
        hostConnections[hostId] ?? connection
    }

    /// Moves the connection onto `connection`, already admitted, once no
    /// call is in flight (`RelayClient.adopt`); whether it moved.
    public func adopt(_ connection: any RiverPilotConnection) async -> AdoptOutcome {
        guard let client = relay as? RelayClient else {
            connection.close()
            return .notAdopted
        }
        return await client.adopt(connection)
    }

    /// Whether a connection offered to `adopt` waits for the calls in
    /// flight, for tests.
    public func hasConnectionWaitingToMove() async -> Bool {
        if let client = relay as? RelayClient { return await client.hasStandby }
        if let multi = relay as? MultiRelay { return await multi.hasAnyStandby() }
        return false
    }

    /// Writes every host's sidebar to disk and waits until the serial sidebar writer finishes
    /// persisting those writes (used before ending a background pause task).
    public func saveSidebarsAndWait() async {
        saveSidebars()
        await SavedSidebar.drain()
    }

    /// Removes forgotten or obsolete hosts from in-memory state and disk cache immediately.
    /// Open SQLite caches are cleared through their live connections rather than unlinked under
    /// open file descriptors, and disk file deletion is serialized against cache reopening via
    /// per-host `cacheGenerations`. Unsent outbox entries are left untouched.
    public func forgetHosts(_ ids: Set<String>) {
        guard !ids.isEmpty else { return }
        var targetGenerations: [String: Int] = [:]
        for id in ids {
            syncs.removeValue(forKey: id)
            syncingHosts.remove(id)
            hostConnections.removeValue(forKey: id)
            let nextGen = cacheGenerations[id, default: 0] + 1
            cacheGenerations[id] = nextGen
            targetGenerations[id] = nextGen
        }
        hosts.removeAll { ids.contains($0.id) }
        for key in Array(loads.keys) where ids.contains(key.host) { cancelTranscriptLoad(key) }
        for key in Array(activeTranscripts) where ids.contains(key.host) { activeTranscripts.remove(key) }
        for key in Array(transcripts.keys) where ids.contains(key.host) {
            transcripts.removeValue(forKey: key)
            cachedItems.removeValue(forKey: key)
            cachedOrder.removeAll { $0 == key }
            cachedBytes.removeValue(forKey: key)
            bufferedTranscriptEvents.removeValue(forKey: key)
            deferredReloads.remove(key)
        }
        for id in ids {
            _ = turnCaches.removeValue(forKey: id)
        }
        openedCaches.removeAll { $0.cache.cache == nil }
        let liveForForgotten: [(host: String, cache: TurnCache)] = openedCaches.compactMap { entry in
            guard ids.contains(entry.host), let cache = entry.cache.cache else { return nil }
            return (entry.host, cache)
        }
        if !turnCaches.isEmpty {
            budgetGeneration += 1
            let share = Self.cacheBudget / Int64(turnCaches.count)
            for each in turnCaches.values {
                Task { [budgetGeneration] in await each.setBudget(share, generation: budgetGeneration) }
            }
        }
        if let legacyCacheDirectory {
            SavedSidebar.writer.async {
                for id in ids {
                    SavedSidebar.removeLegacyHost(id, in: legacyCacheDirectory)
                }
            }
        }
        guard let cacheDirectory else { return }
        pendingCacheClears.formUnion(ids)
        for id in ids {
            SavedSidebar.delete(hostId: id, in: cacheDirectory)
        }
        let hook = beforeForgetCacheFinish
        Task { [weak self] in
            for entry in liveForForgotten {
                await entry.cache.retire()
                try? await entry.cache.clear()
            }
            if let hook { await hook() }
            await SavedSidebar.drain()
            guard let self else { return }
            self.openedCaches.removeAll { $0.cache.cache == nil }
            let stillOpen = Set(self.openedCaches.compactMap { $0.cache.cache != nil ? $0.host : nil })
            for id in ids {
                guard self.cacheGenerations[id, default: 0] == targetGenerations[id] else { continue }
                if self.turnCaches[id] == nil && !stillOpen.contains(id) && UUID(uuidString: id) != nil {
                    for suffix in ["", "-wal", "-shm"] {
                        let file = cacheDirectory.appendingPathComponent("\(id).sqlite\(suffix)")
                        try? FileManager.default.removeItem(at: file)
                    }
                }
                self.pendingCacheClears.remove(id)
                if self.host(id)?.online == true, self.syncs[id]?.ready == true, let reopened = self.turnCache(id) {
                    Task {
                        await reopened.behind()
                        await self.pump(reopened, host: id)
                    }
                }
            }
        }
    }

    /// Suppresses `id` from buffered `.hosts` and `.event` updates while its asynchronous relay
    /// removal drains, and immediately clears its in-memory state and disk cache. Returns a
    /// generation token to pass to `unsuppressHost(_:generation:)` once the removal barrier drains.
    @discardableResult
    public func suppressHost(_ id: String) -> UInt64 {
        suppressionGeneration += 1
        let gen = suppressionGeneration
        suppressedHosts[id] = gen
        forgetHosts([id])
        return gen
    }

    /// Lifts host suppression for `id` if `generation` is `nil` (explicit re-pair) or still
    /// matches the active suppression generation.
    public func unsuppressHost(_ id: String, generation: UInt64?) {
        if let generation {
            guard suppressedHosts[id] == generation else { return }
        }
        suppressedHosts.removeValue(forKey: id)
    }

    /// Drops cached offline hosts that have never synced in this session and are neither in
    /// `keepHostIds` nor currently online (e.g. leftovers from an earlier single-pairing cache).
    public func pruneUnownedCachedHosts(keeping keepHostIds: Set<String>) {
        let stale = Set(hosts.filter { !$0.online && $0.syncGeneration == 0 && !keepHostIds.contains($0.id) }.map(\.id))
        if !stale.isEmpty { forgetHosts(stale) }
    }

    /// Reloads every online host's snapshot; on foreground, in case events
    /// were missed while suspended.
    public func resync(host id: String? = nil) {
        for host in hosts where host.online && (id == nil || host.id == id) {
            sync(host.id)
        }
        for key in pending.keys where id == nil || key.host == id { drain(key) }
    }

    public func host(_ id: String) -> HostState? {
        hosts.first { $0.id == id }
    }

    public func isDeleted(_ thread: String) -> Bool {
        deletedThreads.contains(thread)
    }

    func apply(_ update: RelayUpdate) {
        switch update {
        case .state(let state):
            if connection == .open, state != .open {
                let at = now()
                for index in hosts.indices where hosts[index].online {
                    hosts[index].online = false
                    hosts[index].lastSeen = at
                }
                syncs.removeAll()
                syncingHosts.removeAll()
                for key in Array(loads.keys) { cancelTranscriptLoad(key) }
            }
            connection = state
        case .hosts(let incoming):
            let online = incoming.filter { suppressedHosts[$0.id] == nil }
            let onlineIds = Dictionary(online.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            let known = Set(hosts.map(\.id))
            let at = now()
            for index in hosts.indices {
                if let info = onlineIds[hosts[index].id] {
                    hosts[index].name = info.name
                    hosts[index].online = true
                } else if hosts[index].online {
                    hosts[index].online = false
                    hosts[index].lastSeen = at
                    syncs[hosts[index].id] = nil
                    syncingHosts.remove(hosts[index].id)
                    for key in Array(loads.keys) where key.host == hosts[index].id { cancelTranscriptLoad(key) }
                }
            }
            for info in online where !known.contains(info.id) {
                hosts.append(
                    HostState(
                        id: info.id, name: info.name, online: true, lastSeen: at, snapshot: nil,
                        warps: [], questionBatches: false, error: nil, syncGeneration: 0))
            }
            for info in online where syncs[info.id] == nil {
                sync(info.id)
            }
        case .event(let host, let event, let payload):
            receive(host: host, event: event, payload: payload)
        }
    }

    private func receive(host id: String, event: String, payload: JSONValue) {
        guard suppressedHosts[id] == nil else { return }
        if event == "river-pilot-changed" { dashboardRevision += 1 }
        if event == "river-pilot-sync" {
            guard let cache = turnCache(id), let generation = payload["generation"]?.stringValue,
                let head = payload["head"]?.numberValue
            else { return }
            Task {
                await cache.announced(generation: generation, head: Int64(head))
                await self.updateCacheLag(host: id, cache: cache)
                await pump(cache, host: id)
            }
            return
        }
        guard let sync = syncs[id] else { return }
        if event == "river-pilot-warps" {
            guard let warps = try? payload.decode([Warp].self) else { return }
            if sync.ready { update(host: id) { $0.warps = warps } } else { sync.warps = warps }
            return
        }
        guard event == "river-pilot-event", var runtime = try? payload.decode(RuntimeEvent.self) else { return }
        if runtime.kind == "notification" { runtime.item?.notification = true }
        var deleted = runtime.kind == "threadDeleted" && runtime.deleted == true ? [runtime.threadId] : []
        deleted += (runtime.sidebar ?? []).filter { $0.deleted == true }.map(\.id)
        if !deleted.isEmpty { deleteThreads(deleted) }
        runtime.outstandingRequests = runtime.outstandingRequests?.filter {
            !deletedThreads.contains($0.callerId) && !deletedThreads.contains($0.threadId)
        }
        runtime.sidebar = runtime.sidebar?.map { update in
            deletedThreads.contains(update.id) ? SidebarUpdate(id: update.id, deleted: true) : update
        }
        if deletedThreads.contains(runtime.threadId) {
            runtime = RuntimeEvent(
                kind: "threadDeleted", threadId: runtime.threadId, outstandingRequests: runtime.outstandingRequests, deleted: true)
        }
        applyTranscript(host: id, event: runtime)
        if !sync.ready {
            sync.buffered.append(runtime)
            return
        }
        let setupCleared = runtime.thread.map { $0.setup == nil && host(id)?.thread($0.id)?.setup != nil } ?? false
        update(host: id) { host in
            guard let snapshot = host.snapshot else { return }
            host.snapshot = SnapshotReducer.apply(snapshot, metadataEvent: runtime)
        }
        if setupCleared { reloadTranscript(ThreadKey(host: id, thread: runtime.threadId)) }
        prunePending(ThreadKey(host: id, thread: runtime.threadId))
    }

    /// Applies a batch of deletions, then saves each host's list they
    /// changed once.
    private func deleteThreads(_ ids: [String]) {
        var changed: Set<String> = []
        for id in ids where deletedThreads.insert(id).inserted {
            let deletion = RuntimeEvent(kind: "threadDeleted", threadId: id, deleted: true)
            for index in hosts.indices {
                guard let snapshot = hosts[index].snapshot else { continue }
                let next = SnapshotReducer.apply(snapshot, metadataEvent: deletion)
                if next.sidebarThreads != snapshot.sidebarThreads || next.threads != snapshot.threads {
                    changed.insert(hosts[index].id)
                }
                hosts[index].snapshot = next
            }
            let keys = Set(transcripts.keys).union(loads.keys).union(pending.keys)
            for key in keys where key.thread == id {
                applyTranscript(host: key.host, event: deletion)
            }
        }
        guard let cacheDirectory else { return }
        for host in hosts where changed.contains(host.id) {
            SavedSidebar.save(host, in: cacheDirectory, at: host.online ? now() : host.lastSeen)
        }
    }

    private func reloadTranscript(_ key: ThreadKey) {
        guard let current = transcripts[key] else { return }
        if loads[key] != nil {
            deferredReloads.insert(key)
            return
        }
        guard current.loaded, let host = host(key.host), host.online, syncs[key.host]?.ready == true else { return }
        load(key, state: current, before: nil, generation: host.syncGeneration)
    }

    private func update(host id: String, _ change: (inout HostState) -> Void) {
        guard let index = hosts.firstIndex(where: { $0.id == id }) else { return }
        change(&hosts[index])
    }

    private func sync(_ id: String) {
        let entry = Sync()
        syncs[id] = entry
        syncingHosts.insert(id)
        update(host: id) { $0.error = nil }
        Task {
            do {
                let result = try await relay.call(host: id, "snapshot", args: ["retired": false])
                guard syncs[id] === entry else { return }
                let decoded = try result.decode(Snapshot.self)
                var snapshot = entry.buffered.reduce(decoded) { SnapshotReducer.apply($0, metadataEvent: $1) }
                for thread in deletedThreads {
                    snapshot = SnapshotReducer.apply(snapshot, metadataEvent: RuntimeEvent(kind: "threadDeleted", threadId: thread, deleted: true))
                }
                entry.ready = true
                entry.buffered = []
                syncingHosts.remove(id)
                update(host: id) { host in
                    host.snapshot = snapshot
                    host.questionBatches = snapshot.capabilities?.questionBatches == true
                    host.questionDismiss = snapshot.capabilities?.questionDismiss == true
                    host.warps = entry.warps ?? snapshot.warps ?? []
                    host.error = nil
                    host.syncGeneration += 1
                }
                if let cacheDirectory, let host = host(id) { SavedSidebar.save(host, in: cacheDirectory, at: now()) }
                onHostSynced?(id)
                for key in pending.keys where key.host == id {
                    prunePending(key)
                }
                dropSendsToGoneThreads(host: id, sent: decoded, shown: snapshot)
                for key in pending.keys where key.host == id { drain(key) }
                for key in Array(loads.keys) where key.host == id { cancelTranscriptLoad(key) }
                for key in activeTranscripts where key.host == id {
                    ensureTranscript(key)
                }
                if let cache = turnCache(id) {
                    Task {
                        await cache.behind()
                        await pump(cache, host: id)
                    }
                }
            } catch {
                guard syncs[id] === entry else { return }
                syncs[id] = nil
                syncingHosts.remove(id)
                update(host: id) { $0.error = "Could not load threads: \(error.localizedDescription)" }
            }
        }
    }

    public func dashboard(host id: String, open: [String] = []) async throws -> MobileDashboard {
        guard host(id)?.snapshot?.capabilities?.dashboard == true else { throw DashboardError.unsupported }
        return try await relay.call(host: id, "dashboard", args: ["open": .array(open.map(JSONValue.string))])
            .decode(MobileDashboard.self)
    }

    /// Sends `name` to `host` as it is, for a call the store keeps no state for.
    public func call(host: String, _ name: String, args: JSONValue = [:]) async throws -> JSONValue {
        try await relay.call(host: host, name, args: args)
    }

    /// Whether the host's snapshot has loaded and all buffered events are applied.
    public func isSynced(host id: String) -> Bool {
        syncs[id]?.ready == true
    }

    /// Whether a snapshot request is actively in flight for `id`.
    public func isSyncing(host id: String) -> Bool {
        syncingHosts.contains(id)
    }

    /// Events the host's sync cache is behind the announced head, or 0.
    public func syncLag(host id: String) -> Int {
        cacheLag[id] ?? 0
    }

    /// Whether a transcript is currently loading for this thread.
    public func isTranscriptLoading(_ key: ThreadKey) -> Bool {
        loads[key] != nil
    }

    public func performAction(host: String, _ action: Action) async throws {
        do {
            _ = try await relay.call(host: host, "act", args: ["action": action.json])
        } catch {
            self.error = error.localizedDescription
            throw error
        }
    }

    @discardableResult
    public func act(host: String, _ action: Action) async -> Bool {
        do {
            try await performAction(host: host, action)
            return true
        } catch {
            return false
        }
    }

    /// Per-computer deadline for Stop All / Resume fan-out so one hung route never blocks the rest.
    public static let stopAllPerHostTimeout: Duration = .seconds(15)

    public func stopAll(host: String, perHostTimeout: Duration = ThreadStore.stopAllPerHostTimeout) async throws -> StoppedAll {
        let relay = self.relay
        guard let res = try await withRouteTimeout(perHostTimeout, {
            try await relay.call(host: host, "act", args: ["action": Action.stopAll.json]).decode(StoppedAll.self)
        }) else { throw StoreError.timedOut }
        return res
    }

    public func resumeAll(host: String, perHostTimeout: Duration = ThreadStore.stopAllPerHostTimeout) async throws -> ResumedAll {
        let relay = self.relay
        guard let res = try await withRouteTimeout(perHostTimeout, {
            try await relay.call(host: host, "act", args: ["action": Action.resumeAll.json]).decode(ResumedAll.self)
        }) else { throw StoreError.timedOut }
        return res
    }

    public func stopAll(
        hosts: [HostState], perHostTimeout: Duration = ThreadStore.stopAllPerHostTimeout
    ) async -> (succeeded: Int, result: StoppedAll) {
        let relay = self.relay
        let (ok, vals, failures) = await runHostAction(
            hosts, perHostTimeout: perHostTimeout,
            call: { hostId in try await relay.call(host: hostId, "act", args: ["action": Action.stopAll.json]).decode(StoppedAll.self) },
            failures: \.failures)
        return (ok, StoppedAll(stopped: vals.reduce(0) { $0 + $1.stopped }, paused: vals.reduce(0) { $0 + $1.paused }, failures: failures))
    }

    public func resumeAll(
        hosts: [HostState], perHostTimeout: Duration = ThreadStore.stopAllPerHostTimeout
    ) async -> (succeeded: Int, result: ResumedAll) {
        let relay = self.relay
        let (ok, vals, failures) = await runHostAction(
            hosts, perHostTimeout: perHostTimeout,
            call: { hostId in try await relay.call(host: hostId, "act", args: ["action": Action.resumeAll.json]).decode(ResumedAll.self) },
            failures: \.failures)
        return (ok, ResumedAll(resumed: vals.reduce(0) { $0 + $1.resumed }, failures: failures))
    }

    public static func hostFailureReason(_ error: any Error) -> String {
        switch error as? RelayError {
        case .hostError(_, _, let msg): msg; case .notConnected: "not connected"; case .connectionLost: "connection lost"; default: error.localizedDescription
        }
    }

    private func runHostAction<T: Sendable>(
        _ hosts: [HostState], perHostTimeout: Duration,
        call: @escaping @Sendable (String) async throws -> T, failures extract: (T) -> [String]
    ) async -> (Int, [T], [String]) {
        var vals: [T] = [], failures: [String] = []
        for host in hosts.sorted(by: { $0.id < $1.id }) {
            if Task.isCancelled { break }
            let hostId = host.id
            let label = ThreadHostAvailability.cleanHostDisplayName(host.name) ?? "A computer"
            do {
                if let res = try await withRouteTimeout(perHostTimeout, { try await call(hostId) }) {
                    vals.append(res)
                    failures += extract(res)
                } else {
                    failures.append("\(label): timed out")
                }
            } catch is CancellationError where Task.isCancelled {
                break
            } catch {
                failures.append("\(label): \(Self.hostFailureReason(error))")
            }
        }
        return (vals.count, vals, failures)
    }

    /// Races `work` against `timeout`, cancelling `work` on timeout and preserving outer task cancellation
    /// without blocking on non-cancellable transport continuations.
    private func withRouteTimeout<T: Sendable>(
        _ timeout: Duration, _ work: @escaping @Sendable () async throws -> T
    ) async throws -> T? {
        try Task.checkCancellation()
        let race = RouteTimeoutRace<T>()
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { cont in
                let workTask = Task {
                    do { race.finish(.success(try await work())) }
                    catch is CancellationError { race.finish(.failure(CancellationError())) }
                    catch { race.finish(.failure(error)) }
                }
                let timerTask = Task {
                    do { try await Task.sleep(for: timeout); race.finish(.success(nil)) }
                    catch {}
                }
                race.setTasks(work: workTask, timer: timerTask)
                race.bind(cont)
            }
        } onCancel: {
            race.finish(.failure(CancellationError()))
        }
    }

    public func answer(host: String, threadId: String, id: String, answers: [String: Answer]) async throws {
        guard syncs[host]?.ready == true else {
            throw StoreError.hostNotReady
        }
        if self.host(host)?.questionBatches == true {
            _ = try await relay.call(
                host: host, "answer_question",
                args: ["threadId": .string(threadId), "id": .string(id), "answers": try JSONValue(encoding: answers)])
            return
        }
        guard answers.count == 1, let answer = answers[id] else {
            throw StoreError.batchesUnsupported
        }
        _ = try await relay.call(
            host: host, "answer_question",
            args: ["threadId": .string(threadId), "id": .string(id), "answer": try JSONValue(encoding: answer)])
    }

    /// Resolves a question batch without sending the agent anything.
    public func dismiss(host: String, threadId: String, id: String) async throws {
        guard syncs[host]?.ready == true else {
            throw StoreError.hostNotReady
        }
        guard self.host(host)?.questionDismiss == true else {
            throw StoreError.dismissUnsupported
        }
        _ = try await relay.call(
            host: host, "dismiss_question", args: ["threadId": .string(threadId), "id": .string(id)])
    }

    /// Starts thread `id` on `host` whose first message, `request`, is
    /// `prompt`, in `warp` when given; the host chooses its folder. A retry
    /// with the same IDs finishes the same thread rather than making another.
    public func startThread(
        host: String, id: String, request: String, prompt: String, warp: String? = nil
    ) async throws -> ThreadKey {
        guard syncs[host]?.ready == true else {
            throw StoreError.hostNotReady
        }
        guard self.host(host)?.snapshot?.capabilities?.newThreads == true else {
            throw StoreError.newThreadsUnsupported
        }
        var args: [String: JSONValue] = ["id": .string(id), "request": .string(request), "prompt": .string(prompt)]
        if let warp { args["warp"] = .string(warp) }
        _ = try await relay.call(host: host, "create_thread", args: .object(args))
        return ThreadKey(host: host, thread: id)
    }

    /// Sends `prompt` to the thread and shows it as pending until the host
    /// echoes it back as a transcript item or a steering message. Every send
    /// steers (`Action.send`): it joins a running turn, and on an idle thread
    /// it starts one. A host that lists `commands` gets it through the
    /// outbox, with or without a connection, and so does a host this
    /// connection has no live snapshot of, whatever a saved list says: the
    /// outbox holds it, in order, until the host takes it.
    @discardableResult
    public func send(
        host: String, threadId: String, prompt: String, request: String = UUID().uuidString.lowercased()
    ) -> Task<Void, Never> {
        let key = ThreadKey(host: host, thread: threadId)
        let item = Item(
            id: request, threadId: threadId, kind: .user, text: prompt, state: .complete,
            at: ISO8601DateFormatter().string(from: now()))
        if outbox != nil && (syncs[host]?.ready != true || queuesSends(key)) {
            let command = SendCommand(id: UUID().uuidString.lowercased(), at: now())
            pending[key, default: []].append(PendingSend(item: item, command: command))
            return drainOnceSaved(key, command: command)
        }
        pending[key, default: []].append(PendingSend(item: item))
        return sendBare(key, request: request, prompt: prompt)
    }

    private func sendBare(_ key: ThreadKey, request: String, prompt: String) -> Task<Void, Never> {
        Task {
            do {
                _ = try await relay.call(
                    host: key.host, "act",
                    args: ["action": Action.send(threadId: key.thread, request: request, prompt: prompt).json])
            } catch {
                guard let index = pending[key]?.firstIndex(where: { $0.item.id == request }) else { return }
                pending[key]?[index].error = error.localizedDescription
            }
        }
    }

    /// Drops the kept sends of threads the owner's snapshot no longer has:
    /// a snapshot lists every thread it keeps, a retired one as a title in
    /// `retiredTitles`, and a deletion the phone missed while away must not
    /// keep text no view can reach. A thread stays if either the snapshot
    /// as the host sent it or the one shown after the events buffered
    /// during the sync lists it: an import's reset removes a thread from
    /// the second only until its next event, and a thread made during the
    /// sync is only in the second.
    private func dropSendsToGoneThreads(host id: String, sent: Snapshot, shown: Snapshot) {
        let threads = [sent, shown].reduce(into: Set<String>()) { threads, snapshot in
            threads.formUnion(snapshot.threads.map(\.id))
            threads.formUnion(snapshot.retiredTitles.map { Array($0.keys) } ?? [])
        }
        for (key, sends) in pending where key.host == id && !threads.contains(key.thread) {
            let kept = sends.filter { $0.command == nil }
            guard kept.count != sends.count else { continue }
            Outbox.log.info("dropping \(sends.count - kept.count) unsent messages to deleted thread \(key.thread, privacy: .public)")
            pending[key] = kept.isEmpty ? nil : kept
            saveOutbox()
        }
    }

    /// Deletes a send. One the outbox file still holds comes back as not
    /// sent if the file cannot be rewritten, since it would return on the
    /// next launch.
    public func discardPending(_ key: ThreadKey, id: String) {
        let removed = pending[key]?.first { $0.id == id }
        pending[key]?.removeAll { $0.item.id == id }
        if pending[key]?.isEmpty == true { pending[key] = nil }
        let saved = saveOutbox()
        drain(key)
        guard let removed, removed.command != nil else { return }
        Task {
            guard let reason = await saved.value else { return }
            var kept = removed
            kept.error = "Not deleted: \(reason)"
            pending[key, default: []].append(kept)
        }
    }

    /// Whether a send to this thread goes through the outbox: its host
    /// owns it (`HostState.owns`, a saved list's rows included) and lists
    /// `commands`. Send works for it with no connection.
    public func queuesSends(_ key: ThreadKey) -> Bool {
        guard let host = host(key.host) else { return false }
        return outbox != nil && host.snapshot?.capabilities?.commands == true && host.owns(key.thread)
    }

    /// Sends an undelivered send again as a new command, which only the
    /// user may ask for: the old one's outcome may be unknown. It keeps its
    /// request id, which the host runs once whatever the command. A host
    /// that no longer lists `commands` gets the bare action, and the send
    /// stays in the outbox until that is answered.
    @discardableResult
    public func retry(_ key: ThreadKey, id: String) -> Task<Void, Never> {
        guard outbox != nil && (syncs[key.host]?.ready != true || queuesSends(key)) else { return retryBare(key, id: id) }
        let command = SendCommand(id: UUID().uuidString.lowercased(), at: now())
        change(key, id) {
            $0.command = command
            $0.sentAsQueue = false
            $0.error = nil
        }
        return drainOnceSaved(key, command: command)
    }

    private func retryBare(_ key: ThreadKey, id: String) -> Task<Void, Never> {
        guard delivering[key] == nil, let send = pending[key]?.first(where: { $0.id == id }) else { return Task {} }
        delivering[key] = id
        change(key, id) { $0.error = nil }
        return Task {
            do {
                _ = try await relay.call(host: key.host, "act", args: ["action": Action.send(threadId: key.thread, request: id, prompt: send.item.text).json])
                pending[key]?.removeAll { $0.id == id }
                if pending[key]?.isEmpty == true { pending[key] = nil }
                saveOutbox()
            } catch {
                change(key, id) { $0.error = error.localizedDescription }
            }
            delivering[key] = nil
            await drain(key).value
        }
    }

    private func drainOnceSaved(_ key: ThreadKey, command: SendCommand) -> Task<Void, Never> {
        unsaved.insert(command.id)
        let saved = saveOutbox()
        return Task {
            guard await saved.value == nil else { return }
            await drain(key).value
        }
    }

    /// The send has a command and is neither in flight nor not sent.
    public func isWaiting(_ send: PendingSend, in key: ThreadKey) -> Bool {
        send.command != nil && send.error == nil && delivering[key] != send.id
    }

    /// Sends a thread's oldest undelivered send with the command it was
    /// given, then the next once the host answers. An answered send leaves
    /// at once: the host sends its item ahead of the answer, and a repeat
    /// (`repeated`, or a request id it already holds) brings no new item. A send past a command's
    /// lifetime is not sent, and holds back the sends after it until the
    /// user retries or deletes it.
    ///
    /// An error frame is the host's refusal only when the same command,
    /// sent again at once, gets one too in the same sync generation. A
    /// call to a host that left or reconnected is answered with the same
    /// frame a host refuses with, but just before the `hosts` frame that
    /// ends the sync, so the repeat either waits for the next connection or reaches a
    /// host that answers it from its receipt. A command waits for its
    /// answer however long the host takes. After an error frame from an
    /// earlier sync, the same command goes again at once if the host is
    /// still listed and synced; after a lost connection it goes on the
    /// next one. A host that answers the command is still running never
    /// refuses it: the same command goes again with backoff, up to a
    /// minute apart, and the send shows as waiting.
    @discardableResult
    private func drain(_ key: ThreadKey) -> Task<Void, Never> {
        for send in pending[key] ?? [] where send.error == nil {
            guard let command = send.command, now().timeIntervalSince(command.at) >= SendCommand.lifetime else { continue }
            change(key, send.id) { $0.error = "Not delivered within 24 hours" }
        }
        guard pump != nil, connectionState(for: key.host) == .open, delivering[key] == nil,
            let send = pending[key]?.first(where: { $0.command != nil }),
            let command = send.command, send.error == nil, !unsaved.contains(command.id), host(key.host)?.online == true,
            syncs[key.host]?.ready == true
        else { return Task {} }
        guard queuesSends(key) else {
            guard send.attempted else { return retryBare(key, id: send.id) }
            change(key, send.id) { $0.error = "This host no longer takes queued messages" }
            return Task {}
        }
        delivering[key] = send.id
        var marked: Task<String?, Never>?
        if !send.attempted, var sends = pending[key], let index = sends.firstIndex(where: { $0.id == send.id }) {
            sends[index].attempted = true
            pending[key] = sends
            marked = saveOutbox()
        }
        let generation = host(key.host)?.syncGeneration
        let action = send.sentAsQueue
            ? Action.legacyQueuedSend(threadId: key.thread, request: send.id, prompt: send.item.text)
            : Action.send(threadId: key.thread, request: send.id, prompt: send.item.text).json
        let args: JSONValue = [
            "command": ["id": .string(command.id), "at": .number((command.at.timeIntervalSince1970 * 1000).rounded())],
            "action": action,
        ]
        return Task {
            if let marked, await marked.value != nil {
                delivering[key] = nil
                return
            }
            do {
                _ = try await relay.call(host: key.host, "command", args: args)
                refusedIn[send.id] = nil
                inProgress[send.id] = nil
                pending[key]?.removeAll { $0.id == send.id }
                if pending[key]?.isEmpty == true { pending[key] = nil }
                saveOutbox()
                delivering[key] = nil
                await drain(key).value
            } catch RelayError.hostError(_, _, let message) where message.hasPrefix(SendCommand.stillInProgress) {
                delivering[key] = nil
                let repeats = inProgress[send.id, default: 0]
                inProgress[send.id] = repeats + 1
                try? await Task.sleep(for: min(commandRetry * (1 << min(repeats, 10)), .seconds(60)))
                await drain(key).value
            } catch RelayError.hostError(_, _, let message)
                where syncs[key.host]?.ready == true && host(key.host)?.syncGeneration == generation
            {
                delivering[key] = nil
                if refusedIn.updateValue(generation ?? 0, forKey: send.id) == generation {
                    refusedIn[send.id] = nil
                    change(key, send.id) { $0.error = message }
                }
                await drain(key).value
            } catch RelayError.hostError {
                delivering[key] = nil
                await drain(key).value
            } catch {
                Outbox.log.error("command \(command.id, privacy: .public) to host \(key.host, privacy: .public) waits: \(String(describing: error), privacy: .public)")
                delivering[key] = nil
                if pending[key]?.contains(where: { $0.id == send.id }) != true { await drain(key).value }
            }
        }
    }

    private func change(_ key: ThreadKey, _ id: String, _ edit: (inout PendingSend) -> Void) {
        guard var sends = pending[key], let index = sends.firstIndex(where: { $0.id == id }) else { return }
        edit(&sends[index])
        guard sends != pending[key] else { return }
        pending[key] = sends
        saveOutbox()
    }

    /// Every send that has a command: what the outbox file holds for this store.
    private func outboxEntries() -> [Outbox.Entry] {
        pending.flatMap { key, sends in
            sends.filter { $0.command != nil }.map { Outbox.Entry(host: key.host, send: $0) }
        }
    }

    /// Writes every send that has a command to the outbox file, and
    /// answers why it could not, or `nil` once it did. A send the file did
    /// not take shows as not sent, so the user knows it would not outlive
    /// the app.
    @discardableResult
    private func saveOutbox() -> Task<String?, Never> {
        let entries = outboxEntries()
        guard let outbox, !stopped else { return Task { nil } }
        let (failures, failed) = AsyncStream.makeStream(of: String.self)
        outbox.save(entries) { error in
            if let error { failed.yield(error.localizedDescription) }
            failed.finish()
        }
        return Task {
            for await reason in failures {
                for entry in entries {
                    change(ThreadKey(host: entry.host, thread: entry.send.item.threadId), entry.send.id) {
                        guard $0.command != nil, $0.error == nil else { return }
                        $0.error = "Not saved: \(reason)"
                    }
                }
                return reason
            }
            unsaved.subtract(entries.compactMap { $0.send.command?.id })
            return nil
        }
    }

    private func prunePending(_ key: ThreadKey) {
        guard let current = pending[key], !current.isEmpty else { return }
        let items = transcripts[key]?.items ?? []
        let queued = host(key.host)?.snapshot?.queued.filter { $0.threadId == key.thread } ?? []
        let remaining = PendingSend.undelivered(current, items: items, queued: queued)
        if remaining.count != current.count {
            pending[key] = remaining.isEmpty ? nil : remaining
            saveOutbox()
            drain(key)
        }
    }

    public func transcript(_ key: ThreadKey) -> TranscriptState {
        transcripts[key] ?? TranscriptState()
    }

    /// The store is connected and holds `id`'s current snapshot, as Android's
    /// `HostState.hasCurrentSnapshot`: what a pending request's buttons need
    /// before an answer can reach the computer that asked.
    public func hasCurrentSnapshot(_ id: String) -> Bool {
        guard connectionState(for: id) == .open, let host = host(id) else { return false }
        return host.online && host.error == nil && host.syncGeneration > 0 && host.snapshot != nil && syncs[id]?.ready == true
    }

    /// Retains the visible transcript and refreshes stale data without clearing it.
    public func ensureTranscript(_ key: ThreadKey) {
        guard !deletedThreads.contains(key.thread) else { return }
        activeTranscripts.insert(key)
        cachedOrder.removeAll { $0 == key }
        cachedBytes[key] = nil
        showCachedTurns(key)
        drain(key)
        guard loads[key] == nil, let host = host(key.host), host.online, syncs[key.host]?.ready == true,
            host.thread(key.thread) != nil
        else { return }
        var current = transcripts[key] ?? TranscriptState()
        if current.loaded, current.generation == host.syncGeneration, current.error == nil { return }
        if !current.loaded {
            let metadata = host.snapshot?.items.filter { $0.threadId == key.thread && $0.isMetadata } ?? []
            current.items = TranscriptReducer.merge(current.items, metadata)
        }
        load(key, state: current, before: nil, generation: host.syncGeneration)
    }

    /// The cache of a host whose latest snapshot lists `sync` and `turns`,
    /// opened on first use. A host that serves neither has none, also one
    /// that served them before, and its threads load as they did before
    /// the cache.
    private func turnCache(_ id: String) -> TurnCache? {
        guard !pendingCacheClears.contains(id) else { return nil }
        let capabilities = host(id)?.snapshot?.capabilities
        guard let cacheDirectory, capabilities?.sync == true, capabilities?.turns == true, UUID(uuidString: id) != nil
        else {
            turnCaches[id] = nil
            cacheLag[id] = nil
            return nil
        }
        if let cache = turnCaches[id] { return cache }
        do {
            cacheGenerations[id, default: 0] += 1
            let cache = try TurnCache(
                file: cacheDirectory.appendingPathComponent("\(id).sqlite"), host: id, relay: relay, constrained: linkConstrained)
            turnCaches[id] = cache
            openedCaches.removeAll { $0.cache.cache == nil }
            openedCaches.append((id, WeakTurnCache(cache)))
            budgetGeneration += 1
            let share = Self.cacheBudget / Int64(turnCaches.count)
            for each in turnCaches.values where turnCaches.count > 1 {
                Task { [budgetGeneration] in await each.setBudget(share, generation: budgetGeneration) }
            }
            return cache
        } catch {
            TurnCache.log.error("opening the cache of host \(id, privacy: .public): \(String(describing: error), privacy: .public)")
            return nil
        }
    }

    /// The system marks the network path constrained (Low Data Mode), or
    /// no longer does. While it does, each host's cache fetches the turns
    /// of the thread opened last only; when it clears, the rest.
    public func linkChanged(constrained: Bool) {
        guard constrained != linkConstrained else { return }
        linkConstrained = constrained
        for (id, cache) in turnCaches {
            Task {
                await cache.linkConstrained(constrained)
                if !constrained { await pump(cache, host: id) }
            }
        }
    }

    /// The bytes every host's cache on this phone may hold together, shared
    /// evenly among the caches open.
    public static let cacheBudget = TurnCache.budgetBytes

    /// The bytes the hosts' cache files take on disk.
    public func cacheUsage() async -> Int64 {
        guard let cacheDirectory else { return 0 }
        return await Task.detached {
            let key = URLResourceKey.totalFileAllocatedSizeKey
            let files = (try? FileManager.default.contentsOfDirectory(at: cacheDirectory, includingPropertiesForKeys: [key])) ?? []
            return files.reduce(Int64(0)) { sum, file in
                sum + Int64((try? file.resourceValues(forKeys: [key]).totalFileAllocatedSize) ?? 0)
            }
        }.value
    }

    /// Deletes everything the hosts' caches keep on this phone. A cache
    /// open now is emptied through its connection rather than deleted
    /// under it, then reads its host's rows again. Nothing on the hosts
    /// changes.
    public func clearCache() async throws {
        await SavedSidebar.drain()
        if let legacyCacheDirectory {
            try await withCheckedThrowingContinuation { done in
                SavedSidebar.writer.async {
                    do {
                        try SavedSidebar.removeLegacyDirectoryThrowing(legacyCacheDirectory)
                        done.resume()
                    } catch {
                        done.resume(throwing: error)
                    }
                }
            }
        }
        guard let cacheDirectory else { return }
        for index in hosts.indices where hosts[index].syncGeneration == 0 {
            hosts[index].snapshot = nil
        }
        let live = openedCaches.compactMap { entry in entry.cache.cache.map { (host: entry.host, cache: $0) } }
        let open = Set(live.flatMap { entry in ["", "-wal", "-shm"].map { "\(entry.host).sqlite\($0)" } })
        for file in try FileManager.default.contentsOfDirectory(at: cacheDirectory, includingPropertiesForKeys: nil)
        where !open.contains(file.lastPathComponent) {
            try FileManager.default.removeItem(at: file)
        }
        for entry in live {
            try await entry.cache.clear()
        }
        for (id, cache) in turnCaches {
            Task { await pump(cache, host: id) }
        }
    }

    private func pump(_ cache: TurnCache, host id: String) async {
        await cache.pump { [weak self] in await self?.cachedTurnsChanged(host: id) }
    }

    /// Shows the turns the cache holds for a thread its host owns until
    /// its transcript loads, and asks the host for newer ones.
    private func showCachedTurns(_ key: ThreadKey) {
        guard host(key.host)?.owns(key.thread) == true, let cache = turnCache(key.host)
        else { return }
        let at = now()
        Task {
            show(key, cached: await cache.open(thread: key.thread, at: at))
            await pump(cache, host: key.host)
        }
    }

    private func cachedTurnsChanged(host id: String) async {
        guard let cache = turnCache(id) else { return }
        await updateCacheLag(host: id, cache: cache)
        for key in activeTranscripts where key.host == id && transcripts[key]?.loaded != true {
            show(key, cached: await cache.items(thread: key.thread))
        }
    }

    private func updateCacheLag(host id: String, cache: TurnCache) async {
        let lag = Int(await cache.currentLag())
        guard turnCaches[id] === cache else { return }
        cacheLag[id] = lag
    }

    /// Puts `items`, what the cache holds for a thread now, in place of
    /// the items an unloaded transcript took from the cache before; none
    /// held drops them. An item an event or the snapshot wrote since is
    /// kept as it is, and the cache's copy of it is left out.
    private func show(_ key: ThreadKey, cached items: [Item]) {
        guard activeTranscripts.contains(key), !deletedThreads.contains(key.thread) else { return }
        var current = transcripts[key] ?? TranscriptState()
        let replaced = cachedItems[key] ?? []
        guard !current.loaded, !(items.isEmpty && replaced.isEmpty) else { return }
        let host = host(key.host)
        let snapshot = host?.snapshot?.items.filter { $0.threadId == key.thread } ?? []
        let live = host?.online == true && syncs[key.host]?.ready == true
        let metadata = Set(snapshot.filter(\.isMetadata).map(\.id))
        let kept = current.items.filter { !replaced.contains($0.id) || metadata.contains($0.id) }
        let written = Set(kept.map(\.id))
        let fresh = TurnCache.settled(items, listed: live ? Set(snapshot.map(\.id)) : nil).filter { !written.contains($0.id) }
        cachedItems[key] = Set(fresh.map(\.id))
        let merged = TranscriptReducer.merge(fresh, kept)
        guard merged != current.items else { return }
        current.items = merged
        current.scrollAnchor = current.scrollAnchor?.restored(items: current.items, entries: current.entries)
        transcripts[key] = current
    }

    public func loadEarlier(_ key: ThreadKey) {
        let current = transcripts[key] ?? TranscriptState()
        guard loads[key] == nil, current.loaded, let before = current.before,
            let host = host(key.host), host.online, syncs[key.host]?.ready == true
        else { return }
        guard current.generation == host.syncGeneration else {
            ensureTranscript(key)
            return
        }
        load(key, state: current, before: before, generation: current.generation)
    }

    /// Anchors the transcript at the row the conversation shows on top;
    /// none means it follows the newest row, so its window shrinks back to
    /// the newest entries.
    public func setTranscriptAnchor(_ key: ThreadKey, entryID: String?, itemID: String? = nil) {
        guard let previous = transcripts[key] else { return }
        var current = previous
        if let entryID {
            guard let anchor = TranscriptAnchor.capture(entryID: entryID, itemID: itemID, items: current.items, entries: current.entries) else { return }
            current.scrollAnchor = anchor
        } else {
            current.scrollAnchor = nil
            current.pinToNewest()
        }
        guard current.scrollAnchor != previous.scrollAnchor || current.floor != previous.floor else { return }
        transcripts[key] = current
    }

    /// Shows more of the loaded entries above the conversation's window.
    public func revealEarlier(_ key: ThreadKey) {
        transcripts[key]?.revealEarlier()
    }

    private func load(_ key: ThreadKey, state: TranscriptState, before: Int?, generation: Int) {
        var loading = state
        loading.loading = true
        loading.error = nil
        transcripts[key] = loading
        bufferedTranscriptEvents[key] = []
        let load = TranscriptLoad()
        loads[key] = load
        load.task = Task {
            defer {
                load.stagedItems = []
                load.stagedBytes = 0
                if loads[key] === load {
                    loads[key] = nil
                    bufferedTranscriptEvents[key] = nil
                    if var current = transcripts[key], current.loading {
                        current.loading = false
                        transcripts[key] = current
                    }
                    if deferredReloads.remove(key) != nil, let current = transcripts[key], current.loaded {
                        reloadTranscript(key)
                    } else if activeTranscripts.contains(key), let host = host(key.host), host.online, host.syncGeneration != generation {
                        ensureTranscript(key)
                    }
                    cacheReleasedTranscript(key)
                }
            }
            do {
                var cursor = before
                var pageCount = 0
                while true {
                    try Task.checkCancellation()
                    var args: JSONValue = ["threadId": .string(key.thread)]
                    if let cursor { args = ["threadId": .string(key.thread), "before": .number(Double(cursor))] }
                    cursor = try stageTranscriptPage(
                        try await relay.call(host: key.host, "transcript_page", args: args),
                        key: key, load: load, before: cursor, generation: generation)
                    cacheReleasedTranscript(key)
                    guard loads[key] === load else { return }
                    pageCount += 1
                    if pageCount > 1, load.stagedBytes > cacheByteLimit { throw StoreError.visibleHistoryLimit }
                    guard before == nil, let anchor = transcripts[key]?.scrollAnchor, let cursor, cursor > anchor.seq,
                        !load.stagedItems.contains(where: { $0.id == anchor.itemID }),
                        host(key.host)?.snapshot?.items.contains(where: { $0.threadId == key.thread && $0.id == anchor.itemID }) != true
                    else { break }
                    guard pageCount < anchorPageLimit, load.stagedBytes < cacheByteLimit else {
                        throw StoreError.visibleHistoryLimit
                    }
                }
                guard loads[key] === load, var next = transcripts[key], host(key.host)?.syncGeneration == generation else { return }
                let shownFloor = next.shownFloor
                let notifications = Set(next.items.filter { $0.notification == true }.map(\.id))
                let pageItems = load.stagedItems.map { item in
                    guard item.notification == nil, notifications.contains(item.id) else { return item }
                    var notification = item
                    notification.notification = true
                    return notification
                }
                let metadata = host(key.host)?.snapshot?.items.filter { $0.threadId == key.thread && $0.isMetadata } ?? []
                let merged = before == nil ? TranscriptReducer.merge(metadata, pageItems) : TranscriptReducer.merge(pageItems, next.items)
                next.items = (bufferedTranscriptEvents[key] ?? []).reduce(merged) { TranscriptReducer.apply($0, event: $1) }
                // An earlier page widens what shows to its first row, and never narrows it: a row already
                // shown that is older than the page, such as the snapshot's running tool call or pending
                // question, stays shown, or the next "Load earlier" only reveals it and reads nothing.
                if before != nil { next.show(from: Swift.min(cursor ?? .min, shownFloor)) }
                next.before = cursor
                next.scrollAnchor = next.scrollAnchor?.restored(items: next.items, entries: next.entries)
                next.loaded = true
                next.loading = false
                next.generation = generation
                transcripts[key] = next
                cachedItems[key] = nil
                prunePending(key)
            } catch {
                guard loads[key] === load, var next = transcripts[key] else { return }
                next.loading = false
                if error as? StoreError == .visibleHistoryLimit {
                    self.error = "Could not refresh visible history for \(key.thread) on \(key.host): \(error.localizedDescription)"
                } else {
                    next.error = "Could not load messages: \(error.localizedDescription)"
                }
                transcripts[key] = next
            }
        }
    }

    private func stageTranscriptPage(_ result: JSONValue, key: ThreadKey, load: TranscriptLoad, before: Int?, generation: Int) throws -> Int? {
        guard loads[key] === load, host(key.host)?.syncGeneration == generation else { throw CancellationError() }
        let page = try result.decode(TranscriptPage.self)
        guard page.threadId == key.thread else { throw StoreError.wrongThread(page.threadId, key.thread) }
        if let before, let next = page.before, next >= before { throw StoreError.invalidTranscriptCursor(next, before) }
        load.stagedItems = TranscriptReducer.merge(page.items + (page.related ?? []), load.stagedItems)
        load.stagedBytes = load.stagedItems.reduce(0) { $0 + Self.cacheCost($1) }
        return page.before
    }

    private func applyTranscript(host: String, event: RuntimeEvent) {
        let key = ThreadKey(host: host, thread: event.threadId)
        if event.kind == "threadDeleted" {
            cancelTranscriptLoad(key)
            transcripts[key] = nil
            cachedItems[key] = nil
            let kept = event.deleted == true ? [] : pending[key]?.filter { $0.command != nil } ?? []
            pending[key] = kept.isEmpty ? nil : kept
            saveOutbox()
            activeTranscripts.remove(key)
            cachedOrder.removeAll { $0 == key }
            cachedBytes[key] = nil
            return
        }
        guard var state = transcripts[key] else { return }
        defer { cacheReleasedTranscript(key) }
        if loads[key] != nil { bufferedTranscriptEvents[key, default: []].append(event) }
        let items = TranscriptReducer.apply(state.items, event: event)
        guard items != state.items else { return }
        if cachedItems[key] != nil {
            let before = Dictionary(state.items.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            cachedItems[key]?.subtract(items.filter { before[$0.id] != $0 }.map(\.id))
        }
        state.items = items
        state.scrollAnchor = state.scrollAnchor?.restored(items: state.items, entries: state.entries)
        transcripts[key] = state
    }

    /// Keeps recently viewed transcripts in memory, never on disk.
    public func releaseTranscript(_ key: ThreadKey) {
        setTranscriptAnchor(key, entryID: nil)
        activeTranscripts.remove(key)
        cachedOrder.removeAll { $0 == key }
        cacheReleasedTranscript(key)
    }

    private func cancelTranscriptLoad(_ key: ThreadKey) {
        let load = loads.removeValue(forKey: key)
        load?.task?.cancel()
        load?.stagedItems = []
        load?.stagedBytes = 0
        bufferedTranscriptEvents[key] = nil
        deferredReloads.remove(key)
        if var state = transcripts[key] {
            state.loading = false
            transcripts[key] = state
        }
        cacheReleasedTranscript(key)
    }

    private func cacheReleasedTranscript(_ key: ThreadKey) {
        guard !activeTranscripts.contains(key), let state = transcripts[key] else { return }
        if !cachedOrder.contains(key) { cachedOrder.append(key) }
        let bufferedBytes = (bufferedTranscriptEvents[key] ?? []).reduce(0) { bytes, event in
            bytes + 128 + (event.item.map { Self.cacheCost($0) } ?? 0)
                + (event.items ?? []).reduce(0) { $0 + Self.cacheCost($1) }
                + (event.discarded ?? []).reduce(0) { $0 + $1.utf8.count }
        }
        cachedBytes[key] = state.items.reduce(bufferedBytes + (loads[key]?.stagedBytes ?? 0)) { $0 + Self.cacheCost($1) }
        var bytes = cachedBytes.values.reduce(0, +)
        while cachedOrder.count > cacheCountLimit || bytes > cacheByteLimit {
            let oldest = cachedOrder.removeFirst()
            bytes -= cachedBytes.removeValue(forKey: oldest) ?? 0
            transcripts[oldest] = nil
            cachedItems[oldest] = nil
            cancelTranscriptLoad(oldest)
        }
    }

    private static func cacheCost(_ item: Item) -> Int {
        var bytes = 512 + item.text.utf8.count
        if let tool = item.tool {
            bytes += tool.name.utf8.count + (tool.output?.utf8.count ?? 0) + cacheCost(tool.arguments)
        }
        for question in item.request?.questions ?? [] {
            bytes += question.question.utf8.count
            bytes += (question.options ?? []).reduce(0) { $0 + $1.utf8.count }
            bytes += question.answer?.text.utf8.count ?? 0
            bytes += (question.answer?.selected ?? []).reduce(0) { $0 + $1.utf8.count }
        }
        return bytes
    }

    private static func cacheCost(_ value: JSONValue) -> Int {
        switch value {
        case .string(let text): 32 + text.utf8.count
        case .array(let values): 32 + values.reduce(0) { $0 + cacheCost($1) }
        case .object(let fields): 32 + fields.reduce(0) { $0 + 32 + $1.key.utf8.count + cacheCost($1.value) }
        default: 32
        }
    }
}

public enum StoreError: Error, LocalizedError, Equatable {
    case hostNotReady
    case timedOut
    case batchesUnsupported
    case dismissUnsupported
    case wrongThread(String, String)
    case invalidTranscriptCursor(Int, Int)
    case visibleHistoryLimit
    case newThreadsUnsupported

    public var errorDescription: String? {
        switch self {
        case .hostNotReady: "Wait for the desktop host to reconnect before answering."
        case .timedOut: "timed out"
        case .batchesUnsupported: "Update River Pilot on the desktop host to answer question batches."
        case .dismissUnsupported: "Update River Pilot on the desktop host to close questions without answering."
        case .wrongThread(let got, let wanted): "Transcript page for \(got) does not belong to \(wanted)"
        case .invalidTranscriptCursor(let next, let previous): "Transcript cursor \(next) did not advance before \(previous)"
        case .visibleHistoryLimit: "The visible history could not be refreshed within 20 pages or 8 MiB; cached messages were kept."
        case .newThreadsUnsupported: "Update River Pilot on the computer to start threads from the phone."
        }
    }
}

private final class RouteTimeoutRace<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<T?, any Error>?
    private var settled = false
    private var pending: Result<T?, any Error>?
    private var workTask: Task<Void, Never>?
    private var timerTask: Task<Void, Never>?

    func bind(_ cont: CheckedContinuation<T?, any Error>) {
        let immediate: Result<T?, any Error>? = lock.withLock {
            if let pending { self.pending = nil; return pending }
            continuation = cont
            return nil
        }
        if let immediate { cont.resume(with: immediate) }
    }

    func setTasks(work: Task<Void, Never>, timer: Task<Void, Never>) {
        let shouldCancel: Bool = lock.withLock {
            if settled { return true }
            workTask = work; timerTask = timer
            return false
        }
        if shouldCancel { work.cancel(); timer.cancel() }
    }

    func finish(_ result: Result<T?, any Error>) {
        let (cont, work, timer): (CheckedContinuation<T?, any Error>?, Task<Void, Never>?, Task<Void, Never>?) = lock.withLock {
            guard !settled else { return (nil, nil, nil) }
            settled = true
            let c = continuation; continuation = nil
            let w = workTask; workTask = nil
            let t = timerTask; timerTask = nil
            if c == nil { pending = result }
            return (c, w, t)
        }
        work?.cancel(); timer?.cancel()
        cont?.resume(with: result)
    }
}

private final class WeakTurnCache {
    weak var cache: TurnCache?

    init(_ cache: TurnCache) {
        self.cache = cache
    }
}
