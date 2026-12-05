import RiverPilotKit
import Foundation
import Network
import Observation
import UIKit

/// The one object the views share: the store, the route, the River Pilot this
/// phone is paired with, and the network plumbing that drives them.
@MainActor
@Observable
final class AppModel {
    private(set) var store: ThreadStore
    /// The PRs and History of the store's hosts; a new one with each store.
    private(set) var dashboard = DashboardStore()
    /// The River Pilot this phone connects to; `nil` until it pairs.
    private(set) var pairing: DirectPairing?
    /// Pairing from a link now, or how the last attempt ended.
    private(set) var pairingState = PairingState.idle
    /// Why this phone is no longer paired, for the pairing screen to say.
    private(set) var notice: String?
    /// A pairing link another app opened River Pilot with, waiting for the user to
    /// confirm it: a web page could open one that names someone else's River Pilot.
    var offeredLink: AnyPairingLink?
    /// The path the Iroh connection takes now, for Settings; `nil` on the
    /// `wss://` path or with no connection.
    private(set) var connectionPath: IrohPath?
    var selectedTab = AppTab.threads
    /// Each tab's stack of pushed pages; a tab with none shows its root and the tab bar.
    var paths: [AppTab: [Route]] = [:]
    var composing = false
    var showingSettings = false
    var showingOffline = false
    var pendingReply: ThreadKey?
    var startupError: String?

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

    /// Whether the app has somewhere to connect: a paired River Pilot.
    var connects: Bool { pairing != nil }


    private let keys: any DeviceKeyStore
    private let pairings: any DirectPairingStore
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
    /// How a pairing attempt waits; a test's own clock in tests.
    private let sleep: @Sendable (Duration) async throws -> Void
    private let caches: URL?
    private let outbox: Outbox
    /// The socket spending a pairing code, until its River Pilot welcomes it. The
    /// store keeps the River Pilot paired before meanwhile: only one store ever
    /// owns the outbox.
    private var pairingTask: Task<Void, Never>?
    /// The endpoint of a pairing over Iroh under way, with its new
    /// transport key; it becomes `client` once the River Pilot welcomes it.
    private var pairingClient: (any IrohClient)?
    private var attempt = 0
    /// The Iroh endpoint of the pairing, one per transport key.
    private var client: (any IrohClient)?
    /// The saved pairing's store could not be made (the Keychain or the
    /// Secure Enclave would not answer yet, say): it is made again at the
    /// next launch step, coming to the front or network change, never
    /// taken as a pairing that cannot work.
    private var storeNeedsRebuild = false
    /// What each Iroh dial of the current store asks for: the paired
    /// daemon, with the relays and lookup of its latest welcome.
    private let daemon = Shared<IrohDaemonAddress?>(nil)
    /// The endpoint the path monitor tells of network changes, from its own queue.
    private let networkListener = Shared<(any IrohClient)?>(nil)
    /// The endpoint of a pairing under way, told of them too.
    private let pairingListener = Shared<(any IrohClient)?>(nil)
    /// The current store's Iroh path, once it has an endpoint.
    private let irohPath = Shared<IrohConnector?>(nil)
    /// The current store's pinned `wss://` path, made again when the
    /// pairing's older path changes (`olderPathFor`).
    private let olderPathConnector = Shared<(any RiverPilotConnector)?>(nil)
    /// The details `olderPathConnector` was made for, and what it needs to
    /// be made again: the device key and the store's generation.
    private var olderPathFor: (details: WssDetails?, key: any DeviceKey, generation: Int)?
    /// Whether the current store dials Iroh first.
    private let irohFirst = Shared<Bool>(false)
    /// Set when a dial found no path over Iroh and fell back to `wss://`,
    /// until that path's welcome reads it.
    private let irohFailed = Shared<Bool>(false)
    /// The dial over Iroh beside a `wss://` session, until the session moves
    /// there or the dial ends; one at a time.
    private var moveTask: Task<Void, Never>?
    /// Which move `moveTask` is: one ended or cancelled meanwhile reports
    /// nothing.
    private var moveAttempt = 0
    /// Whether the latest `wss://` welcome offered the saved endpoint: a
    /// computer rolled back to a build before Iroh offers none, and the
    /// phone then stays on `wss://` until one does.
    private var offerLive = false
    /// Iroh failed this launch: a move that did not get through, or a dial
    /// that fell back. A `wss://` reconnect then does not try Iroh again; a
    /// network change does, and a rollback clears the mark.
    private var moveFailed = false
    /// Which store a refusal came from: one from a store already replaced
    /// changes nothing.
    private var generation = 0
    /// Phones were turned off on the River Pilot, or its certificate changed: the
    /// app reconnects when the user brings it back, not on network changes.
    private var suspended = false
    private let monitor = NWPathMonitor()
    private var lastPathStatus: NWPath.Status?
    private var lastPath: NWPath?
    private var started = false

    init(
        keys: any DeviceKeyStore = KeychainDeviceKeyStore(),
        pairings: any DirectPairingStore = KeychainDirectPairingStore(),
        transportKeys: any TransportKeyStore = KeychainTransportKeyStore(),
        removals: any PendingRemovalStore = KeychainPendingRemovalStore(),
        core: PhoneCore = .live,
        device: PhoneDeviceInfo = DeviceDescription.current(),
        transport: @escaping @Sendable (ServerTrust) -> any WebSocketOpener = { AppModel.opener(for: $0) },
        pairingTiming: RelayTiming = RelayTiming(),
        sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) }
    ) {
        self.keys = keys
        self.pairings = pairings
        self.transportKeys = transportKeys
        self.removals = removals
        self.core = core
        self.device = device
        self.transport = transport
        self.pairingTiming = pairingTiming
        self.sleep = sleep
        let folder = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("river-pilot-sync", isDirectory: true)
        var caches: URL? = folder
        var problems: [String] = []
        do {
            try Self.protect(folder)
        } catch {
            caches = nil
            problems.append(error.localizedDescription)
        }
        self.caches = caches
        outbox = Outbox(
            file: FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("river-pilot-outbox.json"))
        var saved: DirectPairing?
        do {
            saved = try pairings.load()
        } catch {
            problems.append("Could not read this phone’s pairing: \(error.localizedDescription)")
        }
        pairing = saved
        // A placeholder until a store has somewhere to connect; it is never started.
        store = ThreadStore(relay: Self.unpairedClient, cacheDirectory: caches, outbox: outbox)
        do {
            if let saved {
                store = try makeStore(for: saved)
            }
        } catch {
            problems.append(error.localizedDescription)
            storeNeedsRebuild = saved != nil
        }
        startupError = problems.isEmpty ? nil : problems.joined(separator: "\n")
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

    /// Creates the folder of the hosts' cache files, in no backup, with
    /// the protection every file made in it gets: readable once the phone
    /// has been unlocked since it started.
    private static func protect(_ caches: URL) throws {
        let protection: [FileAttributeKey: Any] = [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication]
        try FileManager.default.createDirectory(at: caches, withIntermediateDirectories: true, attributes: protection)
        try FileManager.default.setAttributes(protection, ofItemAtPath: caches.path)
    }

    private static let unpairedClient = RelayClient(connector: Unpaired())

    /// A store connected to the River Pilot `pairing` names, admitted with this
    /// phone's key alone: over Iroh for a pairing made there, else straight
    /// over `wss://`.
    private func makeStore(for pairing: DirectPairing, handover: ThreadStore.OutboxHandover? = nil) throws -> ThreadStore {
        let key = try keys.loadOrCreate()
        let generation = self.generation
        guard pairing.iroh != nil || pairing.olderPath != nil else {
            throw PhoneCoreError.invalidInput("This phone’s pairing names no way to reach its River Pilot. Pair again.")
        }
        daemon.value = pairing.iroh
        irohFirst.value = pairing.movedToIroh
        irohFailed.value = false
        offerLive = false
        moveFailed = false
        irohPath.value = nil
        if pairing.movedToIroh { _ = try irohConnector(key: key, for: pairing) }
        let failed = irohFailed
        olderPathFor = nil
        try makeOlderPath(pairing.olderPath, key: key, generation: generation)
        let (route, iroh, older) = (irohFirst, irohPath, olderPathConnector)
        let connector = PairedConnector(
            route: { route.value ? .irohFirst : .wss }, iroh: { iroh.value }, olderPath: { older.value },
            fellBack: { failed.value = true })
        return ThreadStore(relay: RelayClient(connector: connector), cacheDirectory: caches, outbox: outbox, handover: handover)
    }

    /// Makes the current store's pinned `wss://` path for `details`: the
    /// path served now, or the rollback fallback. Its welcome is read as the
    /// older path's (`welcomedOverWss`).
    private func makeOlderPath(_ details: WssDetails?, key: any DeviceKey, generation: Int) throws {
        olderPathFor = (details, key, generation)
        let failed = irohFailed
        olderPathConnector.value = try details.map { wss in
            try DirectOpener(
                url: wss.url, transport: transport(.certificate(pin: wss.pin)), key: key, pin: wss.pin,
                welcomed: { [weak self] welcome in
                    let afterIrohFailed = failed.exchange(false)
                    Task { @MainActor in self?.welcomedOverWss(welcome, afterIrohFailed: afterIrohFailed, generation: generation) }
                },
                refused: refusedHandler(generation))
        }
    }

    private func refusedHandler(_ generation: Int) -> @Sendable (DirectRefusal) -> Void {
        { [weak self] refusal in
            Task { @MainActor in self?.refused(refusal, generation: generation) }
        }
    }

    /// The current store's Iroh path, made with the pairing's endpoint the
    /// first time it is needed: at launch for a pairing that moved, or for
    /// the dial that moves one.
    private func irohConnector(key: any DeviceKey, for pairing: DirectPairing) throws -> IrohConnector {
        if let existing = irohPath.value { return existing }
        let generation = self.generation
        let client = try self.client ?? restoreClient(key: key)
        self.client = client
        networkListener.value = client
        let daemon = self.daemon
        // The pairing the store is made for, which may not be `self.pairing`
        // yet: a new pairing's store is made before it becomes the app's.
        let fallback = pairing.iroh
        let (hostId, device) = (pairing.hostId, pairing.device)
        let connector = IrohConnector(
            client: client,
            daemon: { daemon.value ?? fallback ?? IrohDaemonAddress(endpointId: "", relays: [], lookup: .none, addrs: []) },
            // The pairing's computer and this phone's device there: a
            // welcome for another ends the dial, and Iroh waits.
            accepts: { $0.hostId == hostId && $0.device == device },
            welcomed: { [weak self] welcome in
                Task { @MainActor in self?.welcomed(welcome, generation: generation) }
            },
            refused: refusedHandler(generation),
            events: { [weak self] event in
                Task { @MainActor in self?.sessionEvent(event, generation: generation) }
            })
        irohPath.value = connector
        return connector
    }

    /// A welcome over `wss://`.
    /// - One a dial fell back to, Iroh having reached nothing, makes the
    ///   older path come first again and marks Iroh as failed.
    /// - No offer: a computer from before Iroh, or rolled back to before it.
    ///   The older path comes first, the failed mark clears, and the phone
    ///   stays there until a welcome offers Iroh again.
    /// - An offer this app cannot read changes nothing.
    /// - An offer of the saved endpoint, or a first one, is kept, and the
    ///   phone dials it beside the session unless Iroh is marked failed: a
    ///   reconnect over `wss://` is not a retry, a network change is. An
    ///   offer of another endpoint never re-points the pairing; that takes
    ///   pairing again.
    private func welcomedOverWss(_ welcome: DirectHandshake.Welcome, afterIrohFailed: Bool, generation: Int) {
        guard generation == self.generation, var current = pairing else { return }
        // The store is on the older path now: no Iroh path to show.
        connectionPath = nil
        if afterIrohFailed { moveFailed = true }
        func olderPathFirst() {
            // Only a path served now comes first: the rollback fallback is
            // dialled only when Iroh reaches nothing, and a computer updated
            // again does not serve it.
            guard current.irohPrimary == true, current.wss != nil else { return }
            current.irohPrimary = false
            irohFirst.value = false
            save(current)
            releaseIrohEndpoint()
        }
        if afterIrohFailed { olderPathFirst() }
        switch welcome.iroh {
        case .unreadable:
            return
        case .absent:
            offerLive = false
            moveFailed = false
            olderPathFirst()
            // Unless Iroh still comes first (a pairing whose only older path
            // is the rollback fallback): no dial waits on a computer without
            // Iroh, and no endpoint stays bound for it. The move makes one
            // again from the saved transport key once Iroh is offered again.
            if pairing?.movedToIroh != true {
                cancelMove()
                releaseIrohEndpoint()
            }
        case .endpoint(let offer):
            if let known = current.iroh, known.endpointId != offer.endpointId {
                offerLive = false
                startupError = "\(current.hostName) offers another connection key than the one this phone knows. Pair again to use it."
                // As with no offer: no move goes on to an endpoint this
                // computer no longer offers, and none stays bound for it.
                cancelMove()
                releaseIrohEndpoint()
                return
            }
            offerLive = true
            current.iroh = offer
            save(current)
            if !moveFailed { startMove() }
        }
    }

    /// Dials the saved Iroh endpoint beside the `wss://` session, with the key
    /// alone, and moves the session there once no call is in flight. The
    /// Iroh welcome must name the paired computer and this phone's device,
    /// or nothing moves. One that fails marks Iroh as failed: the next try
    /// comes at a network change, never on a timer.
    private func startMove() {
        guard moveTask == nil, let current = pairing, !current.movedToIroh, current.iroh != nil else { return }
        let generation = self.generation
        let connector: IrohConnector
        do {
            connector = try irohConnector(key: keys.loadOrCreate(), for: current)
        } catch {
            startupError = "Could not start the move to the new connection: \(error.localizedDescription)"
            return
        }
        let store = self.store
        let (hostId, device) = (current.hostId, current.device)
        moveAttempt += 1
        let move = moveAttempt
        moveTask = Task { [weak self] in
            let outcome: AdoptOutcome
            do {
                let (connection, welcome) = try await connector.dial()
                if welcome.hostId == hostId, welcome.device == device {
                    outcome = await store.adopt(connection)
                } else {
                    connection.close()
                    outcome = .notAdopted
                }
            } catch {
                outcome = .notAdopted
            }
            self?.moveEnded(outcome, generation: generation, move: move)
        }
    }

    /// Ends the move under way, if one is, so that it reports nothing.
    private func cancelMove() {
        moveAttempt += 1
        moveTask?.cancel()
        moveTask = nil
    }

    /// The session moved to Iroh, which comes first from now on. The
    /// `wss://` address and pin stay, for a computer rolled back.
    /// - One that ended while calls in flight held it back is no failure of
    ///   Iroh (the computer may close a connection nobody reads): the phone
    ///   is idle now, and dials beside `wss://` again at once. Each such
    ///   dial needs a session that waited, so this never loops.
    /// - Anything else that did not move, one already ended when it was
    ///   offered included, marks Iroh as failed until the next network
    ///   change.
    private func moveEnded(_ outcome: AdoptOutcome, generation: Int, move: Int) {
        guard generation == self.generation, move == moveAttempt else { return }
        moveTask = nil
        if outcome == .endedWhileWaiting {
            // Again only while the computer still offers Iroh.
            if offerLive { startMove() } else { releaseIrohEndpoint() }
            return
        }
        let adopted = outcome == .adopted
        moveFailed = !adopted
        guard adopted else {
            // Nothing dials Iroh until the next network change, which makes
            // the endpoint again from the saved transport key.
            releaseIrohEndpoint()
            return
        }
        guard var current = pairing, current.iroh != nil else { return }
        current.irohPrimary = true
        irohFirst.value = true
        save(current)
    }

    /// The endpoint of the saved pairing, from its transport key; a key the
    /// Keychain lost is made again, and the session registers it with the
    /// River Pilot after the welcome.
    private func restoreClient(key: any DeviceKey) throws -> any IrohClient {
        let secret: Data
        if let saved = try transportKeys.load() {
            secret = saved
        } else {
            secret = core.newTransportSecret()
            try transportKeys.save(secret)
        }
        return try core.makeClient(secret, key, device)
    }

    /// An Iroh welcome of the current store: the daemon's relays, lookup and
    /// direct addresses, and its `wss://` details, replace the saved ones.
    private func welcomed(_ welcome: IrohWelcome, generation: Int) {
        guard generation == self.generation, var current = pairing, var iroh = current.iroh else { return }
        // A welcome for another computer or device changes nothing here.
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
        // Each welcome's fallback replaces the one before; a welcome
        // without one leaves it as it was.
        if let fallback = welcome.fallback, fallback.isPinnedWss { current.fallback = fallback }
        save(current)
    }

    /// A path or settings change on the current store's Iroh session.
    private func sessionEvent(_ event: IrohSessionEvent, generation: Int) {
        guard generation == self.generation else { return }
        switch event {
        case .frame:
            break
        case .pathChanged(let path):
            connectionPath = path
        case .settingsChanged(let relays, let lookup, let addrs):
            guard var current = pairing, var iroh = current.iroh else { return }
            iroh.relays = IrohDaemonAddress.sanitize(relays: relays)
            iroh.lookup = IrohDaemonAddress.sanitize(lookup: lookup)
            iroh.addrs = IrohDaemonAddress.sanitize(addrs: addrs)
            current.iroh = iroh
            save(current)
        }
    }

    /// What the Iroh endpoint says about itself, for Settings.
    var endpointDiagnostics: IrohDiagnostics? { client?.diagnostics() }

    /// The connection's state in words a support request can carry: public
    /// ids, the path and the last errors, never a key, code or signature.
    func diagnosticsReport() -> String {
        var lines = ["River Pilot for iPhone \(device.appVersion), \(device.model), \(device.os)"]
        if let pairing {
            lines.append("Paired with: \(pairing.hostName) (\(pairing.hostId))")
            if let iroh = pairing.iroh {
                lines.append("Computer id: \(iroh.endpointId)")
                lines.append("Relays: \(iroh.relays.isEmpty ? "none" : iroh.relays.map(\.absoluteString).joined(separator: ", "))")
                lines.append("Direct addresses: \(iroh.addrs.isEmpty ? "none" : iroh.addrs.joined(separator: ", "))")
            }
            if let url = pairing.url { lines.append("Older path: \(url.absoluteString)") }
        } else {
            lines.append("Not paired")
        }
        if let pairing { lines.append("Iroh first: \(pairing.movedToIroh ? "yes" : "no")") }
        if let path = connectionPath { lines.append("Path: \(path.kind) \(path.remote)") }
        if let diagnostics = endpointDiagnostics {
            lines.append("Transport id: \(diagnostics.transportId)")
            lines.append("Home relay: \(diagnostics.homeRelay ?? "none")")
            if let error = diagnostics.lastError { lines.append("Endpoint error: \(error)") }
        }
        switch store.connection {
        case .connecting: lines.append("Connection: connecting")
        case .open: lines.append("Connection: connected")
        case .offline(let reason): lines.append("Connection: offline, \(reason)")
        }
        if let startupError { lines.append("Error: \(startupError)") }
        return lines.joined(separator: "\n")
    }

    /// Keeps `changed` as the pairing, here and in the Keychain.
    private func save(_ changed: DirectPairing) {
        guard changed != pairing else { return }
        pairing = changed
        daemon.value = changed.iroh
        // A welcome named another `wss://` path, or the first: the next
        // dial that needs it uses it, with no new store.
        if let made = olderPathFor, made.generation == generation, made.details != changed.olderPath {
            do {
                try makeOlderPath(changed.olderPath, key: made.key, generation: made.generation)
            } catch {
                startupError = error.localizedDescription
            }
        }
        do {
            try pairings.save(changed)
        } catch {
            startupError = "Could not save this phone’s pairing: \(error.localizedDescription)"
        }
    }

    func start() {
        guard !started else { return }
        started = true
        if connects { store.start() }
        rebuildStoreIfNeeded()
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
            // Every change of path, also one that stays satisfied (Wi-Fi to
            // cellular), goes to the endpoints at once, from this queue.
            if last.value != path {
                last.value = path
                tell()
            }
            Task { @MainActor in self?.pathChanged(path) }
        }
        monitor.start(queue: DispatchQueue(label: "ai.river.pilot.network-path"))
    }

    /// Tells the endpoints of a network change, from the path monitor's
    /// queue: the pairing's, and the one of a pairing under way.
    nonisolated var endpointsHearANetworkChange: @Sendable () -> Void {
        let (listener, pairingListener) = (networkListener, pairingListener)
        return {
            listener.value?.networkChange()
            pairingListener.value?.networkChange()
        }
    }

    private func pathChanged(_ path: NWPath) {
        defer {
            lastPathStatus = path.status
            lastPath = path
        }
        store.linkChanged(constrained: path.isConstrained)
        // The first path the monitor reports is the launch's, which tried already.
        if lastPath != nil, path != lastPath, path.status == .satisfied { networkChanged() }
        guard path.status == .satisfied, lastPathStatus != .satisfied, lastPathStatus != nil else { return }
        guard !suspended else { return }
        store.reconnectNow()
    }

    /// The phone joined another network, or a path it had changed.
    func networkChanged() {
        tellForgottenRiverPilots()
        rebuildStoreIfNeeded()
        // A store that stopped trying (Iroh welcomed it as another
        // computer's or device's) tries again now, once.
        if connects, !suspended, case .offline = store.connection { store.reconnectNow() }
        if offerLive { startMove() }
    }

    /// The app went to the background. A pairing waiting for Allow stays
    /// under way: only the user's Cancel ends it, since ending the dial
    /// would close the attempt on the computer.
    func backgrounded() {
        store.saveSidebars()
    }

    func foregrounded() {
        tellForgottenRiverPilots()
        rebuildStoreIfNeeded()
        // A pairing under way, waiting for Allow, may come back on another
        // network.
        pairingClient?.networkChange()
        guard connects else { return }
        suspended = false
        client?.networkChange()
        store.reconnectNow()
        if store.connection == .open {
            store.resync()
        }
    }

    /// Shows a thread in the tab the user is on, in place of whatever that
    /// tab had pushed: a notification or a link opens it where they are.
    func open(host: String, thread: String) {
        paths[selectedTab] = [.thread(ThreadKey(host: host, thread: thread))]
    }

    /// Pushes a page on the current tab's stack.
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
        Fleet.chief(hosts: store.hosts, preferring: UserDefaults.standard.string(forKey: "sidebarOrderingHost"))
    }

    // MARK: Pairing

    /// A link the system opened the app with: `river-pilot://pair?…`. Any app or
    /// web page can open one, so it pairs only once the user confirms it.
    /// While one is being confirmed, another is ignored: the alert keeps
    /// showing the first, and must not pair a link it never showed.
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

    /// Pairs with the River Pilot a pairing link names. The River Pilot this phone was
    /// paired with stays until the new one welcomes it.
    func pair(link text: String) {
        do {
            pair(link: try core.parseLink(text))
        } catch {
            pairingState = .failed(error.localizedDescription)
        }
    }

    private func pair(link: AnyPairingLink) {
        endPairingAttempt()
        // Why the pairing before ended ("removed this phone") is told; a new
        // attempt's own outcome, Deny or Cancel included, replaces it.
        notice = nil
        attempt += 1
        let attempt = self.attempt
        let name = link.displayName
        let key: any DeviceKey
        do {
            key = try keys.loadOrCreate()
        } catch {
            pairingState = .failed(error.localizedDescription)
            return
        }
        switch link {
        case .v1(let link):
            let superseded = supersedeRemovals(hostId: link.host, endpointId: nil, pin: link.pin)
            pairOverWss(link, name: name, key: key, attempt: attempt, after: superseded)
        case .v2(let link):
            let superseded = supersedeRemovals(hostId: link.host, endpointId: link.daemon.endpointId, pin: nil)
            pairOverIroh(link, name: name, key: key, attempt: attempt, after: superseded)
        }
    }

    /// The name the computer's list shows for this phone until renamed there.
    private var claimName: String { DeviceDescription.claimName(model: device.model) }

    /// `after`: removals of the same River Pilot, cancelled, which end before the
    /// first dial.
    private func pairOverWss(_ link: PairingLink, name: String, key: any DeviceKey, attempt: Int, after superseded: [Task<Void, Never>]) {
        pairingState = .pairing(name: name)
        let claim = PairingClaim(code: link.code, name: claimName)
        let transport = transport(.certificate(pin: link.pin))
        let (timing, sleep) = (pairingTiming, sleep)
        // Tries until the River Pilot answers, the user cancels, or another link
        // takes this one's place: an attempt that cannot reach the River Pilot
        // says why and is tried again, as a connection is.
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
                    // An attempt that got no answer may still have spent the
                    // code, its welcome lost on the way: the River Pilot then knows
                    // this phone's key, and admits it by the key alone.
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

    /// Pairs over Iroh: dials the endpoint the link names with a new
    /// transport key, presents the code, and waits, with no deadline of its
    /// own, for the computer's Allow, showing the digits it shows. A drop
    /// meanwhile dials again, on the backoff, with the same code and key,
    /// which reattaches to the approval with new digits.
    private func pairOverIroh(_ link: IrohPairingLink, name: String, key: any DeviceKey, attempt: Int, after superseded: [Task<Void, Never>]) {
        let secret = core.newTransportSecret()
        let client: any IrohClient
        do {
            client = try core.makeClient(secret, key, device)
        } catch {
            pairingState = .failed(error.localizedDescription)
            return
        }
        pairingClient = client
        pairingListener.value = client
        pairingState = .pairing(name: name)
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
                            guard self?.awaitingApproval(digits, name: name, attempt: attempt) == true else {
                                dial.cancel()
                                return
                            }
                        case .welcomed(let session, let welcome):
                            // The store dials again with the key alone, as after a `wss://` pairing.
                            session.shutdown()
                            self?.paired(welcome, link: link, secret: secret, client: client, attempt: attempt)
                            return
                        }
                    }
                } catch {
                    switch PhoneCoreError.lifted(error) {
                    case is CancellationError:
                        return
                    case let refusal as DirectRefusal:
                        // As over `wss://`: an attempt that got no answer may
                        // have spent the code, its welcome lost on the way.
                        if claim != nil, failures > 0, refusal.code == Direct.closeCodeRefused {
                            claim = nil
                            codeRefused = refusal
                            continue
                        }
                        let shown = refusal.code == Direct.closeNotPaired ? codeRefused ?? refusal : refusal
                        self?.pairingRefused(shown, name: name, attempt: attempt)
                        return
                    case let other:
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

    /// The computer shows `digits` and waits for its user; this phone shows
    /// them too. False once this attempt is no longer the one under way.
    private func awaitingApproval(_ digits: String, name: String, attempt: Int) -> Bool {
        guard attempt == self.attempt, pairingState.isPairing else { return false }
        pairingState = .awaitingApproval(name: name, digits: digits)
        return true
    }

    /// Ends the pairing attempt under way, and closes its endpoint.
    private func endPairingAttempt() {
        pairingTask?.cancel()
        pairingTask = nil
        pairingClient?.shutdown()
        pairingClient = nil
        pairingListener.value = nil
    }

    /// Opens one socket to the River Pilot a link names and spends its code there,
    /// or with no `claim` proves this phone's key alone: the handshake's
    /// answer, or `RelayError.connectTimedOut` when it does not come within
    /// `limit`.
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
                    throw DirectRefusal(code: Direct.certificateChanged, reason: "That River Pilot’s certificate doesn’t match the code. Make a new code and try again.")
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

    /// Stops pairing from a link. A code already sent may still have
    /// paired: Settings → Phones on the computer shows it.
    func cancelPairing() {
        endPairingAttempt()
        attempt += 1
        pairingState = .idle
    }

    /// Clears a pairing attempt's failure once the user has read it.
    func dismissPairingFailure() {
        if case .failed = pairingState { pairingState = .idle }
    }

    private func pairingRefused(_ refusal: DirectRefusal, name: String, attempt: Int) {
        guard attempt == self.attempt else { return }
        endPairingAttempt()
        if refusal.code == Direct.closeDenied, refusal.reason == Direct.Reason.denied {
            pairingState = .failed("Refused on \(name).")
        } else {
            pairingState = .failed(refusal.errorDescription ?? "\(name) refused the code.")
        }
    }

    /// An attempt did not reach the River Pilot: pairing goes on, saying why.
    /// False once this attempt is no longer the one under way.
    private func pairingOffline(_ error: any Error, name: String, attempt: Int) -> Bool {
        guard attempt == self.attempt, pairingState.isPairing else { return false }
        let reason = (error as? RelayError)?.errorDescription ?? error.localizedDescription
        pairingState = .pairing(name: name, offline: reason)
        return true
    }

    /// The River Pilot a link named welcomed this phone: it becomes the one this
    /// phone connects to, and the store of the one before goes.
    private func paired(_ welcome: DirectHandshake.Welcome, link: PairingLink, attempt: Int) {
        guard attempt == self.attempt else { return }
        pairingTask = nil
        let paired = DirectPairing(
            url: link.url, pin: link.pin, hostId: welcome.host.id, hostName: welcome.host.name, device: welcome.device)
        _ = supersedeRemovals(hostId: paired.hostId, endpointId: nil, pin: link.pin)
        do {
            try pairings.save(paired)
        } catch {
            startupError = "Paired with \(welcome.host.name), but could not save it: \(error.localizedDescription)"
        }
        // The pairing before's transport key goes with it: the move to Iroh
        // makes this River Pilot one of its own.
        do {
            try transportKeys.clear()
        } catch {
            startupError = "Could not forget the connection key of the River Pilot paired before: \(error.localizedDescription)"
        }
        // The new River Pilot's store replaces the old one's: an Iroh endpoint
        // of the old pairing goes with it.
        let old = takeClient()
        replaceStore { handover in
            try makeStore(for: paired, handover: handover)
        }
        old?.shutdown()
        pairing = paired
        pairingState = .idle
        notice = nil
        suspended = false
        paths = [:]
        if started { store.start() }
    }

    /// The River Pilot a v2 link named welcomed this phone over Iroh: its
    /// endpoint and transport key become the pairing's.
    private func paired(_ welcome: IrohWelcome, link: IrohPairingLink, secret: Data, client: any IrohClient, attempt: Int) {
        guard attempt == self.attempt else {
            client.shutdown()
            return
        }
        pairingTask = nil
        pairingClient = nil
        pairingListener.value = nil
        var paired = DirectPairing(
            iroh: IrohDaemonAddress(
                endpointId: link.daemon.endpointId, relays: welcome.relays, lookup: welcome.lookup, addrs: welcome.addrs
            ).sanitized,
            wss: welcome.wss.flatMap { $0.isPinnedWss ? $0 : nil }, hostId: welcome.hostId, hostName: welcome.hostName,
            device: welcome.device)
        paired.fallback = welcome.fallback.flatMap { $0.isPinnedWss ? $0 : nil }
        _ = supersedeRemovals(hostId: paired.hostId, endpointId: link.daemon.endpointId, pin: welcome.wss?.pin)
        do {
            try transportKeys.save(secret)
            try pairings.save(paired)
        } catch {
            startupError = "Paired with \(welcome.hostName), but could not save it: \(error.localizedDescription)"
        }
        let old = takeClient()
        self.client = client
        replaceStore { handover in
            try makeStore(for: paired, handover: handover)
        }
        old?.shutdown()
        pairing = paired
        pairingState = .idle
        notice = nil
        suspended = false
        paths = [:]
        if started { store.start() }
    }

    /// Hands over the current pairing's Iroh endpoint, if it has one, for
    /// the caller to close once its store is gone.
    private func takeClient() -> (any IrohClient)? {
        defer {
            client = nil
            irohPath.value = nil
            networkListener.value = nil
            daemon.value = nil
            connectionPath = nil
        }
        return client
    }

    /// Stops the current store and starts the next from its unsent sends,
    /// in memory: the two never write the outbox in turn, and nothing waits
    /// for the file on the main actor. Starts a new dashboard with it.
    private func replaceStore(_ next: (ThreadStore.OutboxHandover) throws -> ThreadStore) {
        let handover = store.stopHandingOver()
        generation += 1
        cancelMove()
        dashboard = DashboardStore()
        do {
            store = try next(handover)
            storeNeedsRebuild = false
        } catch {
            startupError = error.localizedDescription
            store = ThreadStore(relay: Self.unpairedClient, cacheDirectory: caches, outbox: outbox, handover: handover)
            storeNeedsRebuild = pairing != nil
        }
    }

    /// Makes the saved pairing's store again, if it could not be made before.
    private func rebuildStoreIfNeeded() {
        guard storeNeedsRebuild, let current = pairing else { return }
        let old = takeClient()
        replaceStore { handover in
            try makeStore(for: current, handover: handover)
        }
        old?.shutdown()
        if !storeNeedsRebuild { startupError = nil }
        if started { store.start() }
    }

    /// The endpoint of a pairing that is back on the older path: shut down
    /// until the computer offers Iroh again, so no socket stays bound for
    /// nothing. The move makes it again from the saved transport key.
    private func releaseIrohEndpoint() {
        guard let endpoint = client else { return }
        client = nil
        irohPath.value = nil
        networkListener.value = nil
        connectionPath = nil
        endpoint.shutdown()
    }

    /// Refusals handled, stale ones included: what a test waits on before
    /// checking that a stale one changed nothing.
    private(set) var refusalsHandled = 0

    private func refused(_ refusal: DirectRefusal, generation: Int) {
        refusalsHandled += 1
        guard generation == self.generation, let current = pairing else { return }
        switch refusal.code {
        case Direct.closeNotPaired where refusal.reason == Direct.Reason.reset:
            // Every phone was unpaired with the computer's connection key.
            forgetLocally()
            notice = "River Pilot on \(current.hostName) reset its connection key. Pair again."
        case Direct.closeNotPaired:
            // Removed on the desktop: this pairing is gone for good.
            forgetLocally()
            notice = "\(current.hostName) removed this phone. Pair again to reconnect."
        case Direct.closeOff, Direct.certificateChanged:
            suspended = true
        default:
            break
        }
    }

    /// Unpairs from the River Pilot: asks it to forget this phone, then forgets it
    /// here, whether or not the River Pilot could be reached. One that did not
    /// hear it keeps a mark, with the pairing and its transport key, until
    /// it does (`tellForgottenRiverPilots`); the phone shows it as gone at once.
    func forget() async {
        guard let current = pairing else { return }
        let generation = self.generation
        let told: Bool
        do {
            _ = try await store.call(host: current.hostId, "unpair")
            told = true
        } catch {
            told = false
        }
        // Another pairing that replaced this one meanwhile stays; a 4001
        // meanwhile already forgot it, and the River Pilot knows.
        guard generation == self.generation else { return }
        if !told {
            let mark = PendingRemoval(pairing: current, transportSecret: try? transportKeys.load())
            var marks = (try? removals.load()) ?? []
            marks.removeAll { $0.names(hostId: current.hostId, endpointId: current.iroh?.endpointId, pin: current.pin) }
            marks.append(mark)
            do {
                try removals.save(marks)
            } catch {
                startupError = "\(current.hostName) could not be told this phone is gone: \(error.localizedDescription)"
            }
        }
        forgetLocally()
    }

    /// Tells each River Pilot forgotten out of reach that this phone is gone: one
    /// dial with the key alone, then `unpair`, on each launch, coming to the
    /// front and network change. An attempt that gets nowhere waits for the
    /// next of those; there is no timer and no retry of its own. The River Pilot
    /// answering, or refusing the phone as not paired, ends the mark.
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
                    // Its own endpoint, for the mark's own transport key.
                    let client = try core.makeClient(mark.transportSecret ?? core.newTransportSecret(), key, device)
                    endpoint = client
                    let (hostId, device) = (mark.pairing.hostId, mark.pairing.device)
                    irohPath = IrohConnector(
                        client: client, daemon: { iroh }, accepts: { $0.hostId == hostId && $0.device == device },
                        refused: refused)
                }
                let wss = try mark.pairing.olderPath.map {
                    try DirectOpener(url: $0.url, transport: transport(.certificate(pin: $0.pin)), key: key, pin: $0.pin, refused: refused)
                }
                guard irohPath != nil || wss != nil else {
                    dropRemovals { $0.pairing.hostId == host }
                    continue
                }
                // Iroh first for a pairing that moved, and the older path when
                // Iroh reaches nothing and the pairing still has it.
                let route: PairedConnector.Route = irohPath != nil ? .irohFirst : .wss
                let iroh = irohPath
                connector = PairedConnector(route: { route }, iroh: { iroh }, wss: wss)
            } catch {
                // Ended, not only released: an endpoint ends when told to.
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
        if told { dropRemovals { $0.pairing.hostId == host } }
    }

    /// Ends the marks for the River Pilot a new pairing names: their `unpair`
    /// would remove that pairing, which shares this phone's device key.
    /// Returns their attempts under way, cancelled, for the pairing to wait
    /// out before it dials.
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

    /// Forgets the pairing and its transport key. The device key stays: it
    /// is this phone's, and a later pairing uses it again.
    private func forgetLocally() {
        try? pairings.clear()
        try? transportKeys.clear()
        let old = takeClient()
        replaceStore { ThreadStore(relay: Self.unpairedClient, cacheDirectory: caches, outbox: outbox, handover: $0) }
        old?.shutdown()
        pairing = nil
        paths = [:]
    }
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

/// The connector of a phone that is not paired: it never connects.
nonisolated private struct Unpaired: RiverPilotConnector {
    func connect() async throws -> any RiverPilotConnection {
        throw DirectRefusal(code: Direct.closeNotPaired, reason: "This phone isn’t paired with a River Pilot yet.")
    }
}
