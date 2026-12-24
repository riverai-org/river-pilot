import CryptoKit
import Foundation
import Observation
import os

struct SidebarPosition: Codable, Hashable, Sendable {
    let key: ThreadKey
    let placement: Placement
    var warp: String?
    var dormant: Bool?
}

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
    /// Local invalidation counter. Readings live only in the open Usage sheet.
    public var limitsRevision = 0
    var syncing = false
    /// A refresh keeps the last live metadata. On a new connection it is stale until the first reply.
    var reconnecting = false
    var hasLiveSnapshot: Bool {
        online && !reconnecting && !hubCopy && syncGeneration > 0 && snapshot != nil
    }
    var hasCurrentSnapshot: Bool { hasLiveSnapshot && !syncing && error == nil }
    /// The snapshot is the copy another computer keeps of this one, read
    /// while this one is away. It may be behind, and nothing can be sent to it.
    public var hubCopy = false
    /// Only the desktop's order survives an owner-only snapshot. An empty list means
    /// no order was known; nil means the snapshot supplies its own sidebar.
    var savedOrder: [SidebarPosition]?

    public var hasSidebarOrder: Bool {
        if let savedOrder { return !savedOrder.isEmpty }
        return snapshot?.sidebarThreads?.isEmpty == false
    }

    mutating func replaceSnapshot(_ next: Snapshot) {
        if next.sidebarThreads != nil {
            savedOrder = nil
        } else if savedOrder == nil {
            savedOrder = (snapshot?.sidebarThreads ?? []).sorted {
                ($0.position ?? .max, $0.id, $0.host) < ($1.position ?? .max, $1.id, $1.host)
            }.map {
                SidebarPosition(key: ThreadKey(host: $0.host, thread: $0.id), placement: $0.placement, warp: $0.warp)
            }
        }
        // An away copy has the hub's positions, not the owner's.
        if online { placeRows(in: next) }
        reconnecting = false
        snapshot = next
    }

    private var ownedRows: [String: RiverPilotThread] {
        var rows: [String: RiverPilotThread] = [:]
        for row in snapshot?.sidebarThreads ?? [] where row.host == id { rows[row.id] = row.thread }
        for row in snapshot?.threads ?? [] { rows[row.id] = row }
        return rows
    }

    /// The owner numbers each list separately. Undo can restore a previous slot instead of appending.
    private mutating func placeRows(in next: Snapshot) {
        guard let savedOrder, !savedOrder.isEmpty else { return }
        let previous = ownedRows
        let known = Set(savedOrder.map(\.key))
        let current = Dictionary(next.threads.map { (ThreadKey(host: id, thread: $0.id), $0) }, uniquingKeysWith: { first, _ in first })
        func position(_ slot: SidebarPosition) -> Int? { slot.dormant == true ? nil : current[slot.key]?.position }
        func omitted(_ slot: SidebarPosition) -> Bool {
            slot.key.host == id && current[slot.key] == nil && next.retiredTitles?[slot.key.thread] == nil
        }
        var gaps = Set<Placement>(), placed = Set<String>()
        let retained = savedOrder.compactMap { slot -> SidebarPosition? in
            let key = slot.key
            guard key.host == id, slot.dormant != true else { return slot }
            if omitted(slot) {
                gaps.insert(slot.placement)
                return slot
            }
            let row = current[key]
            if let row, row.placement == slot.placement {
                placed.insert(row.id)
                return SidebarPosition(key: key, placement: slot.placement, warp: row.warp)
            }
            if let row, row.placement != .retired, row.position == nil { return slot }
            // A proxy omission can mean a hidden row or a missed deletion. Keep
            // the slot after a gap for Undo, but never use it to display a row.
            if gaps.contains(slot.placement) {
                return SidebarPosition(key: key, placement: slot.placement, warp: slot.warp, dormant: true)
            }
            return row == nil || row?.placement == .retired ? SidebarPosition(key: key, placement: .retired, warp: slot.warp) : nil
        }
        var groups = Dictionary(grouping: retained, by: \.placement)
        // A live owner can reorder its own rows, never another computer's slots.
        // Leave rows without comparable positions in their saved slots too.
        for place in groups.keys {
            guard var group = groups[place] else { continue }
            let slots = group.indices.filter { position(group[$0]) != nil }
            let local = slots.map { group[$0] }
            let ranked = local.sorted {
                (current[$0.key]?.position ?? .max, $0.key.thread) < (current[$1.key]?.position ?? .max, $1.key.thread)
            }
            if !hubCopy, snapshot?.sidebarThreads == nil, local.allSatisfy({ previous[$0.key.thread]?.position != nil }),
               ranked == local.sorted(by: {
                   (previous[$0.key.thread]?.position ?? .max, $0.key.thread) < (previous[$1.key.thread]?.position ?? .max, $1.key.thread)
               }) { continue }
            for (i, row) in zip(slots, ranked) { group[i] = row }
            groups[place] = group
        }
        let changes = next.threads.filter { row in
            row.placement != .retired && row.position != nil && !placed.contains(row.id)
        }.sorted { ($0.position ?? .max, $0.id) < ($1.position ?? .max, $1.id) }
        var arrivals: [SidebarPosition] = []
        // Only positions from this owner snapshot are comparable. A peer's old
        // position can be stale after the desktop renumbers the list on Undo.
        for row in changes {
            guard let slot = row.position else { continue }
            let item = SidebarPosition(key: ThreadKey(host: id, thread: row.id), placement: row.placement, warp: row.warp)
            if !known.contains(item.key) {
                arrivals.append(item)
                continue
            }
            var group = groups[row.placement] ?? []
            let prior = group.firstIndex { $0.key == item.key && $0.dormant == true }
            if let prior { group.remove(at: prior) }
            let lower = group.lastIndex { (position($0) ?? .max) < slot }.map { $0 + 1 } ?? 0
            let upper = group.firstIndex { (position($0) ?? .min) > slot } ?? group.endIndex
            var index = lower <= upper ? min(max(lower, slot), upper) : min(max(0, slot), group.count)
            // Trust a previous slot only if it fits the current owner neighbors
            // and the requested rank with or without the omitted rows.
            if let prior, lower <= prior, prior <= upper {
                let visible = group[..<prior].count { $0.dormant != true && !omitted($0) }
                if (visible...prior).contains(slot) { index = prior }
            }
            group.insert(item, at: index)
            groups[row.placement] = group
        }
        self.savedOrder = [Placement.active, .backlog, .retired].flatMap { groups[$0] ?? [] } + arrivals
    }

    public init(
        id: String, name: String, online: Bool, lastSeen: Date, snapshot: Snapshot? = nil,
        warps: [Warp] = [], questionBatches: Bool = false, questionDismiss: Bool = false,
        error: String? = nil, syncGeneration: Int = 0, hubCopy: Bool = false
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
        self.hubCopy = hubCopy
    }

    /// Older hosts can rename warps but place moves by stored member, not displayed root.
    public var canMoveWarps: Bool {
        snapshot?.capabilities?.warpEdits == true && snapshot?.capabilities?.rootWarpMoves == true
    }

    /// A thread's row; for a retired thread the snapshot sent as a title,
    /// which the host sends only for a read thread, a retired, read, idle
    /// row with that title.
    public func thread(_ id: String) -> RiverPilotThread? {
        snapshot?.threads.first { $0.id == id } ?? snapshot?.sidebarThreads?.first { $0.id == id }?.thread
            ?? snapshot?.retiredTitles?[id].map { RiverPilotThread(id: id, title: $0, placement: .retired) }
    }

    /// Whether the host sent thread `id`'s full row (with model, effort, and context window).
    /// Threads known only from `sidebarThreads` or `retiredTitles` lack model settings.
    public func hasFullRow(_ id: String) -> Bool {
        snapshot?.threads.contains { $0.id == id } == true
    }

    /// This host owns `id`: its snapshot lists the thread as its own, or
    /// as a retired title, or, in a saved list that holds no `threads`, its
    /// sidebar row names it.
    public func owns(_ id: String) -> Bool {
        snapshot?.threads.contains { $0.id == id } == true || snapshot?.retiredTitles?[id] != nil
            || snapshot?.sidebarThreads?.contains { $0.id == id && $0.host == self.id } == true
    }
}

/// The status of the phone's latest `set_model` request for a thread.
public enum ModelChangeState: Equatable, Sendable {
    /// Sent to the owning host and awaiting its confirmation.
    case saving(id: UUID, requested: ModelSettings)
    /// Connection dropped before the host answered; refreshing the snapshot to check whether it landed.
    case unconfirmed(id: UUID, requested: ModelSettings)
    /// Refused by the owning host (or unconfirmed after refresh); reconciled to the thread's row.
    case refused(id: UUID, message: String)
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
            if applySingleInPlaceItemUpdate(from: oldValue, to: items) {
                return
            }
            (entries, entrySeqs) = TranscriptEntry.grouped(items)
            reframe()
        }
    }

    /// Fast O(1) / O(shown) path when a single already-grouped item updates in place
    /// (streaming assistant text or tool stdout/reasoning deltas), avoiding full-transcript regrouping.
    private mutating func applySingleInPlaceItemUpdate(from oldItems: [Item], to newItems: [Item]) -> Bool {
        guard oldItems.count == newItems.count, !newItems.isEmpty, !entries.isEmpty else { return false }
        // Check from the tail first (99.9% of live streaming updates hit the last 1-3 items).
        var changedIndex: Int?
        for idx in newItems.indices.reversed() {
            if oldItems[idx] != newItems[idx] {
                if changedIndex != nil { return false }
                changedIndex = idx
            }
        }
        guard let idx = changedIndex else {
            revise()
            return true
        }
        let prev = oldItems[idx]
        let next = newItems[idx]
        let role = next.transcriptRole
        guard prev.id == next.id,
              prev.seq == next.seq,
              prev.transcriptRole == role,
              prev.showsAnswers == next.showsAnswers,
              !next.showsAnswers,
              prev.answerTo == next.answerTo,
              (prev.kind == .user || prev.kind == .peer) == (next.kind == .user || next.kind == .peer)
        else { return false }

        if role == .update {
            guard let entryIdx = entries.lastIndex(where: {
                if case .item(let existing) = $0 { return existing.id == next.id }
                return false
            }) else { return false }
            shown = []
            entries[entryIdx] = .item(next)
            reframe()
            return true
        } else {
            let prevActive = prev.state == .running || prev.state == .pending
            let nextActive = next.state == .running || next.state == .pending
            guard prevActive == nextActive else { return false }
            // `.work(id:itemIDs:running:)` holds IDs only, so `entries` and `shown` are unchanged;
            // bump `revision` once so open work details / streaming summaries observe the new `items`.
            revise()
            return true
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
    /// The loaded pages are the copy another computer keeps of the thread,
    /// read while its own computer is away. They may be behind.
    public var hubCopy = false { didSet { revise() } }
    public var scrollAnchor: TranscriptAnchor? { didSet { reframe(fromAnchorOnly: true) } }
    public private(set) var revision = 0
    /// Monotonic counter incremented only when rendered transcript entries, window bounds,
    /// items, or loading/error state change (not when `scrollAnchor` updates without moving `shown`).
    public private(set) var renderRevision = 0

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

    private mutating func reframe(fromAnchorOnly: Bool = false) {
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
        if fromAnchorOnly, shown.startIndex == start, shown.count == entries.count - start {
            revise(render: false)
            return
        }
        shown = entries[start...]
    }

    private static let revisions = OSAllocatedUnfairLock(initialState: 0)

    private mutating func revise(render: Bool = true) {
        let next = Self.revisions.withLock { last in
            last += 1
            return last
        }
        revision = next
        if render { renderRevision = next }
    }

    public static func == (lhs: Self, rhs: Self) -> Bool { lhs.revision == rhs.revision }

    public func hash(into hasher: inout Hasher) { hasher.combine(revision) }
}

public struct ThreadKey: Codable, Hashable, Sendable {
    public var host: String
    public var thread: String

    public init(host: String, thread: String) {
        self.host = host
        self.thread = thread
    }
}

/// Per-thread `@Observable` slice isolating an open `ThreadView` from `store.hosts`
/// and `store.transcripts` churn caused by concurrent background workers on the same host.
@MainActor
@Observable
public final class ObservedThreadSlice {
    public let key: ThreadKey
    public fileprivate(set) var hostThreadRevision = 0
    public fileprivate(set) var transcript = TranscriptState()
    public fileprivate(set) var pending: [PendingSend] = []
    public fileprivate(set) var isTranscriptLoading = false
    @ObservationIgnored fileprivate var lastFingerprint: ObservedHostThreadFingerprint?

    fileprivate init(key: ThreadKey) { self.key = key }
}

private struct WeakObservedThreadSlice {
    weak var slice: ObservedThreadSlice?
}

fileprivate struct ObservedHostThreadFingerprint: Equatable {
    let hasHost: Bool
    let hostName: String?
    let online: Bool
    let syncing: Bool
    let error: String?
    let syncGeneration: Int
    let hubCopy: Bool
    let syncReady: Bool
    let silentAt: Date?
    let connectionState: ConnectionState
    let stopped: Bool
    let capabilities: Capabilities?
    let warpName: String?
    let ownsThread: Bool
    let thread: RiverPilotThread?
    let queued: [QueuedMessage]
    let pendingRequests: [Item]
    let deliveringId: String?
}

private struct HostAvailabilityFingerprint: Equatable {
    let id: String
    let online: Bool
    let syncing: Bool
    let hasError: Bool
    let syncGeneration: Int
    let hubCopy: Bool
    let hasSnapshot: Bool
    let dashboardCapable: Bool?
}

/// Everything the UI renders: connection, hosts and their snapshots,
/// transcripts, and sends in flight. Drives `RelayClient`.
@MainActor
@Observable
public final class ThreadStore {
    public private(set) var connection: ConnectionState = .connecting {
        didSet {
            hostAvailabilityRevision &+= 1
            refreshAllObservedSlicesHostState()
        }
    }
    public private(set) var hostConnections: [String: ConnectionState] = [:] {
        didSet {
            hostAvailabilityRevision &+= 1
            refreshAllObservedSlicesHostState()
        }
    }
    public private(set) var hosts: [HostState] = [] {
        didSet {
            rebuildNonReactiveHosts()
            refreshAllObservedSlicesHostState()
        }
    }
    /// Live route information only. The phone being offline says nothing
    /// about whether a computer is responding to its peers.
    public private(set) var silentAt: [String: Date] = [:] {
        didSet { refreshAllObservedSlicesHostState() }
    }
    /// Hosts whose initial or refreshed snapshot call is currently in flight.
    public var syncingHosts: Set<String> { Set(hosts.lazy.filter(\.syncing).map(\.id)) }
    public private(set) var transcripts: [ThreadKey: TranscriptState] = [:] {
        didSet { refreshObservedSlicesTranscripts() }
    }
    public private(set) var pending: [ThreadKey: [PendingSend]] = [:] {
        didSet { refreshObservedSlicesPending() }
    }
    /// What the phone is doing with each thread's queued messages (`QueueControl`).
    public internal(set) var queueControls: [ThreadKey: QueueControl] = [:]
    /// The last thing asked of each queued message, by `QueuedAction`'s thread and request: the next waits for it.
    @ObservationIgnored var queueChains: [String: (id: UUID, task: Task<Void, Never>)] = [:]
    /// Computers that refused a send that waits for the turn: none is offered to them again.
    var afterTurnRefused: Set<String> = []
    /// Pending or recently refused `set_model` requests per thread.
    public private(set) var modelChanges: [ThreadKey: ModelChangeState] = [:]
    public private(set) var composers: [ThreadKey: ComposerSession] = [:]

    public func needsDraftRecovery(_ key: ThreadKey) -> Bool {
        guard composers[key]?.hasUnsentWork == true, let owner = host(key.host) else { return false }
        if let row = owner.snapshot?.threads.first(where: { $0.id == key.thread }) { return row.placement == .retired }
        return hasCurrentSnapshot(key.host) || isDeleted(key.thread) || owner.snapshot?.retiredTitles?[key.thread] != nil
    }

    public func editComposer(_ key: ThreadKey) -> ComposerSession {
        if let session = composers[key] { return session }
        let session = ComposerSession()
        composers[key] = session
        return session
    }

    public internal(set) var moving: Set<ThreadKey> = []
    public let placementUndo = PlacementHistory()
    public var error: String?
    /// The PR list and Needs you must consult the same refresh results.
    public let dashboard = DashboardStore()
    public private(set) var dashboardRevision = 0
    /// Bumped only when sidebar-visible metadata changes (not on non-control `item` events,
    /// and rate-limited during high-frequency `tools` bursts).
    public private(set) var sidebarRevision = 0
    /// Bumped only when thread existence (`threads` IDs, `retiredTitles`, `deletedThreads`, or host snapshots) changes.
    public private(set) var threadMembershipRevision = 0
    /// Bumped only when host availability/sync/connection/capability state changes (never on `tools` / `status` / `item` churn).
    public private(set) var hostAvailabilityRevision = 0
    /// Bumped when `notification` agent notices arrive.
    public private(set) var noticesRevision = 0
    @ObservationIgnored private var nonReactiveHostsStorage: [HostState] = []
    @ObservationIgnored private var nonReactiveHostsById: [String: HostState] = [:]
    @ObservationIgnored private var lastHostAvailability: [HostAvailabilityFingerprint] = []
    @ObservationIgnored private var hostLiveThreadIDsCache: [String: (revision: Int, ids: Set<String>)] = [:]
    @ObservationIgnored private var observedSlices: [ThreadKey: WeakObservedThreadSlice] = [:]
    @ObservationIgnored private var lastToolsSidebarBumpTime: ContinuousClock.Instant?
    @ObservationIgnored private var pendingToolsSidebarTask: Task<Void, Never>?
    /// Raised each time a computer says what it needs of the user changed
    /// (`river-pilot-needs-changed`, `phone_feed.rs`): one request can take
    /// another's place with no snapshot and the same counts.
    public private(set) var needsRevision = 0
    /// Monotonic counter incremented when a host snapshot or `thread` event updates a thread row,
    /// preventing a late `set_model` reply from overwriting a newer owner event.
    @ObservationIgnored var cachedPlacementEdits: (fingerprint: Int, map: [ThreadKey: [PlacementEdit]])?
    private var threadEventEpochs: [ThreadKey: Int] = [:]
    /// Invoked on `@MainActor` whenever a host finishes loading a snapshot.
    public var onHostSynced: ((String) -> Void)?
    /// Told of each action the user took here, for usage analytics, which
    /// drop it unless the user turned them on (`UsageAnalytics`). An event
    /// carries no thread, text or computer.
    public var onUsage: ((UsageEvent) -> Void)?
    private var stopped = false {
        didSet {
            hostAvailabilityRevision &+= 1
            refreshAllObservedSlicesHostState()
        }
    }

    private let relay: any RelayTransport
    let now: @Sendable () -> Date
    /// Where each host's `TurnCache` file lives; `nil` keeps nothing on disk.
    private let cacheDirectory: URL?
    /// Legacy purgeable `Caches` folder cleaned on `clearCache()` and `forgetHosts(_:)`.
    private let legacyCacheDirectory: URL?
    private var turnCaches: [String: TurnCache] = [:]
    private var cacheLag: [String: Int] = [:]
    private let outbox: Outbox?
    /// The send each thread has in flight; a thread's sends go one at a
    /// time, in order, as the host queues them in the order they arrive.
    private var delivering: [ThreadKey: String] = [:] {
        didSet { refreshAllObservedSlicesHostState() }
    }
    /// Command ids not yet in the outbox file; none is sent before it is.
    private var unsaved: Set<String> = []
    /// The sync generation in which a send's command last got an error frame.
    private var refusedIn: [String: Int] = [:]
    /// Repeats of each send the host answered as still running, for its backoff.
    private var inProgress: [String: Int] = [:]
    let commandRetry: Duration
    let createThreadTimeout: Duration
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
    private var syncs: [String: Sync] = [:] {
        didSet {
            hostAvailabilityRevision &+= 1
            refreshAllObservedSlicesHostState()
        }
    }
    /// The computers listed as away, whose lister was asked for its copy:
    /// ready once that copy shows. One the lister refused stays, not ready,
    /// so it is not asked again until the computer is listed anew.
    private var hubCopies: [String: HubCopy] = [:]
    private(set) var loads: [ThreadKey: TranscriptLoad] = [:] {
        didSet { refreshObservedSlicesLoading() }
    }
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
        /// A page staged was another computer's copy.
        var stale = false
    }
    private var bufferedTranscriptEvents: [ThreadKey: [RuntimeEvent]] = [:]
    private var deletedThreads: Set<String> = []
    private var pump: Task<Void, Never>?
    private var hostConnectionPump: Task<Void, Never>?
    /// Hosts currently suppressed while an asynchronous `MultiRelay.removePairing` and its
    /// buffered-update drain complete, keyed by monotonic suppression generation so a re-pairing
    /// or newer suppression is never cleared by an older forget completion.
    private(set) var suppressedHosts: [String: UInt64] = [:]
    private var suppressionGeneration: UInt64 = 0

    private final class Sync {
        var ready = false
        var readingPositions = false
        var positionsChanged = false
        var forwardedPositions: [String: Int] = [:]
        var buffered: [RuntimeEvent] = []
        var warps: [Warp]?
    }

    private final class HubCopy {
        var ready = false
    }

    /// What a stopped store hands the store that replaces it: its unsent
    /// sends, as it last gave them to the outbox.
    public struct OutboxHandover: Sendable {
        fileprivate let entries: [Outbox.Entry]
        /// The new threads still waiting for their computer.
        fileprivate var threads: [QueuedThread] = []
    }

    /// `handover`, from the store this one replaces, stands in for reading
    /// the outbox file: the new store never waits on the old one's writes,
    /// which still land before any it makes.
    public init(
        relay: any RelayTransport, cacheDirectory: URL? = nil, legacyCacheDirectory: URL? = nil,
        outbox: Outbox? = nil, handover: OutboxHandover? = nil,
        commandRetry: Duration = .seconds(5), createThreadTimeout: Duration = .seconds(18),
        now: @escaping @Sendable () -> Date = { Date() }
    ) {
        self.commandRetry = commandRetry
        self.createThreadTimeout = createThreadTimeout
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
        var quarantined: [String] = []
        do {
            loaded = try handover?.entries ?? outbox?.load(onQuarantined: { quarantined.append($0.description) }) ?? []
            if !quarantined.isEmpty {
                failure = quarantined.joined(separator: "\n")
            }
        } catch let unreadable as OutboxError {
            failure = unreadable.description
        } catch {
            failure = "Unsent messages could not be read; until the app restarts, Send needs a connection: \(error)"
            outbox = nil
        }
        self.outbox = outbox
        self.now = now
        queuedThreads = handover?.threads ?? outbox?.loadThreads() ?? []
        placementUndo.onQueueRemoval = { [weak self] in self?.drainPlacementUndos() }
        self.error = failure
        for entry in loaded {
            pending[ThreadKey(host: entry.host, thread: entry.send.item.threadId), default: []].append(entry.send)
        }
        hosts = cacheDirectory.map(SavedSidebar.hosts(in:)) ?? []
        rebuildNonReactiveHosts()
        if !hosts.isEmpty { threadMembershipRevision += 1 }
        if let handover, !handover.entries.isEmpty { confirm(handover) }
        if let handover, !handover.threads.isEmpty { confirmQueuedThreads() }
    }

    // MARK: - Per-Thread Observation & Membership Cache

    /// Non-reactive snapshot of `hosts` for callers that establish their own narrow observation
    /// (`ObservedThreadSlice` or `threadMembershipRevision`).
    public var nonReactiveHosts: [HostState] { nonReactiveHostsStorage }

    /// Non-reactive O(1) lookup of a host by ID without subscribing the caller to `store.hosts`.
    public func nonReactiveHost(_ id: String) -> HostState? { nonReactiveHostsById[id] }

    /// Returns a reusable `@Observable` slice scoped strictly to `key`.
    public func observedSlice(for key: ThreadKey) -> ObservedThreadSlice {
        if let existing = observedSlices[key]?.slice {
            return existing
        }
        observedSlices = observedSlices.filter { $0.value.slice != nil }
        let slice = ObservedThreadSlice(key: key)
        slice.lastFingerprint = computeFingerprint(for: key)
        slice.transcript = transcripts[key] ?? TranscriptState()
        slice.pending = pending[key] ?? []
        slice.isTranscriptLoading = loads[key] != nil
        observedSlices[key] = WeakObservedThreadSlice(slice: slice)
        return slice
    }

    /// O(1) check whether `hostId`'s synced snapshot contains `threadId` (either active/backlog or retired),
    /// without merging or copying `retiredTitles`. Returns `true` when the host has not synced a snapshot yet.
    func hostContainsAnyThread(hostId: String, threadId: String) -> Bool {
        guard let host = nonReactiveHostsById[hostId], host.syncGeneration > 0, let snapshot = host.snapshot else {
            return true
        }
        if snapshot.retiredTitles?[threadId] != nil { return true }
        let rev = threadMembershipRevision
        if let cached = hostLiveThreadIDsCache[hostId], cached.revision == rev {
            return cached.ids.contains(threadId)
        }
        let ids = Set(snapshot.threads.lazy.map(\.id))
        hostLiveThreadIDsCache[hostId] = (rev, ids)
        return ids.contains(threadId)
    }

    private func rebuildNonReactiveHosts() {
        nonReactiveHostsStorage = hosts
        var byId: [String: HostState] = [:]
        byId.reserveCapacity(hosts.count)
        var nextAvail: [HostAvailabilityFingerprint] = []
        nextAvail.reserveCapacity(hosts.count)
        for h in hosts {
            byId[h.id] = h
            nextAvail.append(HostAvailabilityFingerprint(
                id: h.id,
                online: h.online,
                syncing: h.syncing,
                hasError: h.error != nil,
                syncGeneration: h.syncGeneration,
                hubCopy: h.hubCopy,
                hasSnapshot: h.snapshot != nil,
                dashboardCapable: h.snapshot?.capabilities?.dashboard))
        }
        nonReactiveHostsById = byId
        if nextAvail != lastHostAvailability {
            lastHostAvailability = nextAvail
            hostAvailabilityRevision &+= 1
        }
    }

    private func computeFingerprint(for key: ThreadKey) -> ObservedHostThreadFingerprint {
        let h = nonReactiveHostsById[key.host]
        let snap = h?.snapshot
        let row = h?.thread(key.thread)
        let warpName: String? = {
            guard let warp = row?.warp, let warps = h?.warps else { return nil }
            return warps.first(where: { $0.id == warp })?.name
        }()
        let threadQueued = snap?.queued.filter { $0.threadId == key.thread } ?? []
        let threadPending = snap?.items.filter { $0.threadId == key.thread && $0.isPendingRequest } ?? []
        return ObservedHostThreadFingerprint(
            hasHost: h != nil,
            hostName: h?.name,
            online: h?.online ?? false,
            syncing: h?.syncing ?? false,
            error: h?.error,
            syncGeneration: h?.syncGeneration ?? 0,
            hubCopy: h?.hubCopy ?? false,
            syncReady: syncs[key.host]?.ready == true,
            silentAt: silentAt[key.host],
            connectionState: hostConnections[key.host] ?? connection,
            stopped: stopped,
            capabilities: snap?.capabilities,
            warpName: warpName,
            ownsThread: h?.owns(key.thread) ?? false,
            thread: row,
            queued: threadQueued,
            pendingRequests: threadPending,
            deliveringId: delivering[key]
        )
    }

    private func refreshAllObservedSlicesHostState() {
        guard !observedSlices.isEmpty else { return }
        for (key, box) in observedSlices {
            guard let slice = box.slice else { continue }
            let next = computeFingerprint(for: key)
            if next != slice.lastFingerprint {
                slice.lastFingerprint = next
                slice.hostThreadRevision &+= 1
            }
        }
    }

    private func refreshObservedSlicesTranscripts() {
        guard !observedSlices.isEmpty else { return }
        for (key, box) in observedSlices {
            guard let slice = box.slice else { continue }
            let next = transcripts[key] ?? TranscriptState()
            if slice.transcript.revision != next.revision {
                slice.transcript = next
            }
        }
    }

    private func refreshObservedSlicesPending() {
        guard !observedSlices.isEmpty else { return }
        for (key, box) in observedSlices {
            guard let slice = box.slice else { continue }
            let next = pending[key] ?? []
            if slice.pending != next {
                slice.pending = next
            }
        }
    }

    private func refreshObservedSlicesLoading() {
        guard !observedSlices.isEmpty else { return }
        for (key, box) in observedSlices {
            guard let slice = box.slice else { continue }
            let next = loads[key] != nil
            if slice.isTranscriptLoading != next {
                slice.isTranscriptLoading = next
            }
        }
    }

    private func bumpSidebarForTools() {
        let nowInstant = ContinuousClock.now
        if let last = lastToolsSidebarBumpTime, nowInstant - last < .milliseconds(200) {
            guard pendingToolsSidebarTask == nil else { return }
            let remaining = .milliseconds(200) - (nowInstant - last)
            pendingToolsSidebarTask = Task { @MainActor [weak self] in
                try? await Task.sleep(for: remaining)
                guard !Task.isCancelled, let self else { return }
                self.pendingToolsSidebarTask = nil
                self.lastToolsSidebarBumpTime = ContinuousClock.now
                self.sidebarRevision += 1
            }
            return
        }
        pendingToolsSidebarTask?.cancel()
        pendingToolsSidebarTask = nil
        lastToolsSidebarBumpTime = nowInstant
        sidebarRevision += 1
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
                if self.hostConnections != map {
                    self.hostConnections = map
                    self.sidebarRevision += 1
                }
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
        let handover = OutboxHandover(entries: outboxEntries(), threads: queuedThreads)
        stop()
        return handover
    }

    public func stop() {
        stopped = true
        pendingToolsSidebarTask?.cancel()
        pendingToolsSidebarTask = nil
        silentAt.removeAll()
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
        placementUndo.remove { ids.contains($0.key.host) }
        var targetGenerations: [String: Int] = [:]
        for id in ids {
            syncs.removeValue(forKey: id)
            hubCopies.removeValue(forKey: id)
            hostConnections.removeValue(forKey: id)
            silentAt[id] = nil
            let nextGen = cacheGenerations[id, default: 0] + 1
            cacheGenerations[id] = nextGen
            targetGenerations[id] = nextGen
        }
        for key in Array(modelChanges.keys) where ids.contains(key.host) { modelChanges.removeValue(forKey: key) }
        for key in Array(threadEventEpochs.keys) where ids.contains(key.host) { threadEventEpochs.removeValue(forKey: key) }
        hosts.removeAll { ids.contains($0.id) }
        sidebarRevision += 1
        threadMembershipRevision += 1
        composers = composers.filter { !ids.contains($0.key.host) }
        dropQueuedThreads(hosts: ids)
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
            if state != .open { silentAt.removeAll() }
            if connection == .open, state != .open {
                let at = now()
                for index in hosts.indices where hosts[index].online {
                    hosts[index].online = false
                    hosts[index].syncing = false
                    hosts[index].lastSeen = at
                }
                syncs.removeAll()
                hubCopies.removeAll()
                for key in Array(loads.keys) { cancelTranscriptLoad(key) }
            }
            if connection != state {
                connection = state
                sidebarRevision += 1
            }
            drainPlacementUndos()
        case .hosts(let incoming):
            // A computer listed as away does not answer: it stays offline here,
            // and the one that lists it is asked for its copy.
            let listed = incoming.filter { suppressedHosts[$0.id] == nil }
            let online = listed.filter { !$0.isAway }
            let onlineIds = Dictionary(online.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            let away = Dictionary(
                listed.filter { $0.isAway && onlineIds[$0.id] == nil }.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            silentAt = onlineIds.merging(away) { current, _ in current }.compactMapValues {
                ISODate.parse($0.silentSince)?.addingTimeInterval(15)
            }
            let known = Set(hosts.map(\.id))
            let at = now()
            for index in hosts.indices {
                if let info = onlineIds[hosts[index].id] {
                    hosts[index].name = info.name
                    if !hosts[index].online { hosts[index].reconnecting = true }
                    hosts[index].online = true
                } else {
                    if let info = away[hosts[index].id] { hosts[index].name = info.name }
                    guard hosts[index].online else { continue }
                    hosts[index].online = false
                    hosts[index].syncing = false
                    hosts[index].lastSeen = at
                    syncs[hosts[index].id] = nil
                    for key in Array(loads.keys) where key.host == hosts[index].id { cancelTranscriptLoad(key) }
                }
            }
            for id in Array(hubCopies.keys) where away[id] == nil {
                hubCopies[id] = nil
                guard onlineIds[id] == nil else { continue }
                for key in Array(loads.keys) where key.host == id { cancelTranscriptLoad(key) }
            }
            for info in listed where away[info.id] != nil && hubCopies[info.id] == nil {
                readHubCopy(info.id, name: info.name)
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
            sidebarRevision += 1
            threadMembershipRevision += 1
            drainPlacementUndos()
        case .event(let host, let event, let payload):
            receive(host: host, event: event, payload: payload)
        }
    }

    // A forwarded event has the hub's position, not the owner's. Use its metadata,
    // but ask the owner for a slot when a row arrives or switches lists.
    private static func applying(
        _ event: RuntimeEvent, to snapshot: Snapshot, ordered: Bool, sync: Sync, refresh: inout Bool
    ) -> Snapshot {
        var event = event
        if ordered, snapshot.sidebarThreads == nil, let row = event.thread {
            let old = snapshot.threads.first { $0.id == row.id }
            event.thread?.position = old?.placement == row.placement ? old?.position : nil
            let placement = old?.placement ?? (snapshot.retiredTitles?[row.id] == nil ? nil : .retired)
            // Older direct connections also omit the sidebar. Confirm changed
            // positions with the owner rather than accepting a hub's slot.
            let previous = row.position.flatMap { sync.forwardedPositions.updateValue($0, forKey: row.id) }
            if placement != row.placement {
                refresh = true
            } else if let position = row.position {
                // The first metadata update establishes the hub's coordinates.
                // A position-only event can be the first move from a legacy host.
                if let previous { refresh = refresh || position != previous }
                else if position != old?.position && event.thread == old { refresh = true }
            }
        }
        return SnapshotReducer.apply(snapshot, metadataEvent: event)
    }

    private func receive(host id: String, event: String, payload: JSONValue) {
        guard suppressedHosts[id] == nil else { return }
        if event == "river-pilot-changed" { dashboardRevision += 1 }
        if event == "river-pilot-needs-changed" { needsRevision += 1 }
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
        if event == "river-pilot-limits-changed" {
            update(host: id) { $0.limitsRevision += 1 }
            return
        }
        if event == "river-pilot-warps" {
            guard let warps = try? payload.decode([Warp].self) else { return }
            if sync.ready { update(host: id, bumpsSidebar: true) { $0.warps = warps } } else { sync.warps = warps }
            return
        }
        guard event == "river-pilot-event" else { return }
        if sync.ready,
           let rawKind = payload["kind"]?.stringValue,
           payload["outstandingRequests"] == nil,
           payload["sidebar"] == nil,
           payload["queued"] == nil,
           payload["thread"] == nil,
           payload["discarded"] == nil
        {
            // Fast O(1) drop for telemetry/model-internal events that neither `SnapshotReducer`
            // nor `TranscriptReducer` consumes (~39% of live daemon event volume).
            if (rawKind == "modelItem" || rawKind == "usage" || rawKind == "context"
                || rawKind == "call" || rawKind == "placeholderItem"),
               payload["status"] == nil,
               (payload["threadId"]?.stringValue.map { loads[ThreadKey(host: id, thread: $0)] == nil } ?? true)
            {
                return
            }
            // Fast O(1) pre-decode path for unopened background worker threads: avoids decoding
            // multi-kilobyte `Item` / tool output payloads or running `Snapshot.==` across thousands of threads.
            if rawKind == "item",
               let threadId = payload["threadId"]?.stringValue,
               !deletedThreads.contains(threadId)
            {
                let key = ThreadKey(host: id, thread: threadId)
                if transcripts[key] == nil,
                   loads[key] == nil,
                   cachedItems[key] == nil,
                   bufferedTranscriptEvents[key] == nil,
                   pending[key]?.isEmpty != false
                {
                    let itemObj = payload["item"]
                    let itemKind = itemObj?["kind"]?.stringValue
                    let itemState = itemObj?["state"]?.stringValue
                    if itemKind == "reasoning" || itemKind == "assistant" || itemKind == "peer" || itemKind == "user" {
                        return
                    }
                    if itemKind == "tool",
                       itemState != "pending",
                       itemState != "running",
                       let itemId = itemObj?["id"]?.stringValue
                    {
                        if let hIdx = hosts.firstIndex(where: { $0.id == id }),
                           var snap = hosts[hIdx].snapshot
                        {
                            let beforeCount = snap.items.count
                            snap.items.removeAll { $0.threadId == threadId && $0.id == itemId }
                            if snap.items.count != beforeCount {
                                hosts[hIdx].snapshot = snap
                            }
                        }
                        return
                    }
                }
            }
        }
        guard var runtime = try? payload.decode(RuntimeEvent.self) else { return }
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
        let key = ThreadKey(host: id, thread: runtime.threadId)
        if runtime.thread != nil { threadEventEpochs[key, default: 0] += 1 }
        let hasMetadataItem = runtime.item?.isMetadata == true || runtime.items?.contains(where: \.isMetadata) == true
        let isToolsOnly = runtime.kind == "tools"
            && runtime.thread == nil
            && runtime.sidebar == nil
            && runtime.status == nil
            && !hasMetadataItem
        let affectsSidebar = runtime.queued == nil
            && !isToolsOnly
            && !(runtime.kind == "item" && !hasMetadataItem)
            && !(runtime.kind == "notification" && !hasMetadataItem)
        let affectsMembership = runtime.kind == "thread" || runtime.kind == "threadDeleted" || runtime.sidebar != nil
        let affectsNotices = runtime.kind == "notification"
        var refresh = false
        var didChangeHost = false
        update(host: id, bumpsSidebar: affectsSidebar, bumpsNotices: affectsNotices) { host in
            guard let snapshot = host.snapshot else { return }
            let next = Self.applying(runtime, to: snapshot, ordered: host.hasSidebarOrder, sync: sync, refresh: &refresh)
            if next != snapshot {
                host.snapshot = next
                didChangeHost = true
            }
        }
        if didChangeHost {
            if isToolsOnly { bumpSidebarForTools() }
            if affectsMembership { threadMembershipRevision += 1 }
        }
        if refresh { refreshPositions(id, sync: sync) }
        if setupCleared { reloadTranscript(key) }
        if runtime.item?.kind == .question || runtime.item?.kind == .approval
            || runtime.items != nil || runtime.discarded != nil || runtime.status?.endsTurn == true,
           let snapshot = host(id)?.snapshot { pruneAnswers(key, snapshot) }
        prunePending(key)
    }

    private func pruneAnswers(_ key: ThreadKey, _ snapshot: Snapshot, reconcileUnknown: Bool = false) {
        guard let composer = composers[key], !needsDraftRecovery(key) else { return }
        let pendingIDs = Set(
            snapshot.items.filter { $0.threadId == key.thread && $0.isPendingRequest }.map(\.id)
        )
        composer.prunePendingRequests(keeping: pendingIDs, reconcileUnknown: reconcileUnknown)
    }

    /// Applies a batch of deletions, then saves each host's list they
    /// changed once.
    private func deleteThreads(_ ids: [String]) {
        placementUndo.remove { ids.contains($0.key.thread) }
        var changed: Set<String> = []
        // A draft or upload can start after a retirement request left the phone.
        composers = composers.filter { !ids.contains($0.key.thread) || $0.value.hasUnsentWork }
        for id in ids where deletedThreads.insert(id).inserted {
            let deletion = RuntimeEvent(kind: "threadDeleted", threadId: id, deleted: true)
            for index in hosts.indices {
                guard let snapshot = hosts[index].snapshot else { continue }
                let next = SnapshotReducer.apply(snapshot, metadataEvent: deletion)
                let oldCount = hosts[index].savedOrder?.count
                hosts[index].savedOrder?.removeAll { $0.key.thread == id }
                if next.sidebarThreads != snapshot.sidebarThreads || next.threads != snapshot.threads || hosts[index].savedOrder?.count != oldCount {
                    changed.insert(hosts[index].id)
                }
                hosts[index].snapshot = next
            }
            let keys = Set(transcripts.keys).union(loads.keys).union(pending.keys).union(modelChanges.keys).union(threadEventEpochs.keys)
            for key in keys where key.thread == id {
                modelChanges.removeValue(forKey: key)
                threadEventEpochs.removeValue(forKey: key)
                applyTranscript(host: key.host, event: deletion)
            }
        }
        if !changed.isEmpty {
            sidebarRevision += 1
            threadMembershipRevision += 1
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

    private func update(host id: String, bumpsSidebar: Bool = true, bumpsNotices: Bool = false, _ change: (inout HostState) -> Void) {
        guard let index = hosts.firstIndex(where: { $0.id == id }) else { return }
        var copy = hosts[index]
        change(&copy)
        if copy != hosts[index] {
            hosts[index] = copy
            if bumpsSidebar { sidebarRevision += 1 }
            if bumpsNotices { noticesRevision += 1 }
        }
    }

    /// Whether `id`'s transcripts can be read now: from the computer once its
    /// snapshot has loaded, or, while it is away, from the computer that
    /// lists it and has given its copy.
    private func readsTranscripts(_ id: String) -> Bool {
        guard let host = host(id) else { return false }
        return host.online ? syncs[id]?.ready == true : hubCopies[id]?.ready == true
    }

    /// Asks the computer that lists `id` as away for the copy it keeps of
    /// it, and shows that. It is the call a snapshot is read with, which
    /// that computer answers itself for one that is away. The host stays
    /// offline, so nothing is sent to it, and no send waiting for it is
    /// reconciled against the copy. A computer that keeps no copy refuses,
    /// and the host stays as it was.
    private func readHubCopy(_ id: String, name: String) {
        let entry = HubCopy()
        hubCopies[id] = entry
        Task {
            do {
                let result = try await relay.call(host: id, "snapshot", args: ["retired": false])
                var snapshot = try await Task.detached(priority: .userInitiated) {
                    try result.decode(Snapshot.self)
                }.value
                guard hubCopies[id] === entry, suppressedHosts[id] == nil else { return }
                for thread in deletedThreads {
                    snapshot = SnapshotReducer.apply(snapshot, metadataEvent: RuntimeEvent(kind: "threadDeleted", threadId: thread, deleted: true))
                }
                // What the computer can do is what it last said itself: the copy lists only what
                // its keeper serves for it, and a send still waits for a computer that takes commands.
                if let known = host(id)?.snapshot?.capabilities { snapshot.capabilities = known }
                if host(id) == nil {
                    hosts.append(HostState(id: id, name: name, online: false, lastSeen: now()))
                }
                guard host(id)?.online == false else { return }
                entry.ready = true
                update(host: id) { host in
                    host.replaceSnapshot(snapshot)
                    host.questionBatches = snapshot.capabilities?.questionBatches == true
                    host.questionDismiss = snapshot.capabilities?.questionDismiss == true
                    host.warps = snapshot.warps ?? []
                    host.error = nil
                    host.hubCopy = true
                    host.syncGeneration += 1
                }
                threadMembershipRevision += 1
                for thread in snapshot.threads {
                    threadEventEpochs[ThreadKey(host: id, thread: thread.id), default: 0] += 1
                }
                if let cacheDirectory, let host = host(id) { SavedSidebar.save(host, in: cacheDirectory, at: host.lastSeen) }
                for key in activeTranscripts where key.host == id {
                    ensureTranscript(key)
                }
            } catch {
                guard hubCopies[id] === entry else { return }
                TurnCache.log.debug("no copy of away host \(id, privacy: .public): \(String(describing: error), privacy: .public)")
            }
        }
    }

    // A full sync would reload transcripts and invalidate edits. Take only the owner's
    // positions, and only while the same route and placement are still current.
    private func refreshPositions(_ id: String, sync: Sync) {
        if sync.readingPositions {
            sync.positionsChanged = true
            return
        }
        sync.readingPositions = true
        Task {
            let result = try? await relay.call(host: id, "snapshot", args: ["retired": false])
            sync.readingPositions = false
            guard syncs[id] === sync else { return }
            if sync.positionsChanged {
                sync.positionsChanged = false
                refreshPositions(id, sync: sync)
                return
            }
            guard let result, let owner = try? result.decode(Snapshot.self), owner.capabilities?.commands != false,
                  var next = host(id)?.snapshot else { return }
            let rows = Dictionary(owner.threads.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            for i in next.threads.indices {
                let row = next.threads[i]
                if let confirmed = rows[row.id], confirmed.placement == row.placement, let position = confirmed.position {
                    next.threads[i].position = position
                }
            }
            update(host: id) { $0.replaceSnapshot(next) }
            if let cacheDirectory, let host = host(id) { SavedSidebar.save(host, in: cacheDirectory, at: now()) }
        }
    }

    private func sync(_ id: String) {
        let entry = Sync()
        syncs[id] = entry
        update(host: id) { host in
            host.syncing = true
            host.error = nil
        }
        Task {
            defer { drainPlacementUndos() }
            do {
                let result = try await relay.call(host: id, "snapshot", args: ["retired": false])
                let decoded = try await Task.detached(priority: .userInitiated) {
                    try result.decode(Snapshot.self)
                }.value
                guard syncs[id] === entry else { return }
                let ordered = host(id)?.hasSidebarOrder == true
                var refresh = false
                var snapshot = entry.buffered.reduce(decoded) {
                    Self.applying($1, to: $0, ordered: ordered, sync: entry, refresh: &refresh)
                }
                for thread in deletedThreads {
                    snapshot = SnapshotReducer.apply(snapshot, metadataEvent: RuntimeEvent(kind: "threadDeleted", threadId: thread, deleted: true))
                }
                entry.ready = true
                entry.buffered = []
                let nextWarps = entry.warps ?? snapshot.warps ?? []
                let prevHost = host(id)
                let sidebarChanged = prevHost?.snapshot != snapshot
                    || prevHost?.warps != nextWarps
                    || prevHost?.error != nil
                    || prevHost?.hubCopy == true
                    || prevHost?.syncing == true
                update(host: id, bumpsSidebar: sidebarChanged) { host in
                    host.syncing = false
                    host.replaceSnapshot(snapshot)
                    host.questionBatches = snapshot.capabilities?.questionBatches == true
                    host.questionDismiss = snapshot.capabilities?.questionDismiss == true
                    host.warps = nextWarps
                    host.error = nil
                    host.hubCopy = false
                    host.syncGeneration += 1
                }
                threadMembershipRevision += 1
                for thread in snapshot.threads {
                    threadEventEpochs[ThreadKey(host: id, thread: thread.id), default: 0] += 1
                }
                reconcileUnconfirmedModelChanges(host: id, snapshot: snapshot)
                if let cacheDirectory, let host = host(id) { SavedSidebar.save(host, in: cacheDirectory, at: now()) }
                if refresh { refreshPositions(id, sync: entry) }
                onHostSynced?(id)
                for key in composers.keys where key.host == id {
                    pruneAnswers(key, snapshot, reconcileUnknown: true)
                }
                for key in pending.keys where key.host == id {
                    prunePending(key)
                }
                dropSendsToGoneThreads(host: id, sent: decoded, shown: snapshot)
                for key in pending.keys where key.host == id { drain(key) }
                drainQueuedThreads(host: id)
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
                update(host: id) { host in
                    host.syncing = false
                    host.error = "Could not load threads: \(error.localizedDescription)"
                }
            }
        }
    }

    /// Drop replies that crossed a reconnect, resync or account change.
    public func accountLimits(host id: String) async -> [ProviderLimits]? {
        guard let owner = host(id), !owner.hubCopy, owner.snapshot?.capabilities?.accountLimits == true,
            hasCurrentSnapshot(id), let sync = syncs[id],
            let reply = try? await call(host: id, "account_limits"), !Task.isCancelled,
            syncs[id] === sync, hasCurrentSnapshot(id), host(id)?.limitsRevision == owner.limitsRevision,
            let providers = try? reply["providers"]?.decode([ProviderLimits].self), providers.allSatisfy(\.valid)
        else { return nil }
        return providers
    }

    public func gitHubCLIStatus(host id: String) async throws -> GitHubCLIStatus {
        guard let relay = relay as? MultiRelay, let sync = syncs[id], hasCurrentSnapshot(id),
            let host = host(id), !host.hubCopy, host.snapshot?.capabilities?.githubCliStatus == true
        else { throw StoreError.hostNotReady }
        guard let status = try await withRouteTimeout(.seconds(20), { try await relay.gitHubCLIStatus(host: id) }),
            syncs[id] === sync, hasCurrentSnapshot(id)
        else { throw StoreError.hostNotReady }
        return status
    }

    public func dashboard(host id: String, open: [String] = []) async throws -> MobileDashboard {
        guard host(id)?.snapshot?.capabilities?.dashboard == true else { throw DashboardError.unsupported }
        let raw = try await relay.call(host: id, "dashboard", args: ["open": .array(open.map(JSONValue.string))])
        return try await Task.detached(priority: .userInitiated) {
            try raw.decode(MobileDashboard.self)
        }.value
    }

    /// Whether `host` currently allows changing `threadId`'s model settings:
    /// connected with a current snapshot, advertising `modelSettings`, and holding
    /// the thread's full row.
    public func canSetModel(host id: String, threadId: String) -> Bool {
        guard hasCurrentSnapshot(id), let host = host(id) else { return false }
        return host.snapshot?.capabilities?.modelSettings == true && host.hasFullRow(threadId)
    }

    /// The host's model catalog, with each model's efforts and context windows (`models`).
    public func models(host id: String) async throws -> ModelList {
        guard syncs[id]?.ready == true else {
            throw StoreError.hostNotReady
        }
        guard host(id)?.snapshot?.capabilities?.modelSettings == true else {
            throw StoreError.modelSettingsUnsupported
        }
        return try await relay.call(host: id, "models", args: [:]).decode(ModelList.self)
    }

    /// Sends `set_model` to `host` for `threadId`, marking the thread `.saving`
    /// immediately until the owning host confirms or refuses it. Revalidates
    /// live capability, full-row availability, and connection readiness before
    /// sending. Never delays or blocks `send(...)`. On refusal or unconfirmed
    /// disconnect, reconciles to the thread's authoritative row.
    @discardableResult
    public func setModel(host: String, threadId: String, settings: ModelSettings) async -> Bool {
        let key = ThreadKey(host: host, thread: threadId)
        let id = UUID()
        guard hasCurrentSnapshot(host), let hostState = self.host(host) else {
            modelChanges[key] = .refused(id: id, message: "Not connected. Kept the thread’s current settings.")
            return false
        }
        guard hostState.snapshot?.capabilities?.modelSettings == true else {
            modelChanges[key] = .refused(id: id, message: StoreError.modelSettingsUnsupported.localizedDescription)
            return false
        }
        guard hostState.hasFullRow(threadId) else {
            modelChanges[key] = .refused(id: id, message: "This thread’s model settings are no longer available.")
            return false
        }
        let startEpoch = threadEventEpochs[key, default: 0]
        modelChanges[key] = .saving(id: id, requested: settings)
        let action = Action.setModel(
            threadId: threadId,
            model: settings.model,
            effort: settings.effort,
            contextWindow: settings.contextWindow
        )
        do {
            let result = try await relay.call(host: host, "act", args: ["action": action.json])
            guard case .saving(let current, _) = modelChanges[key], current == id else {
                return true
            }
            if threadEventEpochs[key, default: 0] == startEpoch,
                let updated = try? result.decode(RiverPilotThread.self),
                updated.id == threadId
            {
                update(host: host) { hostState in
                    guard var snapshot = hostState.snapshot,
                        let index = snapshot.threads.firstIndex(where: { $0.id == threadId })
                    else { return }
                    var row = snapshot.threads[index]
                    row.model = updated.model
                    row.effort = updated.effort
                    row.window = updated.window
                    row.contextWindow = updated.contextWindow
                    snapshot.threads[index] = row
                    hostState.snapshot = snapshot
                }
            }
            modelChanges[key] = nil
            return true
        } catch {
            self.error = error.localizedDescription
            if case .saving(let current, let requested) = modelChanges[key], current == id {
                switch error {
                case RelayError.connectionLost:
                    modelChanges[key] = .unconfirmed(id: id, requested: requested)
                    resync(host: host)
                case RelayError.closed:
                    modelChanges[key] = .unconfirmed(id: id, requested: requested)
                case RelayError.hostError(_, _, let reason) where !reason.isEmpty:
                    modelChanges[key] = .refused(id: id, message: "Change refused: \(reason)")
                case RelayError.notConnected:
                    modelChanges[key] = .refused(id: id, message: "Not connected. Kept the thread’s current settings.")
                default:
                    modelChanges[key] = .refused(id: id, message: "The computer did not save that change. Kept the thread’s current settings.")
                }
            }
            return false
        }
    }

    /// Settles any `.unconfirmed` model change on `host` against the freshly synced
    /// authoritative `snapshot`: clears it if the host's row reflects `requested`,
    /// otherwise records that the change was not confirmed and keeps the host's row.
    private func reconcileUnconfirmedModelChanges(host id: String, snapshot: Snapshot) {
        let keys = modelChanges.keys.filter { $0.host == id }
        for key in keys {
            guard case .unconfirmed(let changeId, let requested) = modelChanges[key] else { continue }
            guard let row = snapshot.threads.first(where: { $0.id == key.thread }) else {
                modelChanges[key] = nil
                continue
            }
            let applied =
                row.model == requested.model
                && (row.effort ?? "") == requested.effort
                && row.chosenWindow == requested.contextWindow
            if applied {
                modelChanges[key] = nil
            } else {
                modelChanges[key] = .refused(
                    id: changeId,
                    message: "Connection was lost before the computer confirmed. Kept the thread’s current settings."
                )
            }
        }
    }

    public func clearModelChangeNotice(_ key: ThreadKey) {
        if case .refused = modelChanges[key] {
            modelChanges[key] = nil
        }
    }

    /// Sends `name` to `host` as it is, for a call the store keeps no state for.
    public func call(host: String, _ name: String, args: JSONValue = [:]) async throws -> JSONValue {
        try await relay.call(host: host, name, args: args)
    }

    /// The largest file `saveAttachment` sends: with base64 it stays under the relay socket's 16 MiB send queue.
    public nonisolated static let attachmentLimit = 8 * 1024 * 1024

    /// Uploads a picked file to `host`'s `attachments/` directory (`save_attachment`).
    public func saveAttachment(
        host: String,
        name: String,
        mediaType: String,
        data: Data
    ) async throws -> Attachment {
        guard data.count <= Self.attachmentLimit else {
            throw StoreError.attachmentTooLarge(name)
        }
        let args: JSONValue = [
            "name": .string(name),
            "mediaType": .string(mediaType),
            "bytesBase64": .string(data.base64EncodedString()),
        ]
        return try await relay.call(host: host, "save_attachment", args: args).decode(Attachment.self)
    }

    /// Reads an image from `host`'s disk (`read_image`).
    public func readImage(
        host: String,
        path: String,
        cwd: String
    ) async throws -> HostImage {
        let result = try await relay.call(
            host: host,
            "read_image",
            args: ["path": .string(path), "cwd": .string(cwd)]
        )
        return try await HostImage.decode(result)
    }

    /// Reads a bounded preview of a non-image attachment on `host`'s disk (`read_attachment_preview`).
    public func readAttachmentPreview(
        host: String,
        path: String,
        cwd: String,
        known: String? = nil
    ) async throws -> AttachmentFilePreview? {
        guard self.host(host)?.snapshot?.capabilities?.attachmentPreviews == true else {
            return nil
        }
        var args: [String: JSONValue] = ["path": .string(path), "cwd": .string(cwd)]
        if let known { args["known"] = .string(known) }
        let result = try await relay.call(host: host, "read_attachment_preview", args: .object(args))
        return try result.decode(AttachmentPreviewReply.self).toPreview()
    }

    public func canDownloadAttachments(host id: String) -> Bool {
        hasCurrentSnapshot(id) && host(id)?.snapshot?.capabilities?.attachmentSlices == true
    }

    /// Never export a bounded `read_attachment_preview` response as the original.
    public func downloadAttachment(host: String, attachment: Attachment, cwd: String) async throws -> AttachmentFile? {
        guard canDownloadAttachments(host: host) else { return nil }
        return try await AttachmentFile.download(attachment, host: host, cwd: cwd, relay: relay)
    }

    /// Reads one bounded byte slice (`<= 2 MiB`) of a verified video file (`read_media_slice`).
    public func readMediaSlice(
        host: String,
        path: String,
        cwd: String,
        offset: Int64,
        length: Int = 512 * 1024
    ) async throws -> MediaSliceReply {
        let args: JSONValue = [
            "path": .string(path),
            "cwd": .string(cwd),
            "offset": .number(Double(offset)),
            "length": .number(Double(length)),
        ]
        return try await relay.call(host: host, "read_media_slice", args: args)
            .decode(MediaSliceReply.self)
    }

    /// Streams a video from `host` via `read_media_slice` into `<Caches>/river-pilot-media/`
    /// so `AVPlayerViewController` can scrub natively without re-downloading.
    public func downloadVideoFile(
        host: String,
        path: String,
        cwd: String
    ) async throws -> URL {
        let cacheDir = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("river-pilot-media", isDirectory: true)
        try FileManager.default.createDirectory(at: cacheDir, withIntermediateDirectories: true)

        let keyMaterial = Data("\(host)\0\(cwd)\0\(path)".utf8)
        let digest = SHA256.hash(data: keyMaterial).map { String(format: "%02x", $0) }.joined()
        let ext = URL(fileURLWithPath: path).pathExtension.lowercased()
        let safeExt = ["mp4", "m4v", "mov", "webm"].contains(ext) ? ext : "mp4"
        let dest = cacheDir.appendingPathComponent("\(digest).\(safeExt)")
        if FileManager.default.fileExists(atPath: dest.path) {
            return dest
        }

        let part = cacheDir.appendingPathComponent(".\(UUID().uuidString).part")
        FileManager.default.createFile(atPath: part.path, contents: nil)
        let writer = try FileHandle(forWritingTo: part)
        defer {
            try? writer.close()
            try? FileManager.default.removeItem(at: part)
        }

        var offset: Int64 = 0
        let maxBytes: Int64 = 20 * 1024 * 1024
        while true {
            try Task.checkCancellation()
            let slice = try await readMediaSlice(host: host, path: path, cwd: cwd, offset: offset)
            guard let chunk = Data(base64Encoded: slice.bytesBase64) else {
                throw CocoaError(.coderReadCorrupt)
            }
            offset += Int64(chunk.count)
            if offset > maxBytes {
                throw StoreError.attachmentTooLarge(path)
            }
            if !chunk.isEmpty {
                try writer.write(contentsOf: chunk)
            }
            if slice.eof || chunk.isEmpty {
                break
            }
        }
        try writer.close()
        if FileManager.default.fileExists(atPath: dest.path) {
            try? FileManager.default.removeItem(at: dest)
        }
        try FileManager.default.moveItem(at: part, to: dest)
        return dest
    }

    /// Whether the host's snapshot has loaded and all buffered events are applied.
    public func isSynced(host id: String) -> Bool {
        syncs[id]?.ready == true
    }

    /// Whether a snapshot request is actively in flight for `id`.
    public func isSyncing(host id: String) -> Bool {
        host(id)?.syncing == true
    }

    /// Non-reactive O(1) check whether a snapshot request is actively in flight for `id`.
    public func isSyncingNonReactive(host id: String) -> Bool {
        nonReactiveHostsById[id]?.syncing == true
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
        if case .moveWarp = action {
            guard syncs[host]?.ready == true, self.host(host)?.canMoveWarps == true else { throw StoreError.hostNotReady }
        }
        do {
            _ = try await relay.call(host: host, "act", args: ["action": action.json])
        } catch {
            self.error = error.localizedDescription
            throw error
        }
        if case .moveWarp(let warp, let placement, let before) = action {
            moveSavedWarp(host: host, warp: warp, placement: placement, before: before)
        }
        if let event = action.usageEvent { onUsage?(event) }
    }

    /// A proxy acknowledges the move but returns only changed rows it owns. Move the
    /// displayed block without handing the rest of the sidebar to another computer.
    private func moveSavedWarp(host id: String, warp: String, placement: Placement, before: String?) {
        guard let saved = host(id)?.savedOrder, !saved.isEmpty else { return }
        let rows = ThreadGrouping.byWarp(hosts: hosts, preferredOrderingHost: id).flatMap(\.rows)
        let live = Dictionary(uniqueKeysWithValues: rows.map { ($0.key, $0.thread) })
        // The desktop moves absent members too. Use the last known warp only for missing rows.
        var slots = saved.map { slot in
            var slot = slot
            if let row = live[slot.key] { slot.warp = row.warp }
            return slot
        }
        // A new row can already be visible while its owner position is still pending.
        let known = Set(saved.filter { $0.dormant != true }.map(\.key))
        for row in rows where row.hostId == id && row.thread.placement == placement && !known.contains(row.key) {
            slots.append(SidebarPosition(key: row.key, placement: placement, warp: row.thread.warp))
        }
        func eligible(_ slot: SidebarPosition) -> Bool {
            slot.dormant != true && slot.placement == placement && (live[slot.key]?.placement ?? slot.placement) == placement
        }
        let block = slots.filter { eligible($0) && $0.warp == warp }
        var order = slots.filter { !eligible($0) || $0.warp != warp }
        let anchor = before.map { ThreadKey(host: id, thread: $0) }
        let target = order.first { eligible($0) && $0.key == anchor }?.warp
        let index = order.firstIndex { eligible($0) && ($0.key == anchor || (target != nil && $0.warp == target)) }
        order.insert(contentsOf: block, at: index ?? order.endIndex)
        update(host: id) { $0.savedOrder = order }
        if let cacheDirectory, let host = host(id) {
            SavedSidebar.save(host, in: cacheDirectory, at: host.online ? now() : host.lastSeen)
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
    func withRouteTimeout<T: Sendable>(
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
            onUsage?(.questionAnswered)
            return
        }
        guard answers.count == 1, let answer = answers[id] else {
            throw StoreError.batchesUnsupported
        }
        _ = try await relay.call(
            host: host, "answer_question",
            args: ["threadId": .string(threadId), "id": .string(id), "answer": try JSONValue(encoding: answer)])
        onUsage?(.questionAnswered)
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
        try await startThread(NewThreadRequest(host: host, id: id, request: request, prompt: prompt, warp: warp))
    }

    /// Starts the thread `new` describes on its computer, which must be
    /// here. A message and a warp alone go as `create_thread`, which every
    /// computer that starts threads serves; a folder, a worktree, a model or
    /// attachments go as `create_thread_with_options`, and a computer that
    /// does not know that call is answered with `NewThreadError.updateNeeded`.
    private func invokeCreateThread(_ new: NewThreadRequest) async throws {
        let relay = self.relay
        let targetHost = new.host
        let callName = new.call
        let callArgs = new.args
        let timeout = self.createThreadTimeout
        _ = try await withThrowingTaskGroup(of: JSONValue.self) { group in
            group.addTask {
                try await relay.call(host: targetHost, callName, args: callArgs)
            }
            group.addTask {
                try await Task.sleep(for: timeout)
                throw NewThreadError.timedOut
            }
            guard let first = try await group.next() else {
                throw NewThreadError.timedOut
            }
            group.cancelAll()
            return first
        }
    }

    public func startThread(_ new: NewThreadRequest) async throws -> ThreadKey {
        guard syncs[new.host]?.ready == true else {
            throw StoreError.hostNotReady
        }
        guard self.host(new.host)?.snapshot?.capabilities?.newThreads == true else {
            throw StoreError.newThreadsUnsupported
        }
        do {
            try await invokeCreateThread(new)
        } catch RelayError.hostError(_, _, let message) where new.hasOptions && NewThreadError.isUnknownCall(message) {
            if !new.hasExplicitOptions, new.fallbackCwd != nil {
                try await invokeCreateThread(new.withoutFallbackCwd)
            } else {
                throw NewThreadError.updateNeeded
            }
        }
        return ThreadKey(host: new.host, thread: new.id)
    }

    /// The new threads asked for while their computer was away, oldest
    /// first. Each is sent, with the IDs it was asked with, when its computer
    /// is next here; one the computer refuses stays, with why, until the
    /// user retries or discards it.
    public private(set) var queuedThreads: [QueuedThread] = []
    /// The computers a queued thread is on its way to; they take one at a time, in order.
    private var startingQueued: Set<String> = []
    /// The sync generation in which a queued thread last got an error frame.
    private var queuedRefusedIn: [String: Int] = [:]
    /// Queued threads not yet in the outbox's file; none is started before it is.
    private var unsavedThreads: Set<String> = []

    /// Makes the queued threads a handover brought this store's own to
    /// save, as `confirm` does its sends: the old store's write may not have
    /// landed, or may fail. None starts before this store's save has; one
    /// it could not save says so, and waits for the user.
    private func confirmQueuedThreads() {
        let ids = Set(queuedThreads.map(\.id))
        unsavedThreads.formUnion(ids)
        let saved = saveQueuedThreads()
        Task { [weak self] in
            let reason = await saved.value
            guard let self else { return }
            unsavedThreads.subtract(ids)
            if let reason {
                for index in queuedThreads.indices where ids.contains(queuedThreads[index].id) && queuedThreads[index].error == nil {
                    queuedThreads[index].error = "Not saved: \(reason)"
                }
                return
            }
            for host in Set(queuedThreads.map(\.request.host)) { drainQueuedThreads(host: host) }
        }
    }

    /// Starts `new` now if its computer is here, else keeps it in
    /// `queuedThreads` for when it is. Asking again for one already kept
    /// changes nothing.
    public func submitThread(_ new: NewThreadRequest) async throws -> NewThreadOutcome {
        if queuedThreads.contains(where: { $0.id == new.id }) { return .queued }
        guard syncs[new.host]?.ready != true else {
            let key = try await startThread(new)
            onUsage?(.threadStarted(queued: false))
            return .started(key)
        }
        guard outbox != nil else { throw StoreError.hostNotReady }
        // Its computer may come back while the file is written: it starts only once it is kept.
        unsavedThreads.insert(new.id)
        queuedThreads.append(QueuedThread(request: new, at: now()))
        let reason = await saveQueuedThreads().value
        unsavedThreads.remove(new.id)
        if let reason {
            queuedThreads.removeAll { $0.id == new.id }
            // A later write made meanwhile may have taken it along.
            saveQueuedThreads()
            throw NewThreadError.notSaved(reason)
        }
        // The computer may have come back while the file was written.
        drainQueuedThreads(host: new.host)
        onUsage?(.threadStarted(queued: true))
        return .queued
    }

    /// Whether a new thread for `host` can wait for it: it is away, and was
    /// last seen starting threads for a phone.
    public func queuesNewThreads(host id: String) -> Bool {
        guard outbox != nil, syncs[id]?.ready != true, let host = host(id) else { return false }
        return host.snapshot?.capabilities?.newThreads == true
    }

    /// Forgets a queued thread; its computer never hears of it. One the
    /// file still holds comes back as not deleted if the file cannot be
    /// rewritten, since it would return, and start, on the next launch; it
    /// waits there for the user, and is not started.
    public func discardQueuedThread(_ id: String) {
        guard let index = queuedThreads.firstIndex(where: { $0.id == id }) else { return }
        let removed = queuedThreads.remove(at: index)
        queuedRefusedIn[id] = nil
        let saved = saveQueuedThreads()
        Task {
            guard let reason = await saved.value, !queuedThreads.contains(where: { $0.id == id }) else { return }
            var kept = removed
            kept.error = "Not deleted: \(reason)"
            queuedThreads.insert(kept, at: min(index, queuedThreads.count))
        }
    }

    /// Sends a refused queued thread again, with the IDs it has.
    public func retryQueuedThread(_ id: String) {
        guard let index = queuedThreads.firstIndex(where: { $0.id == id }) else { return }
        queuedThreads[index].error = nil
        saveQueuedThreads()
        drainQueuedThreads(host: queuedThreads[index].request.host)
    }

    private func dropQueuedThreads(hosts ids: Set<String>) {
        guard queuedThreads.contains(where: { ids.contains($0.request.host) }) else { return }
        queuedThreads.removeAll { ids.contains($0.request.host) }
        saveQueuedThreads()
    }

    /// Sends `host`'s oldest queued thread, then the next once it answers.
    /// A lost connection leaves it waiting for the next one. An error frame
    /// is the computer's refusal only when the same call, sent again in the
    /// same sync generation, gets one too, as for a queued send (`drain`).
    private func drainQueuedThreads(host: String) {
        guard !stopped, syncs[host]?.ready == true, !startingQueued.contains(host),
            let next = queuedThreads.first(where: { $0.request.host == host && $0.error == nil && !unsavedThreads.contains($0.id) })
        else { return }
        startingQueued.insert(host)
        let generation = self.host(host)?.syncGeneration
        Task {
            var again = true
            do {
                _ = try await startThread(next.request)
                finishQueuedThread(next.id, error: nil)
            } catch NewThreadError.timedOut {
                if syncs[host]?.ready == true, self.host(host)?.syncGeneration == generation {
                    // Retry once with the exact same IDs while connected (idempotent on the host,
                    // including completing partially created linked-host threads whose initial message
                    // had not yet advanced); if it times out again, surface `NewThreadError.timedOut`
                    // so the request stays retryable and the rest of the queue progresses!
                    if queuedRefusedIn.updateValue(generation ?? 0, forKey: next.id) == generation {
                        finishQueuedThread(next.id, error: NewThreadError.timedOut.localizedDescription)
                    }
                } else {
                    again = syncs[host]?.ready == true && self.host(host)?.syncGeneration != generation
                }
            } catch let error as NewThreadError {
                finishQueuedThread(next.id, error: error.localizedDescription)
            } catch StoreError.newThreadsUnsupported {
                finishQueuedThread(next.id, error: StoreError.newThreadsUnsupported.localizedDescription)
            } catch RelayError.hostError(_, _, let message)
                where syncs[host]?.ready == true && self.host(host)?.syncGeneration == generation
            {
                if queuedRefusedIn.updateValue(generation ?? 0, forKey: next.id) == generation {
                    finishQueuedThread(next.id, error: message)
                }
            } catch {
                // The connection ended, or the answer came after a newer sync: that
                // sync's own drain found this one still under way and sent nothing,
                // so the next goes now. Otherwise the next sync sends it.
                again = syncs[host]?.ready == true && self.host(host)?.syncGeneration != generation
            }
            startingQueued.remove(host)
            if again { drainQueuedThreads(host: host) }
        }
    }

    private func finishQueuedThread(_ id: String, error: String?) {
        queuedRefusedIn[id] = nil
        guard let index = queuedThreads.firstIndex(where: { $0.id == id }) else { return }
        if let error {
            queuedThreads[index].error = error
        } else {
            queuedThreads.remove(at: index)
        }
        saveQueuedThreads()
    }

    /// Writes the queued threads, and answers why it could not, or `nil` once it did.
    @discardableResult
    private func saveQueuedThreads() -> Task<String?, Never> {
        guard let outbox, !stopped else { return Task { nil } }
        let (failures, failed) = AsyncStream.makeStream(of: String.self)
        outbox.saveThreads(queuedThreads) { error in
            if let error { failed.yield(error.localizedDescription) }
            failed.finish()
        }
        return Task {
            for await reason in failures { return reason }
            return nil
        }
    }

    /// Sends `prompt` to the thread and shows it as pending until the host
    /// echoes it back as a transcript item or a queued message. A send
    /// steers unless `delivery` says to wait for the turn: it joins a running
    /// turn, and on an idle thread it starts one. A host that lists `commands` gets it through the
    /// outbox, with or without a connection, and so does a host this
    /// connection has no live snapshot of, whatever a saved list says: the
    /// outbox holds it, in order, until the host takes it.
    @discardableResult
    public func send(
        host: String,
        threadId: String,
        prompt: String,
        attachments: [Attachment] = [],
        delivery: SendDelivery = .steer,
        request: String = UUID().uuidString.lowercased()
    ) -> Task<Void, Never> {
        let key = ThreadKey(host: host, thread: threadId)
        let item = Item(
            id: request, threadId: threadId, kind: .user, text: prompt, state: .complete,
            at: ISO8601DateFormatter().string(from: now()),
            attachments: attachments.isEmpty ? nil : attachments)
        onUsage?(.messageSent(attachments: attachments.count, afterTurn: delivery == .afterTurn))
        if outbox != nil && (syncs[host]?.ready != true || queuesSends(key)) {
            let command = SendCommand(id: UUID().uuidString.lowercased(), at: now())
            pending[key, default: []].append(PendingSend(item: item, command: command, delivery: delivery))
            return drainOnceSaved(key, command: command)
        }
        pending[key, default: []].append(PendingSend(item: item, delivery: delivery))
        return sendBare(key, request: request, prompt: prompt, attachments: attachments, delivery: delivery)
    }

    /// A computer that does not know how to wait for the turn refused the
    /// send: none is offered to it again, and Retry sends this one now.
    private func afterTurnRefused(_ key: ThreadKey, id: String, by error: any Error) -> Bool {
        guard case RelayError.hostError(_, _, let message) = error, refusedAfterTurn(key, id: id, message: message) else { return false }
        return true
    }

    private func refusedAfterTurn(_ key: ThreadKey, id: String, message: String) -> Bool {
        guard pending[key]?.first(where: { $0.id == id })?.delivery == .afterTurn, SendDelivery.refusesAfterTurn(message) else { return false }
        afterTurnRefused.insert(key.host)
        change(key, id) {
            $0.delivery = .steer
            $0.error = SendDelivery.afterTurnRefusal
        }
        return true
    }

    private func sendBare(
        _ key: ThreadKey,
        request: String,
        prompt: String,
        attachments: [Attachment],
        delivery: SendDelivery = .steer
    ) -> Task<Void, Never> {
        Task {
            do {
                _ = try await relay.call(
                    host: key.host, "act",
                    args: [
                        "action": Action.send(threadId: key.thread, request: request, prompt: prompt, attachments: attachments)
                            .json(delivery: delivery)
                    ])
            } catch {
                if afterTurnRefused(key, id: request, by: error) { return }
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
        let attachments = send.item.attachments ?? []
        return Task {
            do {
                _ = try await relay.call(
                    host: key.host, "act",
                    args: [
                        "action": Action.send(threadId: key.thread, request: id, prompt: send.item.text, attachments: attachments)
                            .json(delivery: send.delivery)
                    ])
                pending[key]?.removeAll { $0.id == id }
                if pending[key]?.isEmpty == true { pending[key] = nil }
                saveOutbox()
            } catch {
                if !afterTurnRefused(key, id: id, by: error) { change(key, id) { $0.error = error.localizedDescription } }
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
        let attachments = send.item.attachments ?? []
        let action = send.sentAsQueue
            ? Action.legacyQueuedSend(threadId: key.thread, request: send.id, prompt: send.item.text, attachments: attachments)
            : Action.send(threadId: key.thread, request: send.id, prompt: send.item.text, attachments: attachments)
                .json(delivery: send.delivery)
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
                    if !refusedAfterTurn(key, id: send.id, message: message) { change(key, send.id) { $0.error = message } }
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
        guard !stopped, connectionState(for: id) == .open, let host = host(id) else { return false }
        return host.hasCurrentSnapshot && syncs[id]?.ready == true
    }

    public func hasCurrentSnapshotNonReactive(_ id: String) -> Bool {
        guard !stopped, (hostConnections[id] ?? connection) == .open, let host = nonReactiveHostsById[id] else { return false }
        return host.hasCurrentSnapshot && syncs[id]?.ready == true
    }

    /// Retains the visible transcript and refreshes stale data without clearing it.
    public func ensureTranscript(_ key: ThreadKey) {
        guard !deletedThreads.contains(key.thread) else { return }
        activeTranscripts.insert(key)
        cachedOrder.removeAll { $0 == key }
        cachedBytes[key] = nil
        showCachedTurns(key)
        drain(key)
        guard loads[key] == nil, let host = host(key.host), readsTranscripts(key.host),
            host.thread(key.thread) != nil
        else { return }
        var current = transcripts[key] ?? TranscriptState()
        if current.loaded, current.generation == host.syncGeneration, current.error == nil { return }
        // What the computer itself gave stays while it is away: another's copy of it holds no more.
        if current.loaded, !host.online { return }
        if !current.loaded {
            let metadata = host.snapshot?.items.filter { $0.threadId == key.thread && $0.isMetadata } ?? []
            current.items = TranscriptReducer.merge(current.items, metadata)
        }
        load(key, state: current, before: nil, generation: host.syncGeneration)
    }

    /// Pre-warms a thread's cached turns and fresh transcript on finger-down so `ThreadView`
    /// renders immediately on finger-up without waiting for SQLite or network round-trips.
    public func prewarmTranscript(_ key: ThreadKey) {
        guard !deletedThreads.contains(key.thread) else { return }
        showCachedTurns(key)
        guard loads[key] == nil, let host = host(key.host), readsTranscripts(key.host),
              host.thread(key.thread) != nil
        else { return }
        var current = transcripts[key] ?? TranscriptState()
        if current.loaded, current.generation == host.syncGeneration, current.error == nil { return }
        if current.loaded, !host.online { return }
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
            hosts[index].savedOrder = nil
        }
        sidebarRevision += 1
        threadMembershipRevision += 1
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
        if cacheLag[id] != lag {
            cacheLag[id] = lag
        }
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
            let host = host(key.host), readsTranscripts(key.host)
        else { return }
        guard current.generation == host.syncGeneration else {
            // What the computer itself gave stays while it is away, so nothing
            // reads it again at the copy's generation. The copy keeps the
            // computer's own numbering, so the page before it comes from there.
            if host.online {
                ensureTranscript(key)
            } else {
                load(key, state: current, before: before, generation: host.syncGeneration)
            }
            return
        }
        load(key, state: current, before: before, generation: current.generation)
    }

    /// Anchors the transcript at the row the conversation shows on top;
    /// none means it follows the newest row, so its window shrinks back to
    /// the newest entries.
    public func setTranscriptAnchor(_ key: ThreadKey, entryID: String?, itemID: String? = nil) {
        guard let previous = transcripts[key] else { return }
        if entryID == nil, itemID == nil, previous.scrollAnchor == nil, !previous.hidesEarlier { return }
        if let entryID, itemID == nil, previous.scrollAnchor?.entryID == entryID { return }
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
                    } else if activeTranscripts.contains(key), let host = host(key.host), readsTranscripts(key.host),
                        host.syncGeneration != generation
                    {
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
                    let rawPage = try await relay.call(host: key.host, "transcript_page", args: args)
                    let decodedPage = try await Task.detached(priority: .userInitiated) {
                        try rawPage.decode(TranscriptPage.self)
                    }.value
                    cursor = try stageDecodedTranscriptPage(
                        decodedPage,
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
                next.hubCopy = load.stale || (before != nil && next.hubCopy)
                transcripts[key] = next
                cachedItems[key] = nil
                prunePending(key)
            } catch {
                guard loads[key] === load, var next = transcripts[key] else { return }
                next.loading = false
                if error as? StoreError == .visibleHistoryLimit {
                    self.error = "Could not refresh visible history for \(key.thread) on \(key.host): \(error.localizedDescription)"
                } else if host(key.host)?.online == true {
                    next.error = "Could not load messages: \(error.localizedDescription)"
                } else {
                    // The computer is away and the one that lists it holds no copy of this thread: it stays as it was.
                    TurnCache.log.debug(
                        "no copy of \(key.thread, privacy: .public) of away host \(key.host, privacy: .public): \(String(describing: error), privacy: .public)")
                }
                transcripts[key] = next
            }
        }
    }

    private func stageDecodedTranscriptPage(_ page: TranscriptPage, key: ThreadKey, load: TranscriptLoad, before: Int?, generation: Int) throws -> Int? {
        guard loads[key] === load, host(key.host)?.syncGeneration == generation else { throw CancellationError() }
        guard page.threadId == key.thread else { throw StoreError.wrongThread(page.threadId, key.thread) }
        if let before, let next = page.before, next >= before { throw StoreError.invalidTranscriptCursor(next, before) }
        if page.stale != nil { load.stale = true }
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
        guard !Self.itemsEqualFromTail(items, state.items) else { return }
        if cachedItems[key] != nil {
            let before = Dictionary(state.items.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            cachedItems[key]?.subtract(items.filter { before[$0.id] != $0 }.map(\.id))
        }
        state.items = items
        state.scrollAnchor = state.scrollAnchor?.restored(items: state.items, entries: state.entries)
        transcripts[key] = state
    }

    /// Compares two `[Item]` arrays from the tail backward so streaming deltas at the end of a
    /// 100–500-item transcript detect inequality in O(1) without comparing hundreds of KB of older items.
    private static func itemsEqualFromTail(_ lhs: [Item], _ rhs: [Item]) -> Bool {
        guard lhs.count == rhs.count else { return false }
        for idx in lhs.indices.reversed() where lhs[idx] != rhs[idx] {
            return false
        }
        return true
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
    case modelSettingsUnsupported
    case attachmentTooLarge(String)
    case unsupportedImageFormat(String)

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
        case .modelSettingsUnsupported: "Update River Pilot on the desktop host to change a thread's model."
        case .attachmentTooLarge(let name): "\(name) is over 8 MB, the most a phone can attach."
        case .unsupportedImageFormat(let name): "\(name) could not be converted to a supported PNG, JPEG, GIF, or WebP image."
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
