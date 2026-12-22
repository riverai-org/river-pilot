import Foundation
import Network
import Observation
import RiverPilotKit
import SwiftUI
import UIKit

/// The one object the views share: the store, the route, the River Pilot computers
/// this phone is paired with, and the network plumbing that drives them.
@MainActor
@Observable
final class AppModel {
    private(set) var store: ThreadStore
    /// The PRs and History of the store's hosts.
    var dashboard: DashboardStore { store.dashboard }
    /// Their plans and briefs, for Search.
    let documents = DocumentIndex()
    /// Every River Pilot computer this phone is directly paired with.
    private(set) var pairings: [DirectPairing]
    /// Pairing from a link now, or how the last attempt ended.
    private(set) var pairingState = PairingState.idle
    /// Incremented whenever a pairing completes so forms clear consumed links even on re-pairing.
    private(set) var pairingCompletions = 0
    /// Why a computer was removed, for the pairing screen or Settings to say.
    private(set) var notice: String?
    /// A pairing link another app opened River Pilot with, waiting for the user to
    /// confirm it: a web page could open one that names someone else's River Pilot.
    var offeredLink: AnyPairingLink?
    /// Live connection status per directly paired `hostId`.
    private(set) var pairingStatuses: [String: PairingConnectionStatus] = [:]
    /// Live Iroh connection path per directly paired `hostId`.
    private(set) var connectionPaths: [String: IrohPath] = [:]
    /// The computer whose sidebar order Threads shows; persisted in `UserDefaults`.
    private(set) var orderingHost: String
    /// Whether quiet threads unused for an hour fold away in Threads; persisted in `UserDefaults`.
    private(set) var foldIdleThreads: Bool
    var selectedTab = AppTab.threads
    /// Each tab's stack of pushed pages; a tab with none shows its root and the tab bar.
    var paths: [AppTab: [Route]] = [:] {
        didSet { pruneAbandonedNewThreadDrafts() }
    }
    var composing = false {
        didSet { if !composing { pruneAbandonedNewThreadDrafts() } }
    }
    /// Persistent per-`draftID` state for `NewMessageView` so folding/unfolding Duo or switching
    /// tabs in two-pane mode preserves typed text, attachments, options, and retry/submission state.
    @ObservationIgnored private var newThreadDrafts: [UUID: NewThreadDraftState] = [:]
    @ObservationIgnored var activeSheetDraftID: UUID?
    /// The warp and computer New Thread opens on: the one whose header started it.
    private(set) var composingWarp: Warp?
    private(set) var composingHost: String?
    var showingSettings = false
    /// Whether the Add a computer pairing sheet is presented (e.g. from an unpaired thread).
    var showingAddComputer = false
    /// The unpaired computer an Add a computer flow was opened for, or `nil` for a generic add.
    private(set) var pairingTarget: PairingTarget?
    var showingOffline = false
    var pendingReply: ThreadKey?
    var startupError: String?
    /// Whether a Stop All / Resume run is currently in flight across one or more computers.
    private(set) var stopAllBusy = false
    /// Completion summary from Stop All / Resume, held on `AppModel` across navigation.
    private(set) var stopAllNotice: String?
    /// Proxied computer currently running a "Connect directly" upgrade, if any.
    private(set) var directPairingHostId: String?
    /// Whether the in-flight direct-pair upgrade was started automatically in the background.
    private(set) var directPairIsAutomatic = false
    /// Inline error message per proxied computer when manual "Connect directly" fails.
    private(set) var directPairErrors: [String: String] = [:]

    /// The unpaired computer an Add a computer flow was opened for.
    struct PairingTarget: Equatable, Sendable {
        let hostId: String
        let hostName: String?
    }

    enum PairingState: Equatable {
        case idle
        /// Connecting to `name` to spend the code, for as long as it takes.
        /// `offline` says why the last attempt did not reach it, while the
        /// next one waits its turn.
        case pairing(name: String, offline: String? = nil)
        /// The computer `name` asks its user to Allow this phone, showing
        /// `digits`, which this phone shows too.
        case awaitingApproval(name: String, digits: String)
        case failed(String)

        /// Whether an attempt is under way.
        var isPairing: Bool {
            switch self {
            case .pairing, .awaitingApproval: true
            case .idle, .failed: false
            }
        }
    }

    /// The currently selected paired computer (or the most recently paired), or `nil` until paired.
    var pairing: DirectPairing? {
        (!ThreadGrouping.isAllHosts(orderingHost) ? pairings.first { $0.hostId == orderingHost } : nil) ?? pairings.last
    }

    /// The path the selected pairing's Iroh connection takes now; `nil` on `wss://` or disconnected.
    var connectionPath: IrohPath? {
        pairing.flatMap { connectionPaths[$0.hostId] }
    }

    /// What the selected pairing's Iroh endpoint says about itself, for compatibility and tests.
    var endpointDiagnostics: IrohDiagnostics? {
        pairing.flatMap { endpointDiagnostics(for: $0.hostId) }
    }

    /// Whether the app has at least one paired River Pilot computer.
    var connects: Bool { !pairings.isEmpty }

    func isDirectlyPaired(_ hostId: String) -> Bool {
        pairings.contains { $0.hostId == hostId }
    }

    func canDirectPair(_ host: HostState) -> Bool {
        !isDirectlyPaired(host.id) && host.online && host.snapshot?.capabilities?.directPair == true
    }

    /// Host IDs currently reached over an open direct pairing (not a hub proxy); `nil` when unpaired.
    var directHostIds: Set<String>? {
        if !pairingStatuses.isEmpty {
            return Set(pairingStatuses.compactMap { $0.value.state == .open ? $0.key : nil })
        }
        return pairings.isEmpty ? nil : Set(pairings.map(\.hostId))
    }

    func pairing(for hostId: String) -> DirectPairing? {
        pairings.first { $0.hostId == hostId }
    }

    var isUnifiedSidebar: Bool { ThreadGrouping.isAllHosts(orderingHost) }

    var knownComputerEntries: [HostState] {
        let live = store.hosts
        let byId = Set(live.map(\.id))
        let extra = pairings.filter { !byId.contains($0.hostId) }.map {
            HostState(id: $0.hostId, name: $0.hostName, online: false, lastSeen: .distantPast, snapshot: nil, warps: [], questionBatches: false, error: nil, syncGeneration: 0)
        }
        return (live + extra).sorted { $0.id < $1.id }
    }

    var isShowingAllComputers: Bool { isUnifiedSidebar && knownComputerEntries.count > 1 }

    /// A sleeping desktop still sets the order. Connectivity chooses where to send work.
    var unifiedOrderingHost: String? {
        pairings.first { store.host($0.hostId)?.hasSidebarOrder == true }?.hostId ?? preferredComputer
    }

    private var preferredComputer: String? {
        let hosts = store.hosts.sorted { $0.id < $1.id }
        return pairings.first(where: { p in hosts.contains { $0.id == p.hostId && $0.online && $0.snapshot != nil } })?.hostId
            ?? pairings.first(where: { p in hosts.contains { $0.id == p.hostId && $0.snapshot != nil } })?.hostId
            ?? hosts.first(where: { $0.online && $0.snapshot != nil })?.id
            ?? hosts.first(where: { $0.snapshot != nil })?.id
            ?? pairings.first?.hostId
    }

    /// The host currently shown across root pages: `orderingHost` when explicitly selected
    /// (returning `nil` if an explicitly selected paired computer is offline with no cached
    /// snapshot, so header, Settings, and New Message never fall back to a different computer),
    /// or `preferredComputer` / first online / first known host in unified mode.
    var selectedHost: HostState? {
        let order = Dictionary(uniqueKeysWithValues: pairings.enumerated().map { ($0.element.hostId, $0.offset) })
        let hosts = store.hosts.sorted { (order[$0.id] ?? Int.max, $0.id) < (order[$1.id] ?? Int.max, $1.id) }
        if !ThreadGrouping.isAllHosts(orderingHost) {
            if let matched = hosts.first(where: { $0.id == orderingHost }) {
                return matched
            }
            if isDirectlyPaired(orderingHost) {
                return nil
            }
        }
        if let preferred = preferredComputer, let matched = hosts.first(where: { $0.id == preferred && $0.online }) {
            return matched
        }
        return hosts.first { $0.online } ?? hosts.first
    }

    func clearStopAllNotice() {
        stopAllNotice = nil
    }

    /// Runs confirmed Stop All / Resume on `AppModel` so navigating away from `ThreadListView`
    /// never loses the in-flight task or its completion notice.
    @discardableResult
    func runStopOrResumeAll(
        isStop: Bool,
        targets: [HostState],
        perHostTimeout: Duration = ThreadStore.stopAllPerHostTimeout
    ) -> Task<Void, Never>? {
        guard !targets.isEmpty, !stopAllBusy else { return nil }
        let pairedNames = Dictionary(pairings.map { ($0.hostId, $0.hostName) }, uniquingKeysWith: { first, _ in first })
        stopAllBusy = true
        return Task { @MainActor [weak self] in
            guard let self else { return }
            defer { self.stopAllBusy = false }
            let message = await ThreadListStopAllScope.execute(
                isStop: isStop, targets: targets, store: self.store,
                pairedNames: pairedNames, perHostTimeout: perHostTimeout)
            guard !Task.isCancelled else { return }
            self.stopAllNotice = message
        }
    }

    /// Selects the computer whose sidebar order Threads displays. If the newly chosen paired
    /// computer is currently offline or suspended, triggers a targeted reconnect for it.
    func chooseOrderingHost(_ hostId: String) {
        guard orderingHost != hostId else { return }
        orderingHost = hostId
        defaults.set(hostId, forKey: Self.orderingHostKey)
        let targets = ThreadGrouping.isAllHosts(hostId) ? pairings.map(\.hostId) : (isDirectlyPaired(hostId) ? [hostId] : [])
        for targetId in targets {
            let suspended = pairingStatuses[targetId]?.suspended == true
            let offline: Bool
            if case .offline = store.connectionState(for: targetId) { offline = true }
            else { offline = store.host(targetId)?.online == false }
            if suspended || offline { reconnect(hostId: targetId) }
        }
    }

    func chooseFoldIdleThreads(_ fold: Bool) {
        guard foldIdleThreads != fold else { return }
        foldIdleThreads = fold
        defaults.set(fold, forKey: Self.foldIdleThreadsKey)
    }

    /// Per-pairing connection, move, and suspension state owned by `AppModel`.
    @MainActor
    private final class PairingSession {
        let token: UInt64
        let hostId: String
        let daemon: Shared<IrohDaemonAddress?>
        let irohFirst: Shared<Bool>
        let irohFailed = Shared<Bool>(false)
        let irohPath = Shared<IrohConnector?>(nil)
        let olderPathConnector = Shared<(any RiverPilotConnector)?>(nil)
        var olderPathFor: (details: WssDetails?, key: any DeviceKey)?
        var moveTask: Task<Void, Never>?
        var moveAttempt = 0
        var offerLive = false
        var moveFailed = false
        var suspended = false

        init(token: UInt64, pairing: DirectPairing) {
            self.token = token
            self.hostId = pairing.hostId
            self.daemon = Shared(pairing.iroh)
            self.irohFirst = Shared(pairing.movedToIroh)
        }

        func cancelMove() {
            moveAttempt += 1
            moveTask?.cancel()
            moveTask = nil
        }
    }

    private let keys: any DeviceKeyStore
    private let pairingsStore: any DirectPairingStore
    private let transportKeys: any TransportKeyStore
    /// River Pilot instances this phone forgot while it could not tell them.
    private let removals: any PendingRemovalStore
    /// The attempt under way to tell each of them, by host id.
    private var removalAttempts: [String: Task<Void, Never>] = [:]
    private let core: PhoneCore
    /// What the computer's device list shows for this phone.
    private let device: PhoneDeviceInfo
    private let transport: @Sendable (ServerTrust) -> any WebSocketOpener
    /// How long a pairing attempt may take to connect, and the waits between attempts.
    private let pairingTiming: RelayTiming
    /// How a pairing attempt or background pause waits; a test's own clock in tests.
    private let sleep: @Sendable (Duration) async throws -> Void
    /// Where the app keeps its settings; the views' own go here too.
    let defaults: UserDefaults
    /// Usage analytics, on in a build that names a Mixpanel project. The sample's send nothing.
    let usage: UsageAnalytics
    private let autoDirectPair: Bool
    /// Whether this is the model of the sample computer (`SampleMode`), which pairs with nothing.
    let isSample: Bool
    /// Whether this run has already put the notification question, so each sync does not read the settings again.
    private var askedToNotify = false
    private var directPairOptOut: Set<String>
    private var autoDirectPairAttempted: Set<String> = []
    private var isBackgrounded = false
    /// How long the connections stay up after the user leaves the app, so that a reply that
    /// finishes just then still tells them.
    private let backgroundPauseDelay: Duration
    /// The seconds the system still allows in the background; a test's own in tests.
    private let backgroundTimeRemaining: @MainActor () -> TimeInterval
    /// Whether the app is in the background as the system has it: one it started there has no scene to say so.
    private let appInBackground: @MainActor () -> Bool
    /// What the pause must leave of the system's allowance to seal and drain the connections in.
    static let backgroundPauseMargin: TimeInterval = 5
    /// Work that needs the connections while the app is in the background: a notification's
    /// action, or a background refresh. The pause waits for the last of it.
    private var backgroundWork = 0
    /// Told once a pause has drained what the computers had sent, before the app may be suspended.
    var beforeBackgroundSuspend: (() async -> Void)?
    private let onForgetTransportKey: (@Sendable (String) -> Void)?
    private let caches: URL?
    private let outbox: Outbox

    /// Running Iroh endpoints (one per paired daemon endpoint ID), with path tracking and
    /// thread-safe `NWPathMonitor` fan-out.
    private let irohEndpoints: IrohEndpoints
    /// Multi-computer connection multiplexer backing `store`.
    let multiRelay: MultiRelay
    /// Active sessions by `hostId`.
    private var sessions: [String: PairingSession] = [:]
    /// Saved pairings whose sessions could not be created at launch (e.g. locked Keychain);
    /// retried on start, foreground, and network change without discarding the pairing.
    private var failedSessionHostIds: Set<String> = []
    /// Observes `multiRelay.statusUpdates` for per-slot states and settled host pruning.
    private var statusPump: Task<Void, Never>?
    /// Every host ID seen from any open slot during this session (never pruned while active).
    private var seenHostIds: Set<String> = []
    /// Most recent `settledHostIds` published by `MultiRelay`, or `nil` while any slot is unsettled.
    private var lastSettledHostIds: Set<String>?

    /// The task spending a pairing code, until its River Pilot welcomes it.
    private var pairingTask: Task<Void, Never>?
    private var directPairTimeout: Task<Void, Never>?
    private var directPairHubId: String?
    /// The endpoint of a pairing over Iroh under way, with its new transport key; adopted into
    /// `irohEndpoints` once the River Pilot welcomes it.
    private var pairingClient: (any IrohClient)?
    /// Iroh endpoint currently being dialed by an in-flight pairing attempt (must not be torn down).
    private var pendingPairingEndpoint: String?
    /// Endpoints whose transport-key deletion was deferred while a replacement pairing or
    /// in-flight promotion owned them.
    private var deferredForgottenEndpoints: Set<String> = []
    private var attempt = 0

    /// Grace-period pause timer and active drain/teardown task when entering the background.
    private var pauseTask: Task<Void, Never>?
    private var activePauseCleanup: Task<Void, Never>?
    private var backgroundEpoch: UInt64 = 0
    private var currentBackgroundTaskBox: Shared<UIBackgroundTaskIdentifier>?
    /// Optional test hook invoked when `activePauseCleanup` finishes and ends its background task.
    var onBackgroundCleanupEnded: (() -> Void)?

    private let monitor = NWPathMonitor()
    private var lastPathStatus: NWPath.Status?
    private var lastPath: NWPath?
    private var started = false
    private let selfBox = WeakModelBox()
    private let teardownTasks = Shared<[Task<Void, Never>]>([])

    /// Refusals handled, stale ones included: what a test waits on before
    /// checking that a stale one changed nothing.
    private(set) var refusalsHandled = 0

    private static let orderingHostKey = "sidebarOrderingHost"
    private static let foldIdleThreadsKey = "foldIdleThreads"
    private static let directPairOptOutKey = "directPairOptOut"

    init(
        keys: any DeviceKeyStore = KeychainDeviceKeyStore(),
        pairings: any DirectPairingStore = KeychainDirectPairingStore(),
        transportKeys: any TransportKeyStore = KeychainTransportKeyStore(),
        removals: any PendingRemovalStore = KeychainPendingRemovalStore(),
        core: PhoneCore = .live,
        device: PhoneDeviceInfo = DeviceDescription.current(),
        transport: @escaping @Sendable (ServerTrust) -> any WebSocketOpener = { AppModel.opener(for: $0) },
        pairingTiming: RelayTiming = RelayTiming(),
        sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) },
        defaults: UserDefaults = .standard,
        backgroundPauseDelay: Duration = .seconds(25),
        backgroundTimeRemaining: @escaping @MainActor () -> TimeInterval = { UIApplication.shared.backgroundTimeRemaining },
        appInBackground: @escaping @MainActor () -> Bool = { UIApplication.shared.applicationState == .background },
        cacheDirectory: URL? = nil,
        legacyCacheDirectory: URL? = nil,
        outboxFile: URL? = nil,
        isSample: Bool = false,
        onForgetTransportKey: (@Sendable (String) -> Void)? = nil,
        autoDirectPair: Bool = true,
        usage: UsageAnalytics? = nil
    ) {
        self.keys = keys
        self.pairingsStore = pairings
        self.transportKeys = transportKeys
        self.removals = removals
        self.core = core
        self.device = device
        self.transport = transport
        self.pairingTiming = pairingTiming
        self.sleep = sleep
        self.defaults = defaults
        self.usage = usage ?? (isSample
            ? .unavailable(defaults: defaults)
            : UsageAnalytics(
                defaults: defaults, token: BuildInfo.mixpanelToken(), appVersion: BuildInfo(bundle: .main).version))
        self.autoDirectPair = autoDirectPair
        self.isSample = isSample
        self.directPairOptOut = Set(defaults.stringArray(forKey: Self.directPairOptOutKey) ?? [])
        self.backgroundPauseDelay = backgroundPauseDelay
        self.backgroundTimeRemaining = backgroundTimeRemaining
        self.appInBackground = appInBackground
        self.onForgetTransportKey = onForgetTransportKey
        self.orderingHost = defaults.string(forKey: Self.orderingHostKey) ?? ""
        self.foldIdleThreads = defaults.object(forKey: Self.foldIdleThreadsKey) as? Bool ?? true

        let defaultFolder = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("river-pilot-sync", isDirectory: true)
        let defaultLegacyFolder = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("river-pilot-sync", isDirectory: true)
        let folder = cacheDirectory ?? defaultFolder
        let legacyFolder = legacyCacheDirectory ?? (cacheDirectory == nil ? defaultLegacyFolder : nil)
        var caches: URL? = folder
        var problems: [String] = []
        do {
            if let legacyFolder {
                SavedSidebar.migrate(from: legacyFolder, to: folder)
            }
            try SavedSidebar.prepareDirectory(folder)
        } catch {
            caches = nil
            problems.append(error.localizedDescription)
        }
        var saved: [DirectPairing] = []
        var pairingsLoaded = false
        do {
            saved = try pairings.loadAll()
            pairingsLoaded = true
        } catch {
            problems.append("Could not read this phone’s pairings: \(error.localizedDescription)")
        }
        self.pairings = saved
        if pairingsLoaded, saved.isEmpty, let dir = caches {
            try? FileManager.default.removeItem(at: dir)
            if (try? SavedSidebar.prepareDirectory(dir)) == nil {
                caches = nil
            }
        }
        self.caches = caches
        outbox = Outbox(
            file: outboxFile
                ?? FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
                .appendingPathComponent("river-pilot-outbox.json"))

        // One-time upgrade migration: if an existing single-pairing user has a legacy transport key
        // and no per-endpoint key yet, copy it to that pairing's endpoint slot so it is never
        // attributed to a second computer.
        Self.migrateLegacyTransportKeyIfNeeded(for: saved, transportKeys: transportKeys)

        let box = selfBox
        let endpoints = IrohEndpoints(
            core: core, transportKeys: transportKeys, device: device,
            onPathsChanged: { paths in
                Task { @MainActor in box.model?.syncConnectionPaths(from: paths) }
            })
        self.irohEndpoints = endpoints

        var initialSessions: [String: PairingSession] = [:]
        var failedHosts: Set<String> = []
        let allocator = SlotTokenAllocator()
        var specs: [InitialSlotSpec] = []
        for savedPairing in saved {
            let token = allocator.allocate(hostId: savedPairing.hostId, endpointId: savedPairing.iroh?.endpointId)
            do {
                let (session, connector) = try Self.buildSession(
                    token: token, pairing: savedPairing, keys: keys,
                    irohEndpoints: endpoints, transport: transport, box: box)
                initialSessions[savedPairing.hostId] = session
                specs.append(
                    InitialSlotSpec(
                        token: token, hostId: savedPairing.hostId,
                        endpointId: savedPairing.iroh?.endpointId, connector: connector))
            } catch {
                allocator.release(hostId: savedPairing.hostId, token: token)
                problems.append(error.localizedDescription)
                failedHosts.insert(savedPairing.hostId)
            }
        }
        let relay = MultiRelay(
            onSlotPaused: { endpointId in
                Task { @MainActor in box.model?.releaseEndpointIfIdle(endpointId) }
            },
            allocator: allocator,
            initialSlots: specs)
        self.multiRelay = relay
        self.sessions = initialSessions
        self.failedSessionHostIds = failedHosts
        self.store = ThreadStore(
            relay: relay, cacheDirectory: caches, legacyCacheDirectory: legacyFolder, outbox: outbox)
        self.startupError = problems.isEmpty ? nil : problems.joined(separator: "\n")
        box.model = self
        self.store.onHostSynced = { [weak self] hostId in
            self?.seenHostIds.insert(hostId)
            self?.pruneUnownedCacheIfSettled()
            self?.scheduleAutoDirectPair()
            self?.askToNotifyOnce()
            // The Docs tab's unread mark is counted from the index, so a computer's sync fills it.
            if let self { Task { await self.documents.refresh(store: self.store) } }
        }
        self.store.onUsage = { [usage = self.usage] in usage.track($0) }
        syncLegacyTransportKey()
    }

    /// Asks to send notifications as soon as a computer first answers, while the
    /// user is looking: iOS shows its question once, and a later call is silent.
    /// The sample computer and the UI tests never ask.
    private func askToNotifyOnce() {
        let testing = CommandLine.arguments.contains("-ui-testing") || ProcessInfo.processInfo.environment["XCTestConfigurationFilePath"] != nil
        guard !askedToNotify, !isSample, !testing, !appInBackground() else { return }
        askedToNotify = true
        Task { _ = await Notifier.allowed(asking: true) }
    }

    deinit {
        monitor.cancel()
        for task in teardownTasks.exchange([]) { task.cancel() }
        let relay = multiRelay
        let endpoints = irohEndpoints
        Task {
            await relay.close()
            endpoints.releaseAll()
        }
    }

    /// The socket the app opens for `trust`. A River Pilot's own certificate goes
    /// through the Network framework, which App Transport Security does not
    /// govern: URLSession would refuse its self-signed certificate on a DNS
    /// name, such as a MagicDNS one, whatever the pin says.
    nonisolated static func opener(for trust: ServerTrust) -> any WebSocketOpener {
        switch trust {
        case .certificate(let pin): NetworkWebSocketOpener(pin: pin)
        }
    }

    // MARK: - Per-pairing sessions & connectors

    private static func buildSession(
        token: UInt64,
        pairing: DirectPairing,
        keys: any DeviceKeyStore,
        irohEndpoints: IrohEndpoints,
        transport: @escaping @Sendable (ServerTrust) -> any WebSocketOpener,
        box: WeakModelBox
    ) throws -> (PairingSession, PairedConnector) {
        let key = try keys.loadOrCreate()
        guard pairing.iroh != nil || pairing.olderPath != nil else {
            throw PhoneCoreError.invalidInput("This phone’s pairing names no way to reach its River Pilot. Pair again.")
        }
        let session = PairingSession(token: token, pairing: pairing)
        if pairing.movedToIroh {
            _ = try makeIrohConnector(
                session: session, key: key, pairing: pairing, irohEndpoints: irohEndpoints, box: box)
        }
        try makeOlderPath(
            pairing.olderPath, session: session, key: key, transport: transport, box: box)
        let (route, iroh, older, failed) = (
            session.irohFirst, session.irohPath, session.olderPathConnector, session.irohFailed
        )
        let hostId = pairing.hostId
        let device = pairing.device
        let token = session.token
        let daemon = session.daemon
        let fallback = pairing.iroh
        let connector = PairedConnector(
            route: { route.value ? .irohFirst : .wss },
            iroh: {
                if let existing = iroh.value { return existing }
                guard let addr = daemon.value ?? fallback,
                    let client = try? irohEndpoints.endpoint(for: addr.endpointId, key: key)
                else { return nil }
                let rebuilt = IrohConnector(
                    client: client,
                    daemon: { daemon.value ?? addr },
                    accepts: { $0.hostId == hostId && $0.device == device },
                    welcomed: { welcome in
                        Task { @MainActor in box.model?.welcomed(welcome, hostId: hostId, token: token) }
                    },
                    refused: { refusal in
                        Task { @MainActor in box.model?.refused(refusal, hostId: hostId, token: token) }
                    },
                    events: { event in
                        Task { @MainActor in box.model?.sessionEvent(event, hostId: hostId, token: token) }
                    })
                iroh.value = rebuilt
                return rebuilt
            },
            olderPath: { older.value },
            fellBack: { failed.value = true })
        return (session, connector)
    }

    private static func makeOlderPath(
        _ details: WssDetails?,
        session: PairingSession,
        key: any DeviceKey,
        transport: @escaping @Sendable (ServerTrust) -> any WebSocketOpener,
        box: WeakModelBox
    ) throws {
        session.olderPathFor = (details, key)
        let failed = session.irohFailed
        let (hostId, token) = (session.hostId, session.token)
        session.olderPathConnector.value = try details.map { wss in
            try DirectOpener(
                url: wss.url, transport: transport(.certificate(pin: wss.pin)), key: key, pin: wss.pin,
                welcomed: { welcome in
                    let afterIrohFailed = failed.exchange(false)
                    Task { @MainActor in
                        box.model?.welcomedOverWss(
                            welcome, afterIrohFailed: afterIrohFailed, hostId: hostId, token: token)
                    }
                },
                refused: { refusal in
                    Task { @MainActor in box.model?.refused(refusal, hostId: hostId, token: token) }
                })
        }
    }

    private static func makeIrohConnector(
        session: PairingSession,
        key: any DeviceKey,
        pairing: DirectPairing,
        irohEndpoints: IrohEndpoints,
        box: WeakModelBox
    ) throws -> IrohConnector {
        if let existing = session.irohPath.value { return existing }
        guard let fallback = pairing.iroh else {
            throw PhoneCoreError.invalidInput("This phone’s pairing names no Iroh endpoint.")
        }
        let client = try irohEndpoints.endpoint(for: fallback.endpointId, key: key)
        let daemon = session.daemon
        let (hostId, device, token) = (pairing.hostId, pairing.device, session.token)
        let connector = IrohConnector(
            client: client,
            daemon: { daemon.value ?? fallback },
            accepts: { $0.hostId == hostId && $0.device == device },
            welcomed: { welcome in
                Task { @MainActor in box.model?.welcomed(welcome, hostId: hostId, token: token) }
            },
            refused: { refusal in
                Task { @MainActor in box.model?.refused(refusal, hostId: hostId, token: token) }
            },
            events: { event in
                Task { @MainActor in box.model?.sessionEvent(event, hostId: hostId, token: token) }
            })
        session.irohPath.value = connector
        return connector
    }

    /// A welcome over `wss://` for one paired computer.
    private func welcomedOverWss(
        _ welcome: DirectHandshake.Welcome, afterIrohFailed: Bool, hostId: String, token: UInt64
    ) {
        guard let session = sessions[hostId], session.token == token,
            multiRelay.currentSlotToken(for: hostId) == token,
            var current = pairing(for: hostId)
        else { return }
        connectionPaths[hostId] = nil
        if let ep = current.iroh?.endpointId { irohEndpoints.leftIroh(endpointId: ep) }
        if afterIrohFailed { session.moveFailed = true }
        func olderPathFirst() {
            guard current.irohPrimary == true, current.wss != nil else { return }
            current.irohPrimary = false
            session.irohFirst.value = false
            savePairing(current, expectedToken: token)
            releaseIrohEndpoint(for: hostId, expectedToken: token)
        }
        if afterIrohFailed { olderPathFirst() }
        switch welcome.iroh {
        case .unreadable:
            return
        case .absent:
            session.offerLive = false
            session.moveFailed = false
            olderPathFirst()
            if pairing(for: hostId)?.movedToIroh != true {
                session.cancelMove()
                releaseIrohEndpoint(for: hostId, expectedToken: token)
            }
        case .endpoint(let offer):
            if let known = current.iroh, known.endpointId != offer.endpointId {
                session.offerLive = false
                startupError =
                    "\(current.hostName) offers another connection key than the one this phone knows. Pair again to use it."
                session.cancelMove()
                releaseIrohEndpoint(for: hostId, expectedToken: token)
                return
            }
            session.offerLive = true
            current.iroh = offer
            savePairing(current, expectedToken: token)
            Task { await multiRelay.updateEndpoint(offer.endpointId, for: hostId, expectedToken: token) }
            if !session.moveFailed { startMove(hostId: hostId) }
        }
    }

    /// Dials the saved Iroh endpoint beside the `wss://` session for `hostId`, with the key alone,
    /// and moves that slot's session there once no call is in flight.
    private func startMove(hostId: String) {
        guard let session = sessions[hostId], session.moveTask == nil,
            let current = pairing(for: hostId), !current.movedToIroh, current.iroh != nil
        else { return }
        let token = session.token
        let connector: IrohConnector
        do {
            connector = try Self.makeIrohConnector(
                session: session, key: try keys.loadOrCreate(), pairing: current,
                irohEndpoints: irohEndpoints, box: selfBox)
            syncLegacyTransportKey()
        } catch {
            startupError = "Could not start the move to the new connection: \(error.localizedDescription)"
            return
        }
        let relay = multiRelay
        let (expectedHostId, device) = (current.hostId, current.device)
        session.moveAttempt += 1
        let move = session.moveAttempt
        session.moveTask = Task { [weak self] in
            let outcome: AdoptOutcome
            do {
                let (connection, welcome) = try await connector.dial()
                if welcome.hostId == expectedHostId, welcome.device == device {
                    outcome = await relay.adopt(connection, for: expectedHostId, expectedToken: token)
                } else {
                    connection.close()
                    outcome = .notAdopted
                }
            } catch {
                outcome = .notAdopted
            }
            self?.moveEnded(outcome, hostId: expectedHostId, token: token, move: move)
        }
    }

    private func moveEnded(_ outcome: AdoptOutcome, hostId: String, token: UInt64, move: Int) {
        guard let session = sessions[hostId], session.token == token, session.moveAttempt == move else { return }
        session.moveTask = nil
        if outcome == .endedWhileWaiting {
            if session.offerLive { startMove(hostId: hostId) } else { releaseIrohEndpoint(for: hostId, expectedToken: token) }
            return
        }
        let adopted = outcome == .adopted
        session.moveFailed = !adopted
        guard adopted else {
            releaseIrohEndpoint(for: hostId, expectedToken: token)
            return
        }
        guard var current = pairing(for: hostId), current.iroh != nil else { return }
        current.irohPrimary = true
        session.irohFirst.value = true
        savePairing(current, expectedToken: token)
        syncLegacyTransportKey()
    }

    /// An Iroh welcome for one paired computer: replaces its saved relays, lookup, direct
    /// addresses, `wss://` details, and fallback.
    private func welcomed(_ welcome: IrohWelcome, hostId: String, token: UInt64) {
        guard let session = sessions[hostId], session.token == token,
            multiRelay.currentSlotToken(for: hostId) == token,
            var current = pairing(for: hostId), var iroh = current.iroh
        else { return }
        guard welcome.hostId == current.hostId, welcome.device == current.device else { return }
        iroh.relays = IrohDaemonAddress.sanitize(relays: welcome.relays)
        iroh.lookup = IrohDaemonAddress.sanitize(lookup: welcome.lookup)
        iroh.addrs = IrohDaemonAddress.sanitize(addrs: welcome.addrs)
        current.iroh = iroh
        current.hostName = welcome.hostName
        if let wss = welcome.wss, wss.isPinnedWss {
            current.url = wss.url
            current.pin = wss.pin
        }
        if let fallback = welcome.fallback, fallback.isPinnedWss { current.fallback = fallback }
        savePairing(current, expectedToken: token)
    }

    /// A path or settings change on one paired computer's Iroh session.
    private func sessionEvent(_ event: IrohSessionEvent, hostId: String, token: UInt64) {
        guard let session = sessions[hostId], session.token == token,
            multiRelay.currentSlotToken(for: hostId) == token,
            var current = pairing(for: hostId)
        else { return }
        switch event {
        case .frame:
            break
        case .pathChanged(let path):
            connectionPaths[hostId] = path
            if let ep = current.iroh?.endpointId {
                irohEndpoints.recordPath(path, for: ep)
            }
        case .settingsChanged(let relays, let lookup, let addrs):
            guard var iroh = current.iroh else { return }
            iroh.relays = IrohDaemonAddress.sanitize(relays: relays)
            iroh.lookup = IrohDaemonAddress.sanitize(lookup: lookup)
            iroh.addrs = IrohDaemonAddress.sanitize(addrs: addrs)
            current.iroh = iroh
            savePairing(current, expectedToken: token)
        }
    }

    private func syncConnectionPaths(from pathsByEndpoint: [String: IrohPath]) {
        var updated: [String: IrohPath] = [:]
        for paired in pairings {
            if let ep = paired.iroh?.endpointId, let path = pathsByEndpoint[ep] {
                updated[paired.hostId] = path
            }
        }
        connectionPaths = updated
    }

    /// What one paired computer's Iroh endpoint says about itself, for Settings.
    func endpointDiagnostics(for hostId: String) -> IrohDiagnostics? {
        guard let ep = pairing(for: hostId)?.iroh?.endpointId else { return nil }
        return irohEndpoints.diagnostics(for: ep)
    }

    /// Every paired computer's connection state in words a support request can carry: public
    /// ids, paths and last errors, never a key, code or signature.
    func diagnosticsReport() -> String {
        var lines = ["River Pilot for iPhone \(device.appVersion), \(device.model), \(device.os)"]
        if pairings.isEmpty {
            lines.append("Not paired")
        } else {
            for paired in pairings {
                lines.append("Paired with: \(paired.hostName) (\(paired.hostId))")
                if let iroh = paired.iroh {
                    lines.append("Computer id: \(iroh.endpointId)")
                    lines.append(
                        "Relays: \(iroh.relays.isEmpty ? "none" : iroh.relays.map(\.absoluteString).joined(separator: ", "))")
                    lines.append("Direct addresses: \(iroh.addrs.isEmpty ? "none" : iroh.addrs.joined(separator: ", "))")
                }
                if let url = paired.url { lines.append("Older path: \(url.absoluteString)") }
                lines.append("Iroh first: \(paired.movedToIroh ? "yes" : "no")")
                if let path = connectionPaths[paired.hostId] {
                    lines.append("Path: \(path.kind) \(path.remote)")
                }
                if let diagnostics = endpointDiagnostics(for: paired.hostId) {
                    lines.append("Transport id: \(diagnostics.transportId)")
                    lines.append("Home relay: \(diagnostics.homeRelay ?? "none")")
                    if let error = diagnostics.lastError { lines.append("Endpoint error: \(error)") }
                }
                let state = pairingStatuses[paired.hostId]?.state ?? store.connectionState(for: paired.hostId)
                switch state {
                case .connecting: lines.append("Connection: connecting")
                case .open: lines.append("Connection: connected")
                case .offline(let reason): lines.append("Connection: offline, \(reason)")
                }
                if let failure = pairingStatuses[paired.hostId]?.lastFailure {
                    lines.append("Last failure: \(failure.reason)")
                }
            }
        }
        if let startupError { lines.append("Error: \(startupError)") }
        return lines.joined(separator: "\n")
    }

    /// Updates an existing pairing in memory and in the Keychain, only if `expectedToken` still
    /// owns its slot and the `(hostId, device)` identity matches (never resurrecting a forgotten
    /// pairing).
    private func savePairing(_ changed: DirectPairing, expectedToken: UInt64) {
        guard let session = sessions[changed.hostId], session.token == expectedToken,
            multiRelay.currentSlotToken(for: changed.hostId) == expectedToken,
            let index = pairings.firstIndex(where: { $0.hostId == changed.hostId && $0.device == changed.device })
        else { return }
        guard pairings[index] != changed else { return }
        pairings[index] = changed
        session.daemon.value = changed.iroh
        if let made = session.olderPathFor, made.details != changed.olderPath {
            do {
                try Self.makeOlderPath(
                    changed.olderPath, session: session, key: made.key, transport: transport, box: selfBox)
            } catch {
                startupError = error.localizedDescription
            }
        }
        do {
            try pairingsStore.saveAll(pairings)
        } catch {
            startupError = "Could not save this phone’s pairings: \(error.localizedDescription)"
        }
    }

    /// Keeps the legacy single `"iroh-transport-key"` item mirrored to the primary pairing's
    /// endpoint secret so downgrades to a single-pairing build retain their transport key.
    private func syncLegacyTransportKey() {
        if let primaryEndpoint = pairings.first?.iroh?.endpointId,
            let secret = try? transportKeys.load(endpointId: primaryEndpoint)
        {
            try? transportKeys.save(secret)
        } else {
            try? transportKeys.clear()
        }
    }

    // MARK: - App lifecycle & network monitoring

    func start() {
        guard !started else { return }
        started = true
        let statuses = multiRelay.statusUpdates
        let pump = Task { [weak self] in
            for await status in statuses {
                guard let self else { return }
                self.applyRelayStatus(status)
            }
        }
        statusPump = pump
        teardownTasks.value.append(pump)
        store.start()
        rebuildSessionsIfNeeded()
        tellForgottenRiverPilots()
        #if DEBUG
            let arguments = CommandLine.arguments
            if let index = arguments.firstIndex(of: "-thread"), arguments.indices.contains(index + 1) {
                let parts = arguments[index + 1].split(separator: "/", maxSplits: 1).map(String.init)
                if parts.count == 2 {
                    selectedTab = .threads
                    paths[.threads] = [.thread(ThreadKey(host: parts[0], thread: parts[1]))]
                }
            }
        #endif
        let tell = endpointsHearANetworkChange
        let last = Shared<NWPath?>(nil)
        monitor.pathUpdateHandler = { [weak self] path in
            if last.value != path {
                last.value = path
                tell()
            }
            Task { @MainActor in self?.pathChanged(path) }
        }
        monitor.start(queue: DispatchQueue(label: "ai.river.pilot.network-path"))
    }

    private func applyRelayStatus(_ status: MultiRelayStatus) {
        pairingStatuses = status.slotStates
        for (hostId, state) in status.hostConnections where state == .open {
            seenHostIds.insert(hostId)
        }
        lastSettledHostIds = status.settledHostIds
        pruneUnownedCacheIfSettled()
    }

    /// Prunes truly unowned cached hosts (leftovers from earlier forgotten pairings) only once
    /// every paired computer has an active session, is online, and has loaded its initial snapshot
    /// so offline linked peers referenced in `sidebarThreads` and retry-pending pairings are never
    /// wiped.
    private func pruneUnownedCacheIfSettled() {
        guard failedSessionHostIds.isEmpty, !pairings.isEmpty, let settled = lastSettledHostIds else { return }
        guard pairings.allSatisfy({ (store.host($0.hostId)?.syncGeneration ?? 0) > 0 }) else { return }
        var keep = settled
        keep.formUnion(pairings.map(\.hostId))
        keep.formUnion(seenHostIds)
        for host in store.hosts where host.online {
            if let rows = host.snapshot?.sidebarThreads {
                keep.formUnion(rows.map(\.host))
            }
        }
        store.pruneUnownedCachedHosts(keeping: keep)
        if !isUnifiedSidebar && !keep.contains(orderingHost) {
            let fallback =
                pairings.count > 1 ? ThreadGrouping.allHosts
                : (store.hosts.first { $0.online && keep.contains($0.id) }?.id ?? pairings.first?.hostId ?? "")
            orderingHost = fallback
            defaults.set(fallback, forKey: Self.orderingHostKey)
        }
    }

    /// Tells every active Iroh endpoint (all settled slots plus any pairing under way) of a
    /// network change, directly from `NWPathMonitor`'s queue.
    nonisolated var endpointsHearANetworkChange: @Sendable () -> Void {
        let endpoints = irohEndpoints
        return { endpoints.networkChange() }
    }

    private func pathChanged(_ path: NWPath) {
        defer {
            lastPathStatus = path.status
            lastPath = path
        }
        store.linkChanged(constrained: path.isConstrained)
        if lastPath != nil, path != lastPath, path.status == .satisfied { networkChanged() }
        guard path.status == .satisfied, lastPathStatus != .satisfied, lastPathStatus != nil else { return }
        let hasUnsuspended = sessions.values.contains { !$0.suspended }
        guard hasUnsuspended else { return }
        Task { await multiRelay.reconnectOfflineIfUnsuspended() }
    }

    /// The phone joined another network, or a path it had changed.
    func networkChanged() {
        tellForgottenRiverPilots()
        rebuildSessionsIfNeeded()
        if connects {
            Task { await multiRelay.reconnectOfflineIfUnsuspended() }
        }
        for (hostId, session) in sessions where session.offerLive && !session.suspended {
            startMove(hostId: hostId)
        }
    }

    /// Unsuspends and reconnects one paired computer (or all computers when `hostId` is `nil`).
    func reconnect(hostId: String? = nil) {
        let pendingCleanup = cancelPendingPauseAndReturnActiveCleanup()
        let resumeEpoch = backgroundEpoch
        if let hostId {
            sessions[hostId]?.suspended = false
            Task { [weak self] in
                await pendingCleanup?.value
                guard let self, self.backgroundEpoch == resumeEpoch else { return }
                await self.multiRelay.reconnectHost(hostId)
            }
        } else {
            for session in sessions.values { session.suspended = false }
            Task { [weak self] in
                await pendingCleanup?.value
                guard let self, self.backgroundEpoch == resumeEpoch else { return }
                await self.multiRelay.reconnectNow()
            }
        }
    }

    /// The app went to the background. Saves sidebars immediately and, after a grace period
    /// (or when iOS expires the background task), pauses settled computer connections by sealing
    /// and draining buffered frames before releasing their Iroh endpoints. Active pairing attempts
    /// waiting for Allow stay under way: only the user's Cancel ends them.
    func backgrounded() {
        isBackgrounded = true
        usage.appEnteredBackground()
        if directPairIsAutomatic { cancelDirectPair(requeueAuto: true) }
        store.saveSidebars()
        _ = cancelPendingPauseAndReturnActiveCleanup()
        guard connects else { return }
        schedulePause(after: backgroundPauseDelay)
    }

    /// How long the connections may stay up from now: `wanted`, or less where the system
    /// allows less, so that the pause ends before its limit.
    func backgroundGrace(_ wanted: Duration) -> Duration {
        let remaining = backgroundTimeRemaining()
        // In the foreground, and where the system sets no limit, the time left is not a number of seconds.
        guard remaining.isFinite, remaining < 3_600 else { return wanted }
        return min(wanted, .seconds(max(0, remaining - Self.backgroundPauseMargin)))
    }

    /// Pauses the connections after `wanted`, under a background task that pauses them at
    /// once if the system ends it first.
    private func schedulePause(after wanted: Duration) {
        backgroundEpoch += 1
        let epoch = backgroundEpoch
        let taskIdBox = Shared<UIBackgroundTaskIdentifier>(.invalid)
        currentBackgroundTaskBox = taskIdBox
        let bgId = UIApplication.shared.beginBackgroundTask(withName: "river-pilot-pause") { [weak self] in
            Task { @MainActor in
                guard let self else {
                    Self.endBackgroundTask(in: taskIdBox)
                    return
                }
                guard self.backgroundEpoch == epoch else {
                    Self.endBackgroundTask(in: taskIdBox)
                    return
                }
                self.startPauseCleanupIfNeeded(epoch: epoch, taskIdBox: taskIdBox)
            }
        }
        taskIdBox.value = bgId
        let sleep = self.sleep
        let delay = backgroundGrace(wanted)
        pauseTask = Task { [weak self] in
            do {
                if delay > .zero {
                    try await sleep(delay)
                }
            } catch {
                return
            }
            guard !Task.isCancelled, let self, self.backgroundEpoch == epoch else { return }
            // Work under way keeps the connections: it pauses them when it ends.
            if self.backgroundWork > 0 {
                self.pauseTask = nil
                return
            }
            self.startPauseCleanupIfNeeded(epoch: epoch, taskIdBox: taskIdBox)
        }
    }

    /// Runs `work` with the connections up though the app is in the background, as a
    /// notification's action and a background refresh need, and pauses them again after it,
    /// before returning. In the foreground it only runs `work`.
    func withBackgroundConnection<T>(_ work: @MainActor () async -> T) async -> T {
        // An app the system started in the background has no scene to tell it so.
        if !isBackgrounded, appInBackground() { isBackgrounded = true }
        backgroundWork += 1
        // The app stays awake until the work and the pause after it are done.
        let awake = Shared<UIBackgroundTaskIdentifier>(.invalid)
        awake.value = UIApplication.shared.beginBackgroundTask(withName: "river-pilot-background-work") {
            Task { @MainActor in Self.endBackgroundTask(in: awake) }
        }
        defer { Self.endBackgroundTask(in: awake) }
        if isBackgrounded, connects {
            if pauseTask == nil {
                await resumeInBackground()
            } else {
                // Still within the grace period: only what dropped needs dialing again.
                await multiRelay.reconnectOfflineIfUnsuspended()
            }
        }
        let result = await work()
        backgroundWork -= 1
        if backgroundWork == 0, isBackgrounded, connects, pauseTask == nil {
            await pauseNow()
        }
        return result
    }

    /// Brings paused connections back as foregrounding does, the app staying in the background.
    private func resumeInBackground() async {
        let pendingCleanup = cancelPendingPauseAndReturnActiveCleanup()
        let epoch = backgroundEpoch
        rebuildSessionsIfNeeded()
        for session in sessions.values { session.suspended = false }
        await pendingCleanup?.value
        guard backgroundEpoch == epoch, isBackgrounded else { return }
        irohEndpoints.networkChange()
        await multiRelay.resume()
        guard backgroundEpoch == epoch, isBackgrounded else { return }
        if store.connection == .open { store.resync() }
    }

    /// Pauses the connections now and waits until they are sealed, drained and saved.
    private func pauseNow() async {
        _ = cancelPendingPauseAndReturnActiveCleanup()
        schedulePause(after: .zero)
        await pauseTask?.value
        await activePauseCleanup?.value
    }

    /// Connects to every paired computer and waits, for `budget` at most, until each has sent
    /// its threads as they are now; then `flush` tells of what changed and the connections
    /// pause again. False when a computer could not be reached in time. The sample has no
    /// computer to ask.
    func backgroundSync(budget: Duration, step: Duration = .milliseconds(200), then flush: () async -> Void) async -> Bool {
        guard !isSample, connects else { return true }
        start()
        let hosts = pairings.map(\.hostId)
        // A computer whose connection is still up holds its threads as they are; any other must sync again.
        let live = Set(hosts.filter { store.hasCurrentSnapshot($0) })
        let before = Dictionary(hosts.map { ($0, store.host($0)?.syncGeneration ?? 0) }, uniquingKeysWith: { first, _ in first })
        let synced = { [store] in
            hosts.allSatisfy { host in
                store.hasCurrentSnapshot(host) && (live.contains(host) || (store.host(host)?.syncGeneration ?? 0) > (before[host] ?? 0))
            }
        }
        return await withBackgroundConnection {
            var waited = Duration.zero
            while !synced(), waited < budget, !Task.isCancelled {
                do { try await sleep(step) } catch { break }
                waited += step
            }
            let done = synced()
            await flush()
            return done
        }
    }

    /// Runs drain, sidebar save, connector invalidation, and endpoint release inside a single
    /// tracked `activePauseCleanup` task so foreground resume / reconnect always awaits the entire
    /// teardown before restarting slots.
    private func startPauseCleanupIfNeeded(epoch: UInt64, taskIdBox: Shared<UIBackgroundTaskIdentifier>) {
        pauseTask?.cancel()
        pauseTask = nil
        if let existing = activePauseCleanup {
            Task { @MainActor [weak self] in
                await existing.value
                guard let self, self.backgroundEpoch == epoch else {
                    Self.endBackgroundTask(in: taskIdBox)
                    return
                }
                self.startPauseCleanupIfNeeded(epoch: epoch, taskIdBox: taskIdBox)
            }
            return
        }
        activePauseCleanup = Task { @MainActor [weak self] in
            defer {
                Self.endBackgroundTask(in: taskIdBox)
                if let self {
                    if self.currentBackgroundTaskBox === taskIdBox {
                        self.currentBackgroundTaskBox = nil
                    }
                    self.activePauseCleanup = nil
                    self.onBackgroundCleanupEnded?()
                }
            }
            guard let self, self.backgroundEpoch == epoch, !self.pairingState.isPairing, self.directPairingHostId == nil else { return }
            if await self.multiRelay.pause() {
                // Wait for ThreadStore to apply every drained update (e.g. threadDeleted) and
                // finish writing updated sidebars to disk before ending the iOS background task.
                await self.multiRelay.waitUntilUpdatesProcessed()
                await self.store.saveSidebarsAndWait()
                // What the drain brought is told of now: nothing runs once the task ends.
                await self.beforeBackgroundSuspend?()
                let keeping = self.multiRelay.activePairingEndpoints()
                for (hostId, session) in self.sessions {
                    if let ep = self.pairing(for: hostId)?.iroh?.endpointId, !keeping.contains(ep) {
                        session.irohPath.value = nil
                    }
                }
                self.irohEndpoints.releaseAll(keeping: keeping)
            }
        }
    }

    /// Cancels any pending background grace timer and invalidates stale expiration callbacks,
    /// returning any already-started `activePauseCleanup` task so callers can await its completion
    /// before resuming connections.
    @discardableResult
    private func cancelPendingPauseAndReturnActiveCleanup() -> Task<Void, Never>? {
        backgroundEpoch += 1
        pauseTask?.cancel()
        pauseTask = nil
        let cleanup = activePauseCleanup
        if cleanup == nil, let box = currentBackgroundTaskBox {
            currentBackgroundTaskBox = nil
            Self.endBackgroundTask(in: box)
        }
        return cleanup
    }

    private static func endBackgroundTask(in box: Shared<UIBackgroundTaskIdentifier>) {
        let id = box.exchange(.invalid)
        guard id != .invalid else { return }
        UIApplication.shared.endBackgroundTask(id)
    }

    func foregrounded() {
        isBackgrounded = false
        let pendingCleanup = cancelPendingPauseAndReturnActiveCleanup()
        let resumeEpoch = backgroundEpoch
        tellForgottenRiverPilots()
        rebuildSessionsIfNeeded()
        if pendingCleanup == nil {
            irohEndpoints.networkChange()
        }
        guard connects else { return }
        for session in sessions.values { session.suspended = false }
        Task { [weak self] in
            await pendingCleanup?.value
            guard let self, self.backgroundEpoch == resumeEpoch else { return }
            if pendingCleanup != nil { self.irohEndpoints.networkChange() }
            await self.multiRelay.resume()
            guard self.backgroundEpoch == resumeEpoch else { return }
            if self.store.connection == .open {
                self.store.resync()
            }
            self.scheduleAutoDirectPair()
        }
    }

    /// Shows a thread in the tab the user is on, in place of whatever that
    /// tab had pushed: a notification or a link opens it where they are.
    func open(host: String, thread: String) {
        paths[selectedTab] = [.thread(ThreadKey(host: host, thread: thread))]
        closeAddComputer()
    }

    /// Single entry point for pairing a specific unpaired host (e.g. from an unpaired thread).
    /// Opens the Add a computer flow today while carrying the owning host's ID and display name
    /// for future desktop-assisted pairing.
    func pairHost(hostId: String, hostName: String? = nil) {
        let clean = hostName.map(AnyPairingLink.sanitizedPromptName).flatMap { $0.isEmpty ? nil : $0 }
        pairingTarget = PairingTarget(hostId: hostId, hostName: clean)
        showingSettings = false
        showingAddComputer = true
    }

    func closeAddComputer() {
        showingAddComputer = false
        pairingTarget = nil
    }

    func newThreadDraft(id: UUID, warp: Warp? = nil, host: String? = nil) -> NewThreadDraftState {
        if let existing = newThreadDrafts[id] {
            return existing
        }
        let created = NewThreadDraftState(
            draftID: id,
            session: store.newThreadComposer(),
            warp: warp,
            host: host)
        newThreadDrafts[id] = created
        return created
    }

    private func pruneAbandonedNewThreadDrafts() {
        guard !newThreadDrafts.isEmpty else { return }
        var liveIDs = Set<UUID>()
        for stack in paths.values {
            for route in stack {
                if case .newThread(let draft) = route {
                    liveIDs.insert(draft.draftID)
                }
            }
        }
        if composing, let sheetID = activeSheetDraftID {
            liveIDs.insert(sheetID)
        }
        for (id, draftState) in newThreadDrafts where !liveIDs.contains(id) && !draftState.starting {
            draftState.startingTask?.cancel()
            newThreadDrafts.removeValue(forKey: id)
        }
    }

    /// Opens an immediate New Thread chat window (`Route.newThread`), pre-scoped to `warp` and its
    /// computer when tapped from a warp's `+` button, or globally when tapped from the dock `+`.
    func compose(in warp: Warp? = nil, on host: String? = nil) {
        composingWarp = warp
        composingHost = host
        let id = UUID()
        _ = newThreadDraft(id: id, warp: warp, host: host)
        let draft = DraftThreadRoute(draftID: id, warp: warp, host: host)
        paths[selectedTab] = [.newThread(draft)]
    }

    /// Seamlessly promotes an open `Route.newThread` window in place into its live `Route.thread(key)`
    /// once the computer confirms creation, without hijacking navigation if the user already left.
    func promoteDraftThread(_ draftID: UUID, to key: ThreadKey) {
        newThreadDrafts.removeValue(forKey: draftID)
        var promoted = false
        for tab in Array(paths.keys) {
            guard var stack = paths[tab] else { continue }
            for idx in stack.indices {
                if case .newThread(let draft) = stack[idx], draft.draftID == draftID {
                    stack[idx] = .thread(key)
                    promoted = true
                }
            }
            if promoted {
                var tx = Transaction()
                tx.disablesAnimations = true
                withTransaction(tx) {
                    paths[tab] = stack
                }
                return
            }
        }
    }

    func push(_ route: Route) {
        paths[selectedTab, default: []].append(route)
    }

    func path(_ tab: AppTab) -> [Route] {
        paths[tab] ?? []
    }

    /// The thread the user is looking at, if any: the page on top of the current tab.
    var threadOnScreen: ThreadKey? {
        if case .thread(let key)? = path(selectedTab).last { return key }
        return nil
    }

    /// The Chief of Staff pinned atop Threads: on the Mac the app shows, if it has one.
    var chief: ThreadKey? {
        let preferred = isUnifiedSidebar ? preferredComputer : (selectedHost?.id ?? orderingHost)
        return Fleet.chief(hosts: store.hosts, preferring: preferred)
    }

    // MARK: - Pairing

    /// A link the system opened the app with: `river-pilot://pair?…`. Any app or
    /// web page can open one, so it pairs only once the user confirms it.
    func handle(url: URL) {
        guard offeredLink == nil else { return }
        do {
            offeredLink = try core.parseLink(url.absoluteString)
        } catch {
            pairingState = .failed(error.localizedDescription)
        }
    }

    /// The user confirmed `link`, the one the alert showed, while it is
    /// still the link offered.
    func acceptOfferedLink(_ link: AnyPairingLink) {
        guard offeredLink == link else { return }
        offeredLink = nil
        pair(link: link)
    }

    /// Pairs with an additional (or re-paired) River Pilot computer without interrupting any
    /// computers already connected.
    func pair(link text: String) {
        do {
            pair(link: try core.parseLink(text))
        } catch {
            pairingState = .failed(error.localizedDescription)
        }
    }

    private struct DirectPairReply: Decodable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
        let link: String
        let host: String
        var description: String { "DirectPairReply(host: \(host), link: <redacted>)" }
        var debugDescription: String { description }
        var customMirror: Mirror { Mirror(self, children: ["host": host, "link": "<redacted>"], displayStyle: .struct) }
    }

    private func optOutAutoDirectPair(_ hostId: String) {
        if directPairOptOut.insert(hostId).inserted {
            defaults.set(directPairOptOut.sorted(), forKey: Self.directPairOptOutKey)
        }
    }

    private func clearAutoDirectPairOptOut(_ hostId: String) {
        if directPairOptOut.remove(hostId) != nil {
            defaults.set(directPairOptOut.sorted(), forKey: Self.directPairOptOutKey)
        }
    }

    private func hasPendingRemoval(_ hostId: String) -> Bool {
        guard let marks = try? removals.load() else { return true }
        return marks.contains { $0.pairing.hostId == hostId }
    }

    private func canAutoDirectPair(_ host: HostState) -> Bool {
        autoDirectPair
            && !isDirectlyPaired(host.id)
            && store.hasCurrentSnapshot(host.id)
            && host.snapshot?.capabilities?.directPair == true
            && host.snapshot?.capabilities?.directPairRecoverable == true
            && !directPairOptOut.contains(host.id)
            && !autoDirectPairAttempted.contains(host.id)
            && multiRelay.proxyHub(for: host.id) != nil
            && !hasPendingRemoval(host.id)
    }

    private func scheduleAutoDirectPair() {
        guard autoDirectPair, !isBackgrounded, activePauseCleanup == nil,
            directPairingHostId == nil, !pairingState.isPairing
        else { return }
        guard let next = store.hosts.filter(canAutoDirectPair).min(by: { $0.id < $1.id }) else { return }
        connectDirectly(hostId: next.id, automatic: true)
    }

    private func cancelDirectPair(requeueAuto: Bool = false) {
        guard let cancelled = directPairingHostId else { return }
        let wasAuto = directPairIsAutomatic
        let previousEndpoint = pendingPairingEndpoint
        pendingPairingEndpoint = nil
        multiRelay.setPairingAttemptEndpoint(nil)
        endPairingAttempt()
        attempt += 1
        directPairingHostId = nil
        directPairIsAutomatic = false
        directPairHubId = nil
        if requeueAuto, wasAuto { autoDirectPairAttempted.remove(cancelled) }
        finishPairingEndpoint(previousEndpoint)
    }

    /// Requests a key-bound `v=2` pairing link for proxied `hostId` from its hub and feeds it
    /// into the existing Iroh pairing flow (single attempt, no retries or backoff).
    func connectDirectly(hostId: String, automatic: Bool = false) {
        guard !isDirectlyPaired(hostId), !pairingState.isPairing,
            store.host(hostId)?.snapshot?.capabilities?.directPair == true
        else { return }
        if let active = directPairingHostId {
            if automatic || !directPairIsAutomatic { return }
            if active == hostId {
                directPairIsAutomatic = false
                directPairErrors[hostId] = nil
                return
            }
            cancelDirectPair(requeueAuto: true)
        }
        if !automatic, pauseTask != nil { _ = cancelPendingPauseAndReturnActiveCleanup() }
        let pendingCleanup = activePauseCleanup
        if automatic, pendingCleanup != nil { return }
        endPairingAttempt()
        if !automatic { directPairErrors[hostId] = nil }
        autoDirectPairAttempted.insert(hostId)
        directPairingHostId = hostId
        directPairIsAutomatic = automatic
        directPairHubId = multiRelay.proxyHub(for: hostId)
        attempt += 1
        let attempt = self.attempt
        startDirectPairTimeout(hostId: hostId, attempt: attempt)
        let relay = multiRelay
        let hubBox = Shared<String?>(directPairHubId)
        pairingTask = Task { @MainActor [weak self] in
            do {
                if let pendingCleanup {
                    await pendingCleanup.value
                    guard !Task.isCancelled, let self, self.attempt == attempt else { return }
                }
                let raw = try await relay.requestDirectPair(
                    host: hostId, waitForRoute: pendingCleanup != nil,
                    onHub: { hubBox.value = $0 })
                guard !Task.isCancelled, let self, self.attempt == attempt else { return }
                guard let resolvedHub = hubBox.value ?? self.directPairHubId, self.isDirectlyPaired(resolvedHub) else {
                    self.failPairing("Lost connection to the paired computer.", attempt: attempt, expectedHostId: hostId)
                    return
                }
                self.directPairHubId = resolvedHub
                guard let reply = try? raw.decode(DirectPairReply.self), reply.host == hostId else {
                    self.failPairing("This computer returned an invalid pairing offer.", attempt: attempt, expectedHostId: hostId)
                    return
                }
                guard let parsed = try? self.core.parseLink(reply.link), case .v2(let v2) = parsed,
                    parsed.host == hostId, !self.pairings.contains(where: { $0.iroh?.endpointId == v2.daemon.endpointId })
                else {
                    self.failPairing("The pairing link did not match this computer.", attempt: attempt, expectedHostId: hostId)
                    return
                }
                self.pairingTask = nil
                self.pair(link: parsed, expectedHostId: hostId)
            } catch is CancellationError {
                return
            } catch {
                self?.failPairing(ThreadStore.hostFailureReason(error), attempt: attempt, expectedHostId: hostId)
            }
        }
    }

    private func startDirectPairTimeout(hostId: String, attempt: Int) {
        directPairTimeout?.cancel()
        let (sleep, limit) = (self.sleep, pairingTiming.connectTimeout)
        directPairTimeout = Task { @MainActor [weak self] in
            do { try await sleep(limit) } catch { return }
            self?.failPairing("Connecting directly timed out.", attempt: attempt, expectedHostId: hostId)
        }
    }

    private func failPairing(_ message: String, attempt: Int, expectedHostId: String?, refusalCode: Int? = nil) {
        guard attempt == self.attempt else { return }
        if expectedHostId != nil { self.attempt += 1 }
        let previousEndpoint = pendingPairingEndpoint
        pendingPairingEndpoint = nil
        multiRelay.setPairingAttemptEndpoint(nil)
        endPairingAttempt()
        finishPairingEndpoint(previousEndpoint)
        if let expectedHostId {
            let wasAuto = directPairingHostId == expectedHostId && directPairIsAutomatic
            if directPairingHostId == expectedHostId {
                directPairingHostId = nil
                directPairIsAutomatic = false
                directPairHubId = nil
            }
            if refusalCode == Direct.closeNotPaired { optOutAutoDirectPair(expectedHostId) }
            if !wasAuto { directPairErrors[expectedHostId] = message }
        } else {
            pairingState = .failed(message)
        }
        scheduleAutoDirectPair()
    }

    private func pair(link: AnyPairingLink, expectedHostId: String? = nil) {
        if (expectedHostId == nil || !directPairIsAutomatic), pauseTask != nil {
            _ = cancelPendingPauseAndReturnActiveCleanup()
        }
        endPairingAttempt()
        if expectedHostId == nil {
            if let superseded = directPairingHostId {
                let wasAuto = directPairIsAutomatic
                directPairingHostId = nil
                directPairIsAutomatic = false
                directPairHubId = nil
                if wasAuto {
                    autoDirectPairAttempted.remove(superseded)
                } else {
                    directPairErrors[superseded] = "Direct connection cancelled."
                }
            }
            notice = nil
        }
        let previousEndpoint = pendingPairingEndpoint
        let nextEndpoint: String? =
            switch link {
            case .v1: nil
            case .v2(let v2): v2.daemon.endpointId
            }
        pendingPairingEndpoint = nextEndpoint
        multiRelay.setPairingAttemptEndpoint(nextEndpoint)
        if let previousEndpoint, previousEndpoint != nextEndpoint {
            finishPairingEndpoint(previousEndpoint)
        }

        attempt += 1
        let attempt = self.attempt
        let name = link.displayName
        let key: any DeviceKey
        do {
            key = try keys.loadOrCreate()
        } catch {
            failPairing(error.localizedDescription, attempt: attempt, expectedHostId: expectedHostId)
            return
        }
        switch link {
        case .v1(let link):
            let superseded = supersedeRemovals(hostId: link.host, endpointId: nil, pin: link.pin)
            pairOverWss(link, name: name, key: key, attempt: attempt, after: superseded)
        case .v2(let link):
            let superseded = supersedeRemovals(hostId: link.host, endpointId: link.daemon.endpointId, pin: nil)
            pairOverIroh(link, name: name, key: key, attempt: attempt, after: superseded, expectedHostId: expectedHostId)
        }
    }

    /// The name the computer's list shows for this phone until renamed there.
    private var claimName: String { DeviceDescription.claimName(model: device.model) }

    private func pairOverWss(
        _ link: PairingLink, name: String, key: any DeviceKey, attempt: Int, after superseded: [Task<Void, Never>]
    ) {
        pairingState = .pairing(name: name)
        let claim = PairingClaim(code: link.code, name: claimName)
        let transport = transport(.certificate(pin: link.pin))
        let (timing, sleep) = (pairingTiming, sleep)
        pairingTask = Task { [weak self] in
            for removal in superseded { await removal.value }
            var failures = 0
            var claim: PairingClaim? = claim
            var codeRefused: DirectRefusal?
            while !Task.isCancelled {
                do {
                    let welcome = try await Self.spend(
                        claim, on: link, key: key, transport: transport, within: timing.connectTimeout, sleep: sleep)
                    self?.paired(welcome, link: link, attempt: attempt)
                    return
                } catch is CancellationError {
                    return
                } catch let refusal as DirectRefusal {
                    if claim != nil, failures > 0, refusal.code == Direct.closeCodeRefused {
                        claim = nil
                        codeRefused = refusal
                        continue
                    }
                    let shown = refusal.code == Direct.closeNotPaired ? codeRefused ?? refusal : refusal
                    self?.pairingRefused(shown, name: name, attempt: attempt)
                    return
                } catch {
                    guard self?.pairingOffline(error, name: name, attempt: attempt) == true else { return }
                    failures += 1
                    let exponent = min(failures - 1, 10)
                    do {
                        try await sleep(min(timing.maxBackoff, timing.firstBackoff * (1 << exponent)))
                    } catch {
                        return
                    }
                }
            }
        }
    }

    private func pairOverIroh(
        _ link: IrohPairingLink, name: String, key: any DeviceKey, attempt: Int, after superseded: [Task<Void, Never>],
        expectedHostId: String? = nil
    ) {
        let secret = core.newTransportSecret()
        let client: any IrohClient
        do {
            client = try core.makeClient(secret, key, device)
        } catch {
            failPairing(error.localizedDescription, attempt: attempt, expectedHostId: expectedHostId)
            return
        }
        pairingClient = client
        irohEndpoints.setPairingClient(client)
        if let expectedHostId { startDirectPairTimeout(hostId: expectedHostId, attempt: attempt) }
        else { pairingState = .pairing(name: name) }
        let claim = IrohClaim(code: link.code, name: claimName)
        let (timing, sleep) = (pairingTiming, sleep)
        pairingTask = Task { [weak self] in
            for removal in superseded { await removal.value }
            var failures = 0
            var claim: IrohClaim? = claim
            var codeRefused: DirectRefusal?
            while !Task.isCancelled {
                let dial = client.connect(link.daemon, claim: claim)
                do {
                    while true {
                        let event = try await withTaskCancellationHandler {
                            try await dial.next()
                        } onCancel: {
                            dial.cancel()
                        }
                        switch event {
                        case .awaitingApproval(let digits):
                            if let expectedHostId {
                                dial.cancel()
                                self?.failPairing("This computer requires pairing with a QR code in Settings → Phones.", attempt: attempt, expectedHostId: expectedHostId)
                                return
                            }
                            guard self?.awaitingApproval(digits, name: name, attempt: attempt) == true else {
                                dial.cancel()
                                return
                            }
                        case .welcomed(let session, let welcome):
                            // The slot dials again with the key alone, as after a `wss://` pairing.
                            session.shutdown()
                            if let self { self.paired(welcome, link: link, secret: secret, client: client, attempt: attempt, expectedHostId: expectedHostId) }
                            else { client.shutdown() }
                            return
                        }
                    }
                } catch {
                    switch PhoneCoreError.lifted(error) {
                    case is CancellationError:
                        return
                    case let refusal as DirectRefusal:
                        if expectedHostId == nil, claim != nil, failures > 0, refusal.code == Direct.closeCodeRefused {
                            claim = nil
                            codeRefused = refusal
                            continue
                        }
                        let shown = refusal.code == Direct.closeNotPaired ? codeRefused ?? refusal : refusal
                        self?.pairingRefused(shown, name: name, attempt: attempt, expectedHostId: expectedHostId)
                        return
                    case let other:
                        if let expectedHostId {
                            let reason = (other as? RelayError)?.errorDescription ?? other.localizedDescription
                            self?.failPairing(reason, attempt: attempt, expectedHostId: expectedHostId)
                            return
                        }
                        guard self?.pairingOffline(other, name: name, attempt: attempt) == true else { return }
                        failures += 1
                        let exponent = min(failures - 1, 10)
                        do {
                            try await sleep(min(timing.maxBackoff, timing.firstBackoff * (1 << exponent)))
                        } catch {
                            return
                        }
                    }
                }
            }
        }
    }

    private func awaitingApproval(_ digits: String, name: String, attempt: Int) -> Bool {
        guard attempt == self.attempt, pairingState.isPairing else { return false }
        pairingState = .awaitingApproval(name: name, digits: digits)
        return true
    }

    private func endPairingAttempt() {
        directPairTimeout?.cancel(); directPairTimeout = nil
        pairingTask?.cancel()
        pairingTask = nil
        pairingClient?.shutdown()
        pairingClient = nil
        irohEndpoints.setPairingClient(nil)
    }

    private nonisolated static func spend(
        _ claim: PairingClaim?, on link: PairingLink, key: any DeviceKey, transport: any WebSocketOpener,
        within limit: Duration, sleep: @escaping @Sendable (Duration) async throws -> Void
    ) async throws -> DirectHandshake.Welcome {
        try await withThrowingTaskGroup(of: DirectHandshake.Welcome.self) { group in
            group.addTask {
                let connection: any WebSocketConnection
                do {
                    connection = try await transport.open(URLRequest(url: link.url))
                } catch RelayError.certificateRejected {
                    throw DirectRefusal(
                        code: Direct.certificateChanged,
                        reason: "That River Pilot’s certificate doesn’t match the code. Make a new code and try again.")
                }
                defer { connection.close() }
                return try await DirectHandshake.run(on: connection, key: key, pin: link.pin, claim: claim)
            }
            group.addTask {
                try await sleep(limit)
                throw RelayError.connectTimedOut(seconds: Int(limit.components.seconds))
            }
            defer { group.cancelAll() }
            return try await group.next()!
        }
    }

    /// Stops pairing from a link without disturbing already-paired computers.
    func cancelPairing() {
        let wasAuto = directPairIsAutomatic
        let previousEndpoint = pendingPairingEndpoint
        pendingPairingEndpoint = nil
        multiRelay.setPairingAttemptEndpoint(nil)
        endPairingAttempt()
        attempt += 1
        if wasAuto, let hostId = directPairingHostId {
            autoDirectPairAttempted.remove(hostId)
        }
        directPairingHostId = nil
        directPairIsAutomatic = false
        directPairHubId = nil
        pairingState = .idle
        finishPairingEndpoint(previousEndpoint)
        if !wasAuto { scheduleAutoDirectPair() }
    }

    /// Clears a pairing attempt's failure once the user has read it.
    func dismissPairingFailure() {
        if case .failed = pairingState { pairingState = .idle }
    }

    private func pairingRefused(_ refusal: DirectRefusal, name: String, attempt: Int, expectedHostId: String? = nil) {
        let message = refusal.code == Direct.closeDenied && refusal.reason == Direct.Reason.denied
            ? "Refused on \(name)."
            : refusal.errorDescription ?? "\(name) refused the code."
        failPairing(message, attempt: attempt, expectedHostId: expectedHostId, refusalCode: refusal.code)
    }

    private func pairingOffline(_ error: any Error, name: String, attempt: Int) -> Bool {
        guard attempt == self.attempt, pairingState.isPairing else { return false }
        let reason = (error as? RelayError)?.errorDescription ?? error.localizedDescription
        pairingState = .pairing(name: name, offline: reason)
        return true
    }

    /// A `v=1` (`wss://`) pairing succeeded: adds or replaces that computer's slot without
    /// disrupting any other paired computer.
    private func paired(_ welcome: DirectHandshake.Welcome, link: PairingLink, attempt: Int) {
        guard attempt == self.attempt else { return }
        let previousPending = pendingPairingEndpoint
        pendingPairingEndpoint = nil
        multiRelay.setPairingAttemptEndpoint(nil)
        pairingTask = nil

        let paired = DirectPairing(
            url: link.url, pin: link.pin, hostId: welcome.host.id, hostName: welcome.host.name, device: welcome.device)
        _ = supersedeRemovals(hostId: paired.hostId, endpointId: nil, pin: link.pin)
        promotePairedComputer(paired, adoptedClient: nil, secret: nil, previousPendingEndpoint: previousPending)
    }

    /// A `v=2` (Iroh) pairing succeeded: saves its per-endpoint transport key, adopts its
    /// `IrohClient`, and adds or replaces that computer's slot without disrupting other computers.
    private func paired(
        _ welcome: IrohWelcome, link: IrohPairingLink, secret: Data, client: any IrohClient, attempt: Int,
        expectedHostId: String? = nil
    ) {
        guard attempt == self.attempt else {
            client.shutdown()
            return
        }
        if let expectedHostId, welcome.hostId != expectedHostId {
            client.shutdown()
            failPairing("The computer that answered did not match this computer.", attempt: attempt, expectedHostId: expectedHostId)
            return
        }
        directPairTimeout?.cancel(); directPairTimeout = nil
        let wasAuto = expectedHostId != nil && directPairingHostId == expectedHostId && directPairIsAutomatic
        if let expectedHostId, directPairingHostId == expectedHostId {
            directPairingHostId = nil
            directPairIsAutomatic = false
            directPairHubId = nil
        }
        let previousPending = pendingPairingEndpoint
        pendingPairingEndpoint = nil
        multiRelay.setPairingAttemptEndpoint(nil)
        pairingTask = nil
        pairingClient = nil
        irohEndpoints.setPairingClient(nil)

        var paired = DirectPairing(
            iroh: IrohDaemonAddress(
                endpointId: link.daemon.endpointId, relays: welcome.relays, lookup: welcome.lookup, addrs: welcome.addrs
            ).sanitized,
            wss: welcome.wss.flatMap { $0.isPinnedWss ? $0 : nil }, hostId: welcome.hostId, hostName: welcome.hostName,
            device: welcome.device)
        paired.fallback = welcome.fallback.flatMap { $0.isPinnedWss ? $0 : nil }
        _ = supersedeRemovals(hostId: paired.hostId, endpointId: link.daemon.endpointId, pin: welcome.wss?.pin)
        promotePairedComputer(
            paired, adoptedClient: client, secret: secret,
            previousPendingEndpoint: previousPending, isDirectUpgrade: expectedHostId != nil,
            isAutomaticUpgrade: wasAuto)
    }

    /// Shared non-disruptive promotion for both `v=1` and `v=2` pairings:
    /// synchronously reserves the new slot token & endpoint ownership before persisting and
    /// launching async replacement-slot drain so late callbacks or concurrent Cancel can never
    /// delete the replacement pairing, endpoint, or transport key.
    private func promotePairedComputer(
        _ paired: DirectPairing,
        adoptedClient: (any IrohClient)?,
        secret: Data?,
        previousPendingEndpoint: String?,
        isDirectUpgrade: Bool = false,
        isAutomaticUpgrade: Bool = false
    ) {
        let welcomedEndpoint = paired.iroh?.endpointId
        let token = multiRelay.reserveSlotToken(for: paired.hostId, endpointId: welcomedEndpoint)
        if let welcomedEndpoint {
            deferredForgottenEndpoints.remove(welcomedEndpoint)
        }

        if let secret, let welcomedEndpoint {
            do {
                try transportKeys.save(secret, endpointId: welcomedEndpoint)
            } catch {
                startupError = "Paired with \(paired.hostName), but could not save its connection key: \(error.localizedDescription)"
            }
        }

        let previousCount = pairings.count
        let previousOnly = previousCount == 1 ? pairings[0].hostId : nil
        let replacedPairing = pairing(for: paired.hostId)
        let oldEndpointClient: (any IrohClient)?
        if let adoptedClient, let welcomedEndpoint {
            oldEndpointClient = irohEndpoints.adopt(adoptedClient, for: welcomedEndpoint)
        } else {
            oldEndpointClient = nil
        }

        if let index = pairings.firstIndex(where: { $0.hostId == paired.hostId }) {
            pairings[index] = paired
        } else {
            pairings.append(paired)
        }
        do {
            try pairingsStore.saveAll(pairings)
        } catch {
            startupError = "Paired with \(paired.hostName), but could not save it: \(error.localizedDescription)"
        }
        syncLegacyTransportKey()

        sessions[paired.hostId]?.cancelMove()
        failedSessionHostIds.remove(paired.hostId)

        let connector: PairedConnector
        do {
            let (session, builtConnector) = try Self.buildSession(
                token: token, pairing: paired, keys: keys,
                irohEndpoints: irohEndpoints, transport: transport, box: selfBox)
            sessions[paired.hostId] = session
            connector = builtConnector
        } catch {
            startupError = error.localizedDescription
            failedSessionHostIds.insert(paired.hostId)
            oldEndpointClient?.shutdown()
            multiRelay.abandonReservation(for: paired.hostId, token: token)
            Task { await multiRelay.removePairing(hostId: paired.hostId, expectedToken: token) }
            if let ep = welcomedEndpoint { flushDeferredTransportKeyIfUnused(ep) }
            if !isDirectUpgrade {
                pairingCompletions += 1
                pairingState = .idle
                notice = nil
            }
            if !isAutomaticUpgrade { clearAutoDirectPairOptOut(paired.hostId) }
            scheduleAutoDirectPair()
            return
        }

        if !isDirectUpgrade {
            pairingCompletions += 1
            pairingState = .idle
            notice = nil
        }
        usage.track(.computerPaired(automatic: isAutomaticUpgrade))
        directPairErrors.removeValue(forKey: paired.hostId)
        if !isAutomaticUpgrade { clearAutoDirectPairOptOut(paired.hostId) }
        let upgradingKnownHost = isDirectUpgrade || store.host(paired.hostId) != nil
        let keepExplicitFilter = !isUnifiedSidebar && (
            orderingHost == paired.hostId
                || ((previousCount > 1 || (upgradingKnownHost && orderingHost != previousOnly))
                    && (isDirectlyPaired(orderingHost) || store.host(orderingHost) != nil))
        )
        if replacedPairing == nil, pairings.count > 1 {
            if !keepExplicitFilter {
                orderingHost = ThreadGrouping.allHosts
                defaults.set(ThreadGrouping.allHosts, forKey: Self.orderingHostKey)
            }
        } else if !isUnifiedSidebar || pairings.count == 1 {
            orderingHost = paired.hostId
            defaults.set(paired.hostId, forKey: Self.orderingHostKey)
        }
        store.unsuppressHost(paired.hostId, generation: nil)

        if let previousPendingEndpoint, previousPendingEndpoint != welcomedEndpoint {
            finishPairingEndpoint(previousPendingEndpoint)
        }

        let replacedEndpointId = replacedPairing?.iroh?.endpointId
        let shouldCleanReplacedEndpoint = replacedEndpointId != nil && replacedEndpointId != welcomedEndpoint
        let box = selfBox
        Task {
            _ = await multiRelay.promoteSlot(
                token: token,
                hostId: paired.hostId,
                endpointId: welcomedEndpoint,
                connector: connector,
                onReplacedClosed: {
                    oldEndpointClient?.shutdown()
                    if shouldCleanReplacedEndpoint, let ep = replacedEndpointId {
                        Task { @MainActor in
                            box.model?.forgetOrDeferTransportKey(ep)
                        }
                    }
                })
            await MainActor.run {
                guard let model = box.model else { return }
                if let ep = welcomedEndpoint { model.flushDeferredTransportKeyIfUnused(ep) }
                if shouldCleanReplacedEndpoint, let ep = replacedEndpointId {
                    model.flushDeferredTransportKeyIfUnused(ep)
                }
            }
        }
        scheduleAutoDirectPair()
    }

    /// Rebuilds sessions for any saved pairings that could not be created at launch (e.g. Keychain
    /// locked before first unlock).
    private func rebuildSessionsIfNeeded() {
        guard !failedSessionHostIds.isEmpty else { return }
        Self.migrateLegacyTransportKeyIfNeeded(for: pairings, transportKeys: transportKeys)
        var remainingFailures: Set<String> = []
        for hostId in Array(failedSessionHostIds) {
            guard let current = pairing(for: hostId) else { continue }
            let token = multiRelay.reserveSlotToken(for: hostId, endpointId: current.iroh?.endpointId)
            do {
                let (session, connector) = try Self.buildSession(
                    token: token, pairing: current, keys: keys,
                    irohEndpoints: irohEndpoints, transport: transport, box: selfBox)
                sessions[hostId] = session
                let ep = current.iroh?.endpointId
                let box = selfBox
                Task {
                    _ = await multiRelay.promoteSlot(
                        token: token, hostId: hostId, endpointId: ep, connector: connector)
                    if let ep {
                        await MainActor.run { box.model?.flushDeferredTransportKeyIfUnused(ep) }
                    }
                }
            } catch {
                multiRelay.abandonReservation(for: hostId, token: token)
                if let ep = current.iroh?.endpointId { flushDeferredTransportKeyIfUnused(ep) }
                remainingFailures.insert(hostId)
            }
        }
        failedSessionHostIds = remainingFailures
        if remainingFailures.isEmpty { startupError = nil }
        syncLegacyTransportKey()
    }

    private static func migrateLegacyTransportKeyIfNeeded(
        for saved: [DirectPairing], transportKeys: any TransportKeyStore
    ) {
        guard saved.count == 1, let endpointId = saved[0].iroh?.endpointId else { return }
        if (try? transportKeys.load(endpointId: endpointId)) != nil { return }
        if let legacy = try? transportKeys.load() {
            try? transportKeys.save(legacy, endpointId: endpointId)
        }
    }

    private func releaseIrohEndpoint(for hostId: String, expectedToken: UInt64) {
        guard let session = sessions[hostId], session.token == expectedToken else { return }
        session.irohPath.value = nil
        connectionPaths[hostId] = nil
        if let ep = pairing(for: hostId)?.iroh?.endpointId, !endpointInUseByPairing(ep, excludingHostId: hostId) {
            irohEndpoints.release(endpointId: ep)
        }
    }

    private func releaseEndpointIfIdle(_ endpointId: String) {
        guard !endpointInUseByPairing(endpointId) else { return }
        for (hostId, session) in sessions where pairing(for: hostId)?.iroh?.endpointId == endpointId {
            session.irohPath.value = nil
        }
        irohEndpoints.release(endpointId: endpointId)
    }

    private func endpointInUseByPairing(_ endpointId: String, excludingHostId: String? = nil) -> Bool {
        if endpointId == pendingPairingEndpoint { return true }
        if excludingHostId == nil {
            if multiRelay.ownsEndpoint(endpointId) { return true }
        } else {
            if multiRelay.activePairingEndpoints().contains(endpointId) { return true }
            if pairings.contains(where: { $0.hostId != excludingHostId && $0.iroh?.endpointId == endpointId }) {
                return true
            }
        }
        return false
    }

    private func forgetOrDeferTransportKey(_ endpointId: String) {
        if endpointInUseByPairing(endpointId) {
            deferredForgottenEndpoints.insert(endpointId)
            return
        }
        if pairings.contains(where: { $0.iroh?.endpointId == endpointId }) { return }
        deferredForgottenEndpoints.remove(endpointId)
        onForgetTransportKey?(endpointId)
        try? irohEndpoints.forget(endpointId: endpointId)
        syncLegacyTransportKey()
    }

    private func finishPairingEndpoint(_ endpointId: String?) {
        guard let endpointId else { return }
        if deferredForgottenEndpoints.remove(endpointId) != nil {
            forgetOrDeferTransportKey(endpointId)
        }
    }

    /// Re-checks deferred transport-key deletion (or endpoint release) once a slot removal or
    /// promotion finishes releasing ownership of `endpointId`.
    private func flushDeferredTransportKeyIfUnused(_ endpointId: String) {
        if deferredForgottenEndpoints.contains(endpointId) {
            forgetOrDeferTransportKey(endpointId)
        } else if !endpointInUseByPairing(endpointId) {
            irohEndpoints.release(endpointId: endpointId)
        }
    }

    // MARK: - Refusals & forgetting

    private func refused(_ refusal: DirectRefusal, hostId: String, token: UInt64) {
        refusalsHandled += 1
        guard let session = sessions[hostId], session.token == token,
            multiRelay.currentSlotToken(for: hostId) == token,
            let current = pairing(for: hostId)
        else { return }
        switch refusal.code {
        case Direct.closeNotPaired where refusal.reason == Direct.Reason.reset:
            forgetLocally(hostId: hostId, expectedToken: token)
            notice = "River Pilot on \(current.hostName) reset its connection key. Pair again."
        case Direct.closeNotPaired:
            forgetLocally(hostId: hostId, expectedToken: token)
            notice = "\(current.hostName) removed this phone. Pair again to reconnect."
        case Direct.closeOff, Direct.certificateChanged:
            session.suspended = true
            Task { await multiRelay.markSuspended(hostId: hostId, expectedToken: token) }
        default:
            break
        }
    }

    /// Unpairs from the currently selected River Pilot computer (compatibility helper).
    func forget() async {
        guard let target = pairing else { return }
        await forget(hostId: target.hostId)
    }

    /// Unpairs from one paired River Pilot computer: asks it to forget this phone, then forgets
    /// it locally and prunes its cached host state. Other paired computers stay connected.
    func forget(hostId: String) async {
        guard let current = pairing(for: hostId) else { return }
        let slotToken = sessions[hostId]?.token
        let transportSecret = current.iroh.flatMap { try? transportKeys.load(endpointId: $0.endpointId) }
        let told: Bool
        do {
            _ = try await store.call(host: current.hostId, "unpair")
            told = true
        } catch {
            told = false
        }
        // A replacement pairing for the same hostId stays; a 4001 meanwhile already forgot it.
        guard let activePairing = pairing(for: hostId), activePairing.device == current.device else { return }
        if let slotToken, sessions[hostId]?.token != slotToken { return }
        if !told {
            let mark = PendingRemoval(pairing: current, transportSecret: transportSecret)
            var marks = (try? removals.load()) ?? []
            marks.removeAll { $0.names(hostId: current.hostId, endpointId: current.iroh?.endpointId, pin: current.pin) }
            marks.append(mark)
            do {
                try removals.save(marks)
            } catch {
                startupError = "\(current.hostName) could not be told this phone is gone: \(error.localizedDescription)"
            }
        }
        forgetLocally(hostId: hostId, expectedToken: slotToken)
    }

    /// Tells each River Pilot forgotten out of reach that this phone is gone: one
    /// dial with the key alone, then `unpair`, on each launch, coming to the
    /// front and network change.
    private func tellForgottenRiverPilots() {
        let marks: [PendingRemoval]
        do {
            marks = try removals.load()
        } catch {
            startupError = "Could not read the River Pilot instances this phone forgot: \(error.localizedDescription)"
            return
        }
        for mark in marks where removalAttempts[mark.pairing.hostId] == nil {
            let host = mark.pairing.hostId
            let refusal = Shared<DirectRefusal?>(nil)
            let refused: @Sendable (DirectRefusal) -> Void = { refusal.value = $0 }
            let connector: any RiverPilotConnector
            var endpoint: (any IrohClient)?
            do {
                let key = try keys.loadOrCreate()
                var irohPath: IrohConnector?
                if mark.pairing.movedToIroh, let iroh = mark.pairing.iroh {
                    let client = try core.makeClient(mark.transportSecret ?? core.newTransportSecret(), key, device)
                    endpoint = client
                    let (hostId, device) = (mark.pairing.hostId, mark.pairing.device)
                    irohPath = IrohConnector(
                        client: client, daemon: { iroh }, accepts: { $0.hostId == hostId && $0.device == device },
                        refused: refused)
                }
                let wss = try mark.pairing.olderPath.map {
                    try DirectOpener(
                        url: $0.url, transport: transport(.certificate(pin: $0.pin)), key: key, pin: $0.pin,
                        refused: refused)
                }
                guard irohPath != nil || wss != nil else {
                    dropRemovals { $0.pairing.hostId == host }
                    continue
                }
                let route: PairedConnector.Route = irohPath != nil ? .irohFirst : .wss
                let iroh = irohPath
                connector = PairedConnector(route: { route }, iroh: { iroh }, wss: wss)
            } catch {
                endpoint?.shutdown()
                continue
            }
            let client = endpoint
            removalAttempts[host] = Task { [weak self] in
                let told = await Unpairing.tell(host: host, through: connector, refusal: { refusal.value })
                client?.shutdown()
                self?.removalEnded(host: host, told: told)
            }
        }
    }

    private func removalEnded(host: String, told: Bool) {
        removalAttempts[host] = nil
        if told {
            dropRemovals { $0.pairing.hostId == host }
            if !isDirectlyPaired(host) { optOutAutoDirectPair(host) }
        }
    }

    private func supersedeRemovals(hostId: String, endpointId: String?, pin: Data?) -> [Task<Void, Never>] {
        var cancelled: [Task<Void, Never>] = []
        let marks = (try? removals.load()) ?? []
        for mark in marks where mark.names(hostId: hostId, endpointId: endpointId, pin: pin) {
            if let attempt = removalAttempts.removeValue(forKey: mark.pairing.hostId) {
                attempt.cancel()
                cancelled.append(attempt)
            }
        }
        dropRemovals { $0.names(hostId: hostId, endpointId: endpointId, pin: pin) }
        return cancelled
    }

    private func dropRemovals(where matches: (PendingRemoval) -> Bool) {
        do {
            let marks = try removals.load()
            let kept = marks.filter { !matches($0) }
            if kept.count != marks.count { try removals.save(kept) }
        } catch {
            startupError = "Could not update the River Pilot instances this phone forgot: \(error.localizedDescription)"
        }
    }

    /// Forgets one pairing and its per-endpoint transport key locally while leaving all other
    /// paired computers connected. The shared device key stays.
    private func forgetLocally(hostId: String, expectedToken: UInt64?) {
        guard let removed = pairing(for: hostId) else { return }
        if let expectedToken, let activeSession = sessions[hostId], activeSession.token != expectedToken { return }
        optOutAutoDirectPair(hostId)
        directPairErrors.removeValue(forKey: hostId)
        sessions.removeValue(forKey: hostId)?.cancelMove()
        failedSessionHostIds.remove(hostId)
        connectionPaths.removeValue(forKey: hostId)
        if let expectedToken {
            _ = multiRelay.clearSlotToken(for: hostId, expectedToken: expectedToken)
        }
        pairings.removeAll { $0.hostId == hostId }
        try? pairingsStore.saveAll(pairings)
        if hostId == directPairHubId || hostId == directPairingHostId || pairings.isEmpty {
            cancelDirectPair(requeueAuto: hostId != directPairingHostId)
        }
        if pairings.isEmpty {
            showingSettings = false
            closeAddComputer()
        }

        // Delete the per-endpoint transport key immediately if no remaining pairing, pending
        // pairing attempt, or in-flight promotion owns that endpoint; otherwise defer until it ends.
        seenHostIds.remove(hostId)
        let removedEndpoint = removed.iroh?.endpointId
        if let ep = removedEndpoint {
            if endpointInUseByPairing(ep, excludingHostId: hostId) {
                deferredForgottenEndpoints.insert(ep)
            } else {
                onForgetTransportKey?(ep)
                try? transportKeys.clear(endpointId: ep)
            }
        }
        syncLegacyTransportKey()

        let suppression = store.suppressHost(hostId)
        pruneRoutes(for: hostId)
        if orderingHost == hostId || (isUnifiedSidebar && pairings.count == 1) {
            let nextHost =
                pairings.count > 1 ? ThreadGrouping.allHosts
                : (store.hosts.first { $0.online && $0.id != hostId }?.id ?? pairings.first?.hostId ?? "")
            orderingHost = nextHost
            defaults.set(nextHost, forKey: Self.orderingHostKey)
        }

        let relay = multiRelay
        let box = selfBox
        Task {
            await relay.removePairing(hostId: hostId, expectedToken: expectedToken)
            await relay.waitUntilUpdatesProcessed()
            await MainActor.run {
                box.model?.store.unsuppressHost(hostId, generation: suppression)
                if let ep = removedEndpoint {
                    box.model?.flushDeferredTransportKeyIfUnused(ep)
                }
            }
        }
    }

    private func pruneRoutes(for hostId: String) {
        for tab in Array(paths.keys) {
            paths[tab] = (paths[tab] ?? []).filter { route in
                switch route {
                case .thread(let key): key.host != hostId
                case .newThread(let draft): draft.host != hostId
                case .docs(let host): host != hostId
                case .plan(let host, _): host != hostId
                case .brief(let host, _): host != hostId
                }
            }
        }
    }
}

/// Weak reference box allowing closures constructed during `AppModel.init` to reach `AppModel`
/// after all stored properties are initialized.
private final class WeakModelBox: @unchecked Sendable {
    @MainActor weak var model: AppModel?
}

/// A value read and written from any thread.
nonisolated final class Shared<Value: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var held: Value

    init(_ value: Value) {
        held = value
    }

    var value: Value {
        get { lock.withLock { held } }
        set { lock.withLock { held = newValue } }
    }

    /// Sets `next` and returns what was there, in one step.
    func exchange(_ next: Value) -> Value {
        lock.withLock {
            defer { held = next }
            return held
        }
    }
}
