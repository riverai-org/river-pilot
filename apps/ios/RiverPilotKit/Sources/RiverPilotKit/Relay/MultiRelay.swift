import Foundation

/// The most recent connection failure observed for a directly paired computer.
public struct ConnectionFailure: Sendable, Equatable {
    public var reason: String
    public var at: Date

    public init(reason: String, at: Date) {
        self.reason = reason
        self.at = at
    }
}

/// Live connection status of one directly paired computer.
public struct PairingConnectionStatus: Sendable, Equatable {
    public var state: ConnectionState
    public var lastFailure: ConnectionFailure?
    public var suspended: Bool

    public init(state: ConnectionState = .connecting, lastFailure: ConnectionFailure? = nil, suspended: Bool = false) {
        self.state = state
        self.lastFailure = lastFailure
        self.suspended = suspended
    }
}

/// Aggregated status snapshot published by `MultiRelay` whenever any slot's connection state,
/// host-routing table, or settled host set changes.
public struct MultiRelayStatus: Sendable, Equatable {
    public var slotStates: [String: PairingConnectionStatus]
    public var hostConnections: [String: ConnectionState]
    /// The union of directly paired and advertised host IDs once every paired computer is `.open`
    /// and has delivered its initial `.hosts` frame; `nil` while any paired computer is unsettled.
    public var settledHostIds: Set<String>?

    public init(
        slotStates: [String: PairingConnectionStatus] = [:],
        hostConnections: [String: ConnectionState] = [:],
        settledHostIds: Set<String>? = nil
    ) {
        self.slotStates = slotStates
        self.hostConnections = hostConnections
        self.settledHostIds = settledHostIds
    }
}

/// Description of an initial slot installed synchronously when constructing `MultiRelay`.
public struct InitialSlotSpec: Sendable {
    public let token: UInt64
    public let hostId: String
    public let endpointId: String?
    public let connector: any RiverPilotConnector

    public init(token: UInt64, hostId: String, endpointId: String?, connector: any RiverPilotConnector) {
        self.token = token
        self.hostId = hostId
        self.endpointId = endpointId
        self.connector = connector
    }
}

/// Allocates strictly monotonic slot tokens synchronously before constructing `MultiRelay`.
public final class SlotTokenAllocator: @unchecked Sendable {
    let state: MultiRelayOwnershipState

    public init() {
        self.state = MultiRelayOwnershipState()
    }

    public func allocate(hostId: String, endpointId: String?) -> UInt64 {
        state.reserve(hostId: hostId, endpointId: endpointId, markPromoting: false)
    }

    public func release(hostId: String, token: UInt64) {
        if state.clearToken(for: hostId, expectedToken: token) {
            state.setSettledEndpoint(nil, for: hostId)
        }
    }
}

/// Lock-protected ownership and token table shared between `MultiRelay` (actor) and synchronous
/// `@MainActor` callers (`AppModel`).
final class MultiRelayOwnershipState: @unchecked Sendable {
    private let lock = NSLock()
    private var nextToken: UInt64 = 0
    private var activeSlotTokens: [String: UInt64] = [:]
    private var settledEndpoints: [String: String] = [:]
    private var promotingByToken: [UInt64: String] = [:]
    private var pairingAttemptEndpoint: String?

    func reserve(hostId: String, endpointId: String?, markPromoting: Bool) -> UInt64 {
        lock.withLock {
            nextToken += 1
            let token = nextToken
            activeSlotTokens[hostId] = token
            if markPromoting, let endpointId {
                promotingByToken[token] = endpointId
            } else if !markPromoting, let endpointId {
                settledEndpoints[hostId] = endpointId
            }
            return token
        }
    }

    func currentToken(for hostId: String) -> UInt64? {
        lock.withLock { activeSlotTokens[hostId] }
    }

    @discardableResult
    func clearToken(for hostId: String, expectedToken: UInt64) -> Bool {
        lock.withLock {
            guard activeSlotTokens[hostId] == expectedToken else { return false }
            activeSlotTokens.removeValue(forKey: hostId)
            return true
        }
    }

    /// Abandons a reserved promotion that will never invoke `promoteSlot` (e.g. session build
    /// failed): releases its token-scoped promotion ownership exactly once and clears its active
    /// token if still matching.
    func abandonReservation(for hostId: String, token: UInt64) {
        lock.withLock {
            promotingByToken.removeValue(forKey: token)
            if activeSlotTokens[hostId] == token {
                activeSlotTokens.removeValue(forKey: hostId)
            }
        }
    }

    func setSettledEndpoint(_ endpointId: String?, for hostId: String) {
        lock.withLock {
            if let endpointId {
                settledEndpoints[hostId] = endpointId
            } else {
                settledEndpoints.removeValue(forKey: hostId)
            }
        }
    }

    func finishPromoting(token: UInt64) {
        _ = lock.withLock {
            promotingByToken.removeValue(forKey: token)
        }
    }

    func setPairingAttemptEndpoint(_ endpointId: String?) {
        lock.withLock { pairingAttemptEndpoint = endpointId }
    }

    func activePairingEndpoints() -> Set<String> {
        lock.withLock {
            var ids = Set(promotingByToken.values)
            if let pairingAttemptEndpoint { ids.insert(pairingAttemptEndpoint) }
            return ids
        }
    }

    func ownsEndpoint(_ endpointId: String) -> Bool {
        lock.withLock {
            if pairingAttemptEndpoint == endpointId { return true }
            if promotingByToken.values.contains(endpointId) { return true }
            return settledEndpoints.values.contains(endpointId)
        }
    }

    func clearAll() {
        lock.withLock {
            activeSlotTokens.removeAll()
            settledEndpoints.removeAll()
            promotingByToken.removeAll()
            pairingAttemptEndpoint = nil
        }
    }
}

/// Multiplexes N directly paired River Pilot computers (each with its own `RelayClient` and
/// `RiverPilotConnector`) into one `RelayTransport` stream for `ThreadStore`.
///
/// Every paired computer connects independently: one dropping only marks its own hosts offline
/// in the merged `.hosts` list without disturbing other open computers. When two paired computers
/// are also host-linked to each other, calls and events route through the host's direct pairing
/// rather than a peer's proxy.
public actor MultiRelay: RelayTransport {
    /// Bounded output buffer shared across N paired computers (matching Android's capacity 32).
    public static let updateCapacity = 32

    public nonisolated let updates: AsyncStream<RelayUpdate>
    public nonisolated let hostConnections: AsyncStream<[String: ConnectionState]>
    public nonisolated let statusUpdates: AsyncStream<MultiRelayStatus>

    private let channel: UpdateChannel
    private let hostConnectionsContinuation: AsyncStream<[String: ConnectionState]>.Continuation
    private let statusContinuation: AsyncStream<MultiRelayStatus>.Continuation
    private let ownership: MultiRelayOwnershipState

    private let timing: RelayTiming
    private let sleep: @Sendable (Duration) async throws -> Void
    private let clock: @Sendable () -> ContinuousClock.Instant
    private let now: @Sendable () -> Date
    private let jitter: @Sendable () -> Double
    private let onSlotPaused: @Sendable (String) -> Void

    private final class Slot {
        let token: UInt64
        let hostId: String
        var endpointId: String?
        let connector: any RiverPilotConnector
        var client: RelayClient
        var state: ConnectionState = .connecting
        var openGeneration: UInt64 = 0
        var lastFailure: ConnectionFailure?
        var suspended = false
        var paused = false
        var hosts: [HostInfo] = []
        var reportedHosts = false
        var collector: Task<Void, Never>?

        init(token: UInt64, hostId: String, endpointId: String?, connector: any RiverPilotConnector, client: RelayClient) {
            self.token = token
            self.hostId = hostId
            self.endpointId = endpointId
            self.connector = connector
            self.client = client
        }
    }

    private var slots: [String: Slot] = [:]
    private var slotOrder: [String] = []
    private var hostRoute: [String: Slot] = [:]
    private var hostRouteOpenGeneration: [String: UInt64] = [:]
    private var advertisedHosts: [HostInfo] = []
    private let hostPublishMutex = AsyncMutex()
    private var aggregateState: ConnectionState = .connecting
    private var started = false
    private var stopped = false
    private var pauseDrain: Task<Void, Never>?
    /// Test hooks awaited inside `promoteSlot` / `removePairing` / `pause`.
    private var beforePromoteDrain: (@Sendable (String) async -> Void)?
    private var beforeRemovePairing: (@Sendable (String) async -> Void)?
    private var beforePauseDrain: (@Sendable () async -> Void)?

    public init(
        timing: RelayTiming = RelayTiming(),
        sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) },
        clock: @escaping @Sendable () -> ContinuousClock.Instant = { .now },
        now: @escaping @Sendable () -> Date = { Date() },
        jitter: @escaping @Sendable () -> Double = { Double.random(in: 0.75...1.25) },
        onSlotPaused: @escaping @Sendable (String) -> Void = { _ in },
        allocator: SlotTokenAllocator = SlotTokenAllocator(),
        initialSlots: [InitialSlotSpec] = []
    ) {
        self.timing = timing
        self.sleep = sleep
        self.clock = clock
        self.now = now
        self.jitter = jitter
        self.onSlotPaused = onSlotPaused

        let channel = UpdateChannel(capacity: Self.updateCapacity)
        self.channel = channel
        self.updates = AsyncStream(unfolding: { await channel.next() })

        let (hcStream, hcCont) = AsyncStream<[String: ConnectionState]>.makeStream(bufferingPolicy: .bufferingNewest(1))
        self.hostConnections = hcStream
        self.hostConnectionsContinuation = hcCont

        let (stStream, stCont) = AsyncStream<MultiRelayStatus>.makeStream(bufferingPolicy: .bufferingNewest(1))
        self.statusUpdates = stStream
        self.statusContinuation = stCont

        self.ownership = allocator.state

        for spec in initialSlots where self.slots[spec.hostId] == nil {
            let client = RelayClient(
                connector: spec.connector, timing: timing, sleep: sleep, now: clock, jitter: jitter)
            let slot = Slot(
                token: spec.token, hostId: spec.hostId, endpointId: spec.endpointId,
                connector: spec.connector, client: client)
            self.slots[spec.hostId] = slot
            self.slotOrder.append(spec.hostId)
        }
        let initialStatus = Self.makeStatus(slots: self.slots, slotOrder: self.slotOrder, hostRoute: [:])
        hcCont.yield(initialStatus.hostConnections)
        stCont.yield(initialStatus)
    }

    deinit {
        channel.finish()
        hostConnectionsContinuation.finish()
        statusContinuation.finish()
    }

    // MARK: - Synchronous ownership & token inspection

    /// Returns the monotonic token of the slot currently owning `hostId`, or `nil` if absent.
    public nonisolated func currentSlotToken(for hostId: String) -> UInt64? {
        ownership.currentToken(for: hostId)
    }

    /// Returns true if `endpointId` is currently owned by any settled slot, active pairing
    /// attempt, or promotion in progress (including while draining a replaced slot).
    public nonisolated func ownsEndpoint(_ endpointId: String) -> Bool {
        ownership.ownsEndpoint(endpointId)
    }

    /// Endpoint IDs owned by an active pairing attempt or in-flight promotion (must not be
    /// released during background pause).
    public nonisolated func activePairingEndpoints() -> Set<String> {
        ownership.activePairingEndpoints()
    }

    /// Tracks or clears the Iroh endpoint ID currently dialed by an in-flight pairing attempt.
    public nonisolated func setPairingAttemptEndpoint(_ endpointId: String?) {
        ownership.setPairingAttemptEndpoint(endpointId)
    }

    /// Synchronously advances `hostId`'s active slot token and marks `endpointId` as promoting
    /// before any async handoff, so late callbacks from a replaced slot are immediately rejected
    /// and concurrent cancellation/cleanup cannot tear down the replacement endpoint or key.
    public nonisolated func reserveSlotToken(for hostId: String, endpointId: String?) -> UInt64 {
        ownership.reserve(hostId: hostId, endpointId: endpointId, markPromoting: true)
    }

    /// Synchronously clears `hostId`'s active slot token if it still matches `expectedToken`,
    /// preventing late callbacks from firing after an explicit forget or revocation.
    @discardableResult
    public nonisolated func clearSlotToken(for hostId: String, expectedToken: UInt64) -> Bool {
        ownership.clearToken(for: hostId, expectedToken: expectedToken)
    }

    /// Abandons a reserved promotion that will never call `promoteSlot` (e.g. session creation
    /// failed), releasing its promotion ownership exactly once.
    public nonisolated func abandonReservation(for hostId: String, token: UInt64) {
        ownership.abandonReservation(for: hostId, token: token)
    }

    /// Test hooks for deterministic concurrency tests.
    func setBeforePromoteDrain(_ hook: (@Sendable (String) async -> Void)?) {
        beforePromoteDrain = hook
    }

    func setBeforeRemovePairing(_ hook: (@Sendable (String) async -> Void)?) {
        beforeRemovePairing = hook
    }

    func setBeforePauseDrain(_ hook: (@Sendable () async -> Void)?) {
        beforePauseDrain = hook
    }

    /// How many updates sit buffered awaiting the consumer, for tests.
    nonisolated var bufferedUpdateCount: Int { channel.bufferedCount }

    // MARK: - Lifecycle

    public func start() async {
        guard !started, !stopped else { return }
        started = true
        for id in slotOrder {
            guard let slot = slots[id], !slot.paused else { continue }
            attachCollector(slot)
            await slot.client.start()
        }
    }

    public func close() async {
        stopped = true
        let activePause = pauseDrain
        pauseDrain = nil
        activePause?.cancel()
        let closing = slotOrder.compactMap { slots[$0] }
        slots.removeAll()
        slotOrder.removeAll()
        hostRoute.removeAll()
        hostRouteOpenGeneration.removeAll()
        advertisedHosts.removeAll()
        ownership.clearAll()
        publishStatus()
        for slot in closing {
            slot.collector?.cancel()
            slot.collector = nil
            await slot.client.close()
        }
        channel.finish()
        hostConnectionsContinuation.finish()
        statusContinuation.finish()
    }

    public func reconnectNow() async {
        await pauseDrain?.value
        guard !stopped else { return }
        for id in slotOrder {
            guard let slot = slots[id] else { continue }
            slot.suspended = false
            if slot.paused {
                await restartPausedSlot(slot)
            } else {
                await slot.client.reconnectNow()
            }
        }
        publishStatus()
        recomputeAndPublishAggregateState()
    }

    /// Reconnects every non-suspended, non-paused slot that is currently `.offline` (used on
    /// network path changes so suspended slots stay quiet while reachable peers recover).
    public func reconnectOfflineIfUnsuspended() async {
        await pauseDrain?.value
        guard !stopped else { return }
        for id in slotOrder {
            guard let slot = slots[id], !slot.paused, !slot.suspended else { continue }
            if case .offline = slot.state {
                await slot.client.reconnectNow()
            }
        }
    }

    /// Unsuspends and reconnects one paired computer (or all computers if `hostId` is not a direct slot).
    public func reconnectHost(_ hostId: String) async {
        await pauseDrain?.value
        guard !stopped else { return }
        if let slot = slots[hostId] {
            slot.suspended = false
            if slot.paused {
                await restartPausedSlot(slot)
            } else {
                await slot.client.reconnectNow()
            }
            publishStatus()
            recomputeAndPublishAggregateState()
        } else {
            await reconnectNow()
        }
    }

    /// Marks one slot suspended (e.g. daemon closed with 4004 or certificate changed).
    public func markSuspended(hostId: String, expectedToken: UInt64) {
        guard let slot = slots[hostId], slot.token == expectedToken else { return }
        slot.suspended = true
        publishStatus()
    }

    /// Updates a slot's recorded Iroh `endpointId` (e.g. when a `v=1` pairing receives an Iroh
    /// offer over `wss://`).
    public func updateEndpoint(_ endpointId: String?, for hostId: String, expectedToken: UInt64) {
        guard let slot = slots[hostId], slot.token == expectedToken else { return }
        slot.endpointId = endpointId
        ownership.setSettledEndpoint(endpointId, for: hostId)
    }

    /// Moves one slot's `RelayClient` onto an already-admitted Iroh `connection` once no call is
    /// in flight (`wss://` → Iroh automatic move).
    public func adopt(_ connection: any RiverPilotConnection, for hostId: String, expectedToken: UInt64) async -> AdoptOutcome {
        guard !stopped, let slot = slots[hostId], slot.token == expectedToken, !slot.paused else {
            connection.close()
            return .notAdopted
        }
        return await slot.client.adopt(connection)
    }

    /// Whether any slot has a connection waiting to be adopted (or specifically `hostId`), for tests.
    public func hasStandby(for hostId: String) async -> Bool {
        guard let slot = slots[hostId] else { return false }
        return await slot.client.hasStandby
    }

    public func hasAnyStandby() async -> Bool {
        for slot in slots.values {
            if await slot.client.hasStandby { return true }
        }
        return false
    }

    // MARK: - Background pause & foreground resume

    /// Pauses all settled computer connections while the app is backgrounded: seals each open or
    /// retiring socket and drains already-accepted frames (such as `threadDeleted`) into
    /// `ThreadStore` before closing the client and notifying `onSlotPaused`. Runs inside
    /// `MultiRelay`'s own uncancelled `pauseDrain` task so cancelling the caller (e.g.
    /// foregrounding mid-drain) never abandons a reader or drops buffered frames.
    @discardableResult
    public func pause() async -> Bool {
        guard !stopped else { return false }
        if let existing = pauseDrain {
            await existing.value
            return true
        }
        let targets = slotOrder.compactMap { slots[$0] }.filter { !$0.paused }
        guard !targets.isEmpty else { return false }
        for slot in targets { slot.paused = true }
        let task = Task {
            await self.runPauseDrain(targets)
        }
        pauseDrain = task
        await task.value
        return true
    }

    private func runPauseDrain(_ targets: [Slot]) async {
        defer { pauseDrain = nil }
        if let hook = beforePauseDrain {
            await hook()
        }
        for slot in targets {
            let collector = slot.collector
            await slot.client.drainAndClose()
            await collector?.value
            slot.collector = nil
            slot.state = .connecting
            slot.hosts = []
            slot.reportedHosts = false
            if let endpointId = slot.endpointId {
                onSlotPaused(endpointId)
            }
        }
        guard !stopped else { return }
        await recomputeAndPublishHosts()
        publishStatus()
        recomputeAndPublishAggregateState()
    }

    /// Resumes paused or suspended connections when returning to the foreground.
    public func resume() async {
        await pauseDrain?.value
        guard !stopped else { return }
        var changed = false
        for id in slotOrder {
            guard let slot = slots[id] else { continue }
            if slot.suspended {
                slot.suspended = false
                changed = true
            }
            if slot.paused {
                await restartPausedSlot(slot)
                changed = true
            } else {
                await slot.client.reconnectNow()
            }
        }
        if changed || !slots.isEmpty {
            publishStatus()
            recomputeAndPublishAggregateState()
        }
    }

    private func restartPausedSlot(_ slot: Slot) async {
        slot.paused = false
        let client = RelayClient(
            connector: slot.connector, timing: timing, sleep: sleep, now: clock, jitter: jitter)
        slot.client = client
        slot.state = .connecting
        slot.hosts = []
        slot.reportedHosts = false
        attachCollector(slot)
        if started { await client.start() }
    }

    // MARK: - Dynamic slot promotion & removal

    /// Promotes a newly paired (or re-paired) computer into `slots` using the `token` reserved by
    /// `reserveSlotToken(for:endpointId:)`. If an existing slot for `hostId` is being replaced, its
    /// connection is sealed and drained so buffered frames reach `ThreadStore` before it closes.
    /// `onReplacedClosed` runs once any replaced slot has finished draining (or immediately on
    /// abort) so the caller can shut down a superseded `IrohClient` without interrupting drain.
    @discardableResult
    public func promoteSlot(
        token: UInt64,
        hostId: String,
        endpointId: String?,
        connector: any RiverPilotConnector,
        onReplacedClosed: @Sendable () -> Void = {}
    ) async -> Bool {
        defer { ownership.finishPromoting(token: token) }
        if let hook = beforePromoteDrain {
            await hook(hostId)
        }
        await pauseDrain?.value
        guard !stopped, ownership.currentToken(for: hostId) == token else {
            onReplacedClosed()
            return false
        }

        if let previous = slots[hostId] {
            let prevCollector = previous.collector
            await previous.client.drainAndClose()
            await prevCollector?.value
            previous.collector = nil
            onReplacedClosed()
            guard !stopped, ownership.currentToken(for: hostId) == token else {
                if slots[hostId] === previous {
                    slots.removeValue(forKey: hostId)
                    slotOrder.removeAll { $0 == hostId }
                    ownership.setSettledEndpoint(nil, for: hostId)
                    await recomputeAndPublishHosts()
                    publishStatus()
                    recomputeAndPublishAggregateState()
                }
                return false
            }
            if slots[hostId] === previous {
                slots.removeValue(forKey: hostId)
            }
        } else {
            onReplacedClosed()
        }

        let client = RelayClient(
            connector: connector, timing: timing, sleep: sleep, now: clock, jitter: jitter)
        let promoted = Slot(token: token, hostId: hostId, endpointId: endpointId, connector: connector, client: client)
        slots[hostId] = promoted
        if !slotOrder.contains(hostId) { slotOrder.append(hostId) }
        ownership.setSettledEndpoint(endpointId, for: hostId)

        if started {
            attachCollector(promoted)
            await client.start()
        }
        await recomputeAndPublishHosts()
        publishStatus()
        recomputeAndPublishAggregateState()
        return true
    }

    /// Removes one paired computer, closing its connection and removing its advertised hosts.
    /// When `expectedToken` is supplied:
    /// - refuses if a newer reservation/slot currently owns `hostId` (`active != expectedToken`),
    /// - refuses if an already-installed slot is newer than `expectedToken`,
    /// - removes either the matching slot (`current.token == expectedToken`) OR its still-installed
    ///   predecessor (`current.token < expectedToken`) when forgetting a reserved replacement
    ///   before its promotion finished.
    public func removePairing(hostId: String, expectedToken: UInt64? = nil) async {
        if let hook = beforeRemovePairing {
            await hook(hostId)
        }
        await pauseDrain?.value
        if let expectedToken, let active = ownership.currentToken(for: hostId), active != expectedToken {
            return
        }
        guard let current = slots[hostId] else { return }
        if let expectedToken, current.token > expectedToken { return }
        slots.removeValue(forKey: hostId)
        slotOrder.removeAll { $0 == hostId }
        _ = ownership.clearToken(for: hostId, expectedToken: current.token)
        if let expectedToken {
            _ = ownership.clearToken(for: hostId, expectedToken: expectedToken)
        }
        ownership.setSettledEndpoint(nil, for: hostId)
        current.collector?.cancel()
        current.collector = nil
        await current.client.close()
        await recomputeAndPublishHosts()
        publishStatus()
        recomputeAndPublishAggregateState()
    }

    /// Waits until the consumer of `updates` has finished applying every data update enqueued up
    /// through the most recent `removePairing` / `recomputeAndPublishHosts` call.
    public func waitUntilUpdatesProcessed() async {
        await channel.waitUntilProcessed()
    }

    // MARK: - Calls

    public func call(host: String, _ name: String, args: JSONValue = [:]) async throws -> JSONValue {
        guard !stopped else { throw RelayError.notConnected(call: name, host: host) }
        let target: Slot? = hostRoute[host] ?? slots[host].flatMap { $0.state == .open ? $0 : nil }
        guard let target, target.state == .open else {
            throw RelayError.notConnected(call: name, host: host)
        }
        return try await target.client.call(host: host, name, args: args)
    }

    // MARK: - Internal multiplexing

    private func attachCollector(_ slot: Slot) {
        slot.collector?.cancel()
        let hostId = slot.hostId
        let token = slot.token
        let client = slot.client
        let updates = client.updates
        slot.collector = Task { [weak self] in
            for await update in updates {
                guard !Task.isCancelled, let self else { break }
                guard await self.receiveSlotUpdate(hostId: hostId, token: token, client: client, update: update) else { break }
            }
        }
    }

    private func receiveSlotUpdate(hostId: String, token: UInt64, client: RelayClient, update: RelayUpdate) async -> Bool {
        guard let slot = slots[hostId], slot.token == token, slot.client === client else { return false }
        await handleSlotUpdate(slot, update)
        return true
    }

    private func handleSlotUpdate(_ slot: Slot, _ update: RelayUpdate) async {
        switch update {
        case .state(let next):
            slot.state = next
            switch next {
            case .open:
                slot.openGeneration += 1
                slot.suspended = false
            case .connecting:
                if !slot.hosts.isEmpty || slot.reportedHosts {
                    slot.hosts = []
                    slot.reportedHosts = false
                    await recomputeAndPublishHosts()
                }
            case .offline(let reason):
                slot.lastFailure = ConnectionFailure(reason: reason, at: now())
                if !slot.hosts.isEmpty || slot.reportedHosts {
                    slot.hosts = []
                    slot.reportedHosts = false
                    await recomputeAndPublishHosts()
                }
            }
            publishStatus()
            recomputeAndPublishAggregateState()

        case .hosts(let list):
            slot.hosts = list
            slot.reportedHosts = true
            await recomputeAndPublishHosts()
            publishStatus()

        case .event(let host, _, _):
            await hostPublishMutex.withLock {
                if self.hostRoute[host] === slot {
                    await self.channel.sendData(update)
                }
            }
        }
    }

    private func recomputeAndPublishHosts() async {
        await hostPublishMutex.withLock {
            guard !Task.isCancelled, !self.stopped else { return }
            var nextRoute: [String: Slot] = [:]
            var nextOpen: [String: UInt64] = [:]
            var byId: [String: HostInfo] = [:]
            var order: [String] = []

            // Direct pairings take priority over linked/proxied copies of the same host.
            for id in self.slotOrder {
                guard let slot = self.slots[id], slot.state == .open else { continue }
                for info in slot.hosts where info.id == slot.hostId {
                    nextRoute[info.id] = slot
                    nextOpen[info.id] = slot.openGeneration
                    if byId[info.id] == nil { order.append(info.id) }
                    byId[info.id] = info
                }
            }
            for id in self.slotOrder {
                guard let slot = self.slots[id], slot.state == .open else { continue }
                for info in slot.hosts where nextRoute[info.id] == nil {
                    nextRoute[info.id] = slot
                    nextOpen[info.id] = slot.openGeneration
                    if byId[info.id] == nil { order.append(info.id) }
                    byId[info.id] = info
                }
            }

            // Detect hosts that remained advertised across a direct/proxy or session switch so
            // ThreadStore drops their old Sync and fetches a fresh snapshot on the replacement
            // route. Serialized under hostPublishMutex so a full output buffer cannot interleave
            // a concurrent host-list update or event between the removal boundary and re-add list.
            // Publication state (`hostRoute`, `advertisedHosts`) only advances once the channel
            // accepts the update so a cancelled collector can never hide another computer's hosts.
            var rerouted: Set<String> = []
            for (id, nextSlot) in nextRoute {
                if let previousSlot = self.hostRoute[id],
                    previousSlot !== nextSlot || self.hostRouteOpenGeneration[id] != nextOpen[id]
                {
                    rerouted.insert(id)
                }
            }

            let merged = order.compactMap { byId[$0] }
            if !rerouted.isEmpty {
                let boundary = merged.filter { !rerouted.contains($0.id) }
                guard await self.channel.sendData(.hosts(boundary)) else { return }
                self.advertisedHosts = boundary
                for id in rerouted {
                    self.hostRoute.removeValue(forKey: id)
                    self.hostRouteOpenGeneration.removeValue(forKey: id)
                }
                guard await self.channel.sendData(.hosts(merged)) else { return }
                self.hostRoute = nextRoute
                self.hostRouteOpenGeneration = nextOpen
                self.advertisedHosts = merged
            } else if merged != self.advertisedHosts {
                guard await self.channel.sendData(.hosts(merged)) else { return }
                self.hostRoute = nextRoute
                self.hostRouteOpenGeneration = nextOpen
                self.advertisedHosts = merged
            } else {
                self.hostRoute = nextRoute
                self.hostRouteOpenGeneration = nextOpen
            }
        }
    }

    private func recomputeAndPublishAggregateState() {
        let activeSlots = slotOrder.compactMap { slots[$0] }
        let next: ConnectionState
        if activeSlots.contains(where: { $0.state == .open }) {
            next = .open
        } else if activeSlots.contains(where: { $0.state == .connecting }) {
            next = .connecting
        } else if let firstOffline = activeSlots.compactMap({ slot -> String? in
            if case .offline(let reason) = slot.state { return reason }
            return nil
        }).first {
            next = .offline(firstOffline)
        } else {
            next = .connecting
        }
        if next != aggregateState {
            aggregateState = next
            channel.sendState(next)
        }
    }

    private func publishStatus() {
        let status = Self.makeStatus(slots: slots, slotOrder: slotOrder, hostRoute: hostRoute)
        hostConnectionsContinuation.yield(status.hostConnections)
        statusContinuation.yield(status)
    }

    private static func makeStatus(
        slots: [String: Slot],
        slotOrder: [String],
        hostRoute: [String: Slot]
    ) -> MultiRelayStatus {
        var slotStates: [String: PairingConnectionStatus] = [:]
        for id in slotOrder {
            guard let slot = slots[id] else { continue }
            slotStates[id] = PairingConnectionStatus(
                state: slot.state, lastFailure: slot.lastFailure, suspended: slot.suspended)
        }
        // Populate active routes first so a host whose direct slot is offline still reports `.open`
        // while reachable through another paired computer's open proxy.
        var connections: [String: ConnectionState] = [:]
        for (hostId, slot) in hostRoute {
            connections[hostId] = slot.state
        }
        for id in slotOrder {
            guard let slot = slots[id] else { continue }
            if connections[id] == nil {
                connections[id] = slot.state
            }
        }
        let activeSlots = slotOrder.compactMap { slots[$0] }
        let settled: Set<String>?
        if !activeSlots.isEmpty && activeSlots.allSatisfy({ $0.state == .open && $0.reportedHosts }) {
            settled = Set(slots.keys).union(hostRoute.keys)
        } else {
            settled = nil
        }
        return MultiRelayStatus(slotStates: slotStates, hostConnections: connections, settledHostIds: settled)
    }
}
