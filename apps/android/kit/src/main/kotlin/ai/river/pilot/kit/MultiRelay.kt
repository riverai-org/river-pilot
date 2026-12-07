package ai.river.pilot.kit

import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.ReceiveChannel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonElement

/** Live connection status of one directly paired computer. */
data class PairingConnectionStatus(
    val state: ConnectionState = ConnectionState.Connecting,
    val lastFailure: ConnectionFailure? = null,
    val suspended: Boolean = false,
)

/**
 * Multiplexes N directly paired River Pilot computers (each with its own [DirectLink] and
 * [RelayClient]) plus an optional in-flight pairing attempt into one [RelayTransport] stream for
 * [ThreadStore].
 *
 * Every paired computer connects independently: one dropping only marks its own hosts offline in
 * the merged [RelayUpdate.Hosts] list without disturbing other open computers. When two paired
 * computers are also host-linked to each other, calls and events for a host route through its
 * direct pairing rather than a peer's proxy.
 */
class MultiRelay(
    override val url: String,
    initialPairings: List<DirectPairing>,
    private val routes: (RiverPilotAddress) -> DirectRoute,
    private val dispatcher: CoroutineDispatcher,
    private val irohIdle: (endpointId: String) -> Unit = {},
    private val timing: RelayTiming = RelayTiming(),
    private val now: () -> Long = System::currentTimeMillis,
    private val onSlotEvent:
        (
            slotToken: Long,
            hostId: String,
            event: DirectLink.Event,
            epoch: Long,
            snapshot: DirectLink.Snapshot,
        ) -> Unit =
        { _, _, _, _, _ ->
        },
    private val onPairingEvent:
        (
            slotToken: Long,
            attemptId: Long,
            event: DirectLink.Event,
            epoch: Long,
            snapshot: DirectLink.Snapshot,
        ) -> Unit =
        { _, _, _, _, _ ->
        },
) : RelayTransport {
    private val scope = CoroutineScope(SupervisorJob() + dispatcher)
    private val channel = Channel<RelayUpdate>(capacity = UPDATE_CAPACITY)
    override val updates: ReceiveChannel<RelayUpdate> = channel

    private val slotStatesFlow = MutableStateFlow<Map<String, PairingConnectionStatus>>(emptyMap())
    val slotStates: StateFlow<Map<String, PairingConnectionStatus>> = slotStatesFlow

    private val hostConnectionsFlow = MutableStateFlow<Map<String, ConnectionState>>(emptyMap())
    override val hostConnections: StateFlow<Map<String, ConnectionState>> = hostConnectionsFlow

    private val pairingConnectionFlow = MutableStateFlow<ConnectionState?>(null)
    val pairingConnection: StateFlow<ConnectionState?> = pairingConnectionFlow

    /**
     * Emits the union of paired and advertised host IDs once every paired computer is open and has
     * delivered its host list, so stale cached hosts from earlier pairings can be pruned safely.
     */
    private val settledHostIdsFlow = MutableStateFlow<Set<String>?>(null)
    val settledHostIds: StateFlow<Set<String>?> = settledHostIdsFlow

    private val nextToken = AtomicLong(0L)
    private val activeSlotTokens = ConcurrentHashMap<String, Long>()
    private val promotingEndpoints = LinkedHashSet<String>()
    @Volatile private var ownedEndpointSnapshot: Set<String> = emptySet()

    private class Slot(
        val token: Long,
        val id: String,
        var pairing: DirectPairing,
        val link: DirectLink,
        var client: RelayClient,
    ) {
        var state: ConnectionState = ConnectionState.Connecting
        var openUpdate: RelayUpdate.State? = null
        var lastFailure: ConnectionFailure? = null
        var suspended: Boolean = false
        var paused: Boolean = false
        var hosts: List<HostInfo> = emptyList()
        var reportedHosts: Boolean = false
        var collector: Job? = null
    }

    private class PairingSlot(
        val token: Long,
        val attemptId: Long,
        val endpointId: String?,
        val link: DirectLink,
        val client: RelayClient,
    ) {
        @Volatile var paired: DirectPairing? = null
        val promoted = CompletableDeferred<Slot?>()
        var state: ConnectionState = ConnectionState.Connecting
        var openUpdate: RelayUpdate.State? = null
        var collector: Job? = null
    }

    private val slots = LinkedHashMap<String, Slot>()
    private var pairingSlot: PairingSlot? = null
    private var hostRoute = LinkedHashMap<String, Slot>()
    private var hostRouteOpen = LinkedHashMap<String, RelayUpdate.State?>()
    private var advertisedHosts: List<HostInfo> = emptyList()
    private val hostPublishMutex = Mutex()
    private var aggregateState: ConnectionState = ConnectionState.Connecting
    @Volatile private var aggregateOpenUpdate: RelayUpdate.State? = null
    override val openUpdate: RelayUpdate.State?
        get() = aggregateOpenUpdate

    private var started = false
    private var stopped = false
    private var pauseDrain: Job? = null

    init {
        for (pairing in initialPairings.distinctBy { it.hostId }) {
            val slot = createSlot(pairing)
            slots[pairing.hostId] = slot
            activeSlotTokens[pairing.hostId] = slot.token
        }
        refreshOwnedEndpoints()
        publishSlotMaps()
    }

    /** Returns the monotonic token of the slot currently owning `hostId`, or null if absent. */
    fun currentSlotToken(hostId: String): Long? = activeSlotTokens[hostId]

    /**
     * Returns true if `endpointId` is currently owned by any settled slot, in-flight pairing
     * attempt, or promotion in progress (including while draining a replaced slot).
     */
    fun ownsEndpoint(endpointId: String): Boolean = endpointId in ownedEndpointSnapshot

    private fun refreshOwnedEndpoints() {
        ownedEndpointSnapshot = buildSet {
            for (slot in slots.values) slot.pairing.iroh?.endpointId?.let(::add)
            pairingSlot?.endpointId?.let(::add)
            addAll(promotingEndpoints)
        }
    }

    private fun createSlot(pairing: DirectPairing): Slot {
        val token = nextToken.incrementAndGet()
        val hostId = pairing.hostId
        lateinit var link: DirectLink
        link =
            DirectLink(
                saved = pairing,
                routes = routes,
                irohIdle = irohIdle,
                events = { event ->
                    val at = link.epoch
                    val snap = link.snapshot()
                    if (event is DirectLink.Event.Updated) {
                        scope.launch {
                            slots[hostId]
                                ?.takeIf { it.token == token }
                                ?.let { it.pairing = event.pairing }
                        }
                    } else if (event is DirectLink.Event.Suspended) {
                        scope.launch {
                            slots[hostId]
                                ?.takeIf { it.token == token }
                                ?.let {
                                    it.suspended = true
                                    publishSlotMaps()
                                }
                        }
                    }
                    onSlotEvent(token, hostId, event, at, snap)
                },
            )
        val client = RelayClient(url, link, dispatcher, timing)
        return Slot(token, hostId, pairing, link, client)
    }

    private fun attachCollector(slot: Slot) {
        slot.collector?.cancel()
        val client = slot.client
        slot.collector =
            scope.launch {
                for (update in client.updates) {
                    if (slots[slot.id] !== slot || slot.client !== client) break
                    handleSlotUpdate(slot, update)
                }
            }
    }

    private suspend fun handleSlotUpdate(slot: Slot, update: RelayUpdate) {
        when (update) {
            is RelayUpdate.State -> {
                slot.state = update.state
                when (update.state) {
                    ConnectionState.Open -> {
                        slot.openUpdate = update
                        slot.suspended = false
                    }
                    ConnectionState.Connecting -> {
                        slot.openUpdate = null
                        if (slot.hosts.isNotEmpty() || slot.reportedHosts) {
                            slot.hosts = emptyList()
                            slot.reportedHosts = false
                            recomputeAndPublishHosts()
                        }
                    }
                    is ConnectionState.Offline -> {
                        slot.openUpdate = null
                        slot.lastFailure = ConnectionFailure(update.state.reason, now())
                        if (slot.hosts.isNotEmpty() || slot.reportedHosts) {
                            slot.hosts = emptyList()
                            slot.reportedHosts = false
                            recomputeAndPublishHosts()
                        }
                    }
                }
                publishSlotMaps()
                recomputeAndPublishAggregateState()
            }
            is RelayUpdate.Hosts -> {
                slot.hosts = update.hosts
                slot.reportedHosts = true
                recomputeAndPublishHosts()
                publishSlotMaps()
            }
            is RelayUpdate.Event -> {
                hostPublishMutex.withLock {
                    if (hostRoute[update.host] === slot) {
                        channel.send(update)
                    }
                }
            }
        }
    }

    private fun publishSlotMaps() {
        slotStatesFlow.value =
            slots.mapValues { (_, slot) ->
                PairingConnectionStatus(
                    state = slot.state,
                    lastFailure = slot.lastFailure,
                    suspended = slot.suspended,
                )
            }
        val connections = LinkedHashMap<String, ConnectionState>()
        for ((hostId, slot) in hostRoute) {
            connections[hostId] = slot.state
        }
        for ((id, slot) in slots) {
            connections.putIfAbsent(id, slot.state)
        }
        hostConnectionsFlow.value = connections

        settledHostIdsFlow.value =
            if (
                slots.isNotEmpty() &&
                    slots.values.all { it.state == ConnectionState.Open && it.reportedHosts }
            ) {
                buildSet {
                    addAll(slots.keys)
                    addAll(hostRoute.keys)
                }
            } else {
                null
            }
    }

    private suspend fun recomputeAndPublishHosts() =
        hostPublishMutex.withLock {
            val nextRoute = LinkedHashMap<String, Slot>()
            val nextOpen = LinkedHashMap<String, RelayUpdate.State?>()
            val byId = LinkedHashMap<String, HostInfo>()
            // Direct pairings take priority over linked/proxied copies of the same host.
            for (slot in slots.values) {
                if (slot.state != ConnectionState.Open) continue
                for (info in slot.hosts) {
                    if (info.id == slot.id) {
                        nextRoute[info.id] = slot
                        nextOpen[info.id] = slot.openUpdate
                        byId[info.id] = info
                    }
                }
            }
            for (slot in slots.values) {
                if (slot.state != ConnectionState.Open) continue
                for (info in slot.hosts) {
                    if (info.id !in nextRoute) {
                        nextRoute[info.id] = slot
                        nextOpen[info.id] = slot.openUpdate
                        byId[info.id] = info
                    }
                }
            }
            // Detect hosts that remained advertised across a direct/proxy or session switch so
            // ThreadStore drops their old Sync and fetches a fresh snapshot on the replacement
            // route. Serialized under hostPublishMutex so a full output buffer cannot interleave
            // a concurrent host-list update between the removal boundary and the re-add list.
            val rerouted =
                nextRoute.keys.filterTo(HashSet()) { id ->
                    val previousSlot = hostRoute[id]
                    previousSlot != null &&
                        (previousSlot !== nextRoute[id] || hostRouteOpen[id] !== nextOpen[id])
                }
            hostRoute = nextRoute
            hostRouteOpen = nextOpen
            val merged = byId.values.toList()
            if (rerouted.isNotEmpty()) {
                channel.send(RelayUpdate.Hosts(merged.filterNot { it.id in rerouted }))
                advertisedHosts = merged
                channel.send(RelayUpdate.Hosts(merged))
            } else if (merged != advertisedHosts) {
                advertisedHosts = merged
                channel.send(RelayUpdate.Hosts(merged))
            }
        }

    private suspend fun recomputeAndPublishAggregateState() {
        val next =
            when {
                slots.values.any { it.state == ConnectionState.Open } -> ConnectionState.Open
                slots.values.any { it.state == ConnectionState.Connecting } ->
                    ConnectionState.Connecting
                slots.isNotEmpty() -> {
                    val reason =
                        slots.values
                            .mapNotNull { (it.state as? ConnectionState.Offline)?.reason }
                            .firstOrNull()
                            .orEmpty()
                    ConnectionState.Offline(reason)
                }
                pairingSlot != null -> pairingSlot!!.state
                else -> ConnectionState.Connecting
            }
        if (next != aggregateState) {
            aggregateState = next
            val update = RelayUpdate.State(next)
            aggregateOpenUpdate = if (next == ConnectionState.Open) update else null
            channel.send(update)
        }
    }

    override suspend fun start() =
        withContext(dispatcher) {
            if (started || stopped) return@withContext
            started = true
            for (slot in slots.values) {
                if (slot.paused) continue
                attachCollector(slot)
                slot.client.start()
            }
        }

    override suspend fun close() =
        withContext(dispatcher) {
            stopped = true
            aggregateOpenUpdate = null
            cancelPairingLocked()
            val closing = slots.values.toList()
            slots.clear()
            activeSlotTokens.clear()
            promotingEndpoints.clear()
            refreshOwnedEndpoints()
            hostRoute.clear()
            hostRouteOpen.clear()
            advertisedHosts = emptyList()
            publishSlotMaps()
            for (slot in closing) {
                slot.collector?.cancel()
                slot.client.close()
            }
            channel.close()
            scope.cancel()
        }

    /**
     * Notifies every active (non-suspended, non-paused) pairing and any active pairing attempt of a
     * network change.
     */
    override suspend fun networkSwitched(): Boolean =
        withContext(dispatcher) {
            if (stopped) return@withContext false
            var retired = false
            for (slot in slots.values) {
                if (slot.paused) continue
                slot.link.networkChanged()
                if (!slot.suspended && slot.client.networkSwitched()) retired = true
            }
            pairingSlot?.let {
                it.link.networkChanged()
                it.client.networkSwitched()
            }
            retired
        }

    /**
     * Reconnects every paired computer (clearing suspension/pause) and any active pairing attempt.
     */
    override suspend fun reconnectNow(fresh: Boolean): Boolean =
        withContext(dispatcher) {
            pauseDrain?.join()
            if (stopped) return@withContext false
            var retired = false
            for (slot in slots.values) {
                slot.suspended = false
                if (slot.paused) {
                    restartPausedSlot(slot)
                    retired = true
                } else if (slot.client.reconnectNow(fresh)) {
                    retired = true
                }
            }
            pairingSlot?.client?.reconnectNow(fresh)
            publishSlotMaps()
            recomputeAndPublishAggregateState()
            retired
        }

    /** Unsuspends and reconnects one paired computer (or all if `hostId` is not a direct slot). */
    suspend fun reconnectHost(hostId: String, fresh: Boolean = true): Boolean =
        withContext(dispatcher) {
            pauseDrain?.join()
            if (stopped) return@withContext false
            val slot = slots[hostId]
            if (slot != null) {
                slot.suspended = false
                val result =
                    if (slot.paused) {
                        restartPausedSlot(slot)
                        true
                    } else {
                        slot.client.reconnectNow(fresh)
                    }
                publishSlotMaps()
                recomputeAndPublishAggregateState()
                result
            } else {
                reconnectNow(fresh)
            }
        }

    /**
     * Pauses settled computer connections while the app is backgrounded: seals each open or
     * retiring socket and drains already-accepted frames (such as deletion events) to [ThreadStore]
     * before closing the client and releasing Iroh endpoints. Runs on [MultiRelay]'s own scope so
     * cancelling the caller (e.g. foregrounding mid-drain) cannot abandon a reader or drop buffered
     * frames; [resume] awaits the drain before replacing clients and collectors.
     */
    suspend fun pause(): Boolean {
        val job: Job =
            withContext(dispatcher) {
                if (stopped || pairingSlot != null) return@withContext null
                pauseDrain?.let { existing -> if (existing.isActive) return@withContext existing }
                val targets = slots.values.filter { !it.paused }
                if (targets.isEmpty()) return@withContext null
                for (slot in targets) slot.paused = true
                scope
                    .launch {
                        try {
                            for (slot in targets) {
                                val collector = slot.collector
                                // Seal and drain accepted frames before closing collector/endpoint.
                                slot.client.drainAndClose()
                                collector?.join()
                                slot.collector = null
                                slot.openUpdate = null
                                slot.state = ConnectionState.Connecting
                                slot.hosts = emptyList()
                                slot.reportedHosts = false
                                slot.pairing.iroh?.endpointId?.let(irohIdle)
                            }
                            if (!stopped) {
                                recomputeAndPublishHosts()
                                publishSlotMaps()
                                recomputeAndPublishAggregateState()
                            }
                        } finally {
                            if (pauseDrain === coroutineContext[Job]) pauseDrain = null
                        }
                    }
                    .also { pauseDrain = it }
            } ?: return false
        job.join()
        return true
    }

    /** Resumes paused or suspended connections when returning to the foreground. */
    suspend fun resume(fresh: Boolean = true) =
        withContext(dispatcher) {
            pauseDrain?.join()
            if (stopped) return@withContext
            var restartedAny = false
            for (slot in slots.values) {
                slot.suspended = false
                if (slot.paused) {
                    restartPausedSlot(slot)
                    restartedAny = true
                } else {
                    slot.client.reconnectNow(fresh)
                }
            }
            if (fresh) pairingSlot?.client?.reconnectNow(fresh = true)
            if (restartedAny || slots.isNotEmpty()) {
                publishSlotMaps()
                recomputeAndPublishAggregateState()
            }
        }

    private suspend fun restartPausedSlot(slot: Slot) {
        slot.paused = false
        val client = RelayClient(url, slot.link, dispatcher, timing)
        slot.client = client
        slot.state = ConnectionState.Connecting
        slot.openUpdate = null
        slot.hosts = emptyList()
        slot.reportedHosts = false
        attachCollector(slot)
        client.start()
    }

    /**
     * Starts a non-disruptive pairing attempt on its own temporary [DirectLink] and [RelayClient].
     */
    suspend fun startPairing(attemptId: Long, link: PairingLink, deviceName: String) =
        withContext(dispatcher) {
            if (stopped) return@withContext
            cancelPairingLocked()
            val token = nextToken.incrementAndGet()
            lateinit var directLink: DirectLink
            var holder: PairingSlot? = null
            directLink =
                DirectLink(
                    saved = null,
                    routes = routes,
                    irohIdle = irohIdle,
                    events = { event ->
                        val at = directLink.epoch
                        val snap = directLink.snapshot()
                        val alreadyPaired = holder?.paired
                        if (event is DirectLink.Event.Paired) {
                            holder?.paired = event.pairing
                            scope.launch {
                                val current = holder ?: return@launch
                                if (pairingSlot === current) {
                                    if (promotePairingLocked(current, event.pairing) != null) {
                                        onPairingEvent(token, attemptId, event, at, snap)
                                    }
                                }
                            }
                        } else if (alreadyPaired != null) {
                            val hostId = alreadyPaired.hostId
                            if (event is DirectLink.Event.Updated) {
                                scope.launch {
                                    slots[hostId]
                                        ?.takeIf { it.token == token }
                                        ?.let { it.pairing = event.pairing }
                                }
                            } else if (event is DirectLink.Event.Suspended) {
                                scope.launch {
                                    slots[hostId]
                                        ?.takeIf { it.token == token }
                                        ?.let {
                                            it.suspended = true
                                            publishSlotMaps()
                                        }
                                }
                            }
                            onSlotEvent(token, hostId, event, at, snap)
                        } else {
                            if (event is DirectLink.Event.PairingFailed) {
                                scope.launch {
                                    holder?.let { current ->
                                        if (pairingSlot === current) {
                                            cancelPairingLocked()
                                            if (slots.isEmpty()) recomputeAndPublishAggregateState()
                                        }
                                    }
                                }
                            }
                            onPairingEvent(token, attemptId, event, at, snap)
                        }
                    },
                )
            directLink.pair(link, deviceName)
            val client = RelayClient(url, directLink, dispatcher, timing)
            val endpointId = (link.address as? RiverPilotAddress.Iroh)?.endpointId
            val attempt = PairingSlot(token, attemptId, endpointId, directLink, client)
            holder = attempt
            pairingSlot = attempt
            refreshOwnedEndpoints()
            pairingConnectionFlow.value = ConnectionState.Connecting
            attempt.collector =
                scope.launch {
                    var promoted: Slot? = null
                    for (update in client.updates) {
                        val active = promoted
                        if (active != null) {
                            if (slots[active.id] !== active || active.client !== client) break
                            handleSlotUpdate(active, update)
                            continue
                        }
                        val welcomed = attempt.paired
                        if (welcomed != null) {
                            val slot =
                                if (pairingSlot === attempt) {
                                    val promotedSlot = promotePairingLocked(attempt, welcomed)
                                    if (promotedSlot != null) {
                                        onPairingEvent(
                                            attempt.token,
                                            attempt.attemptId,
                                            DirectLink.Event.Paired(welcomed),
                                            attempt.link.epoch,
                                            attempt.link.snapshot(),
                                        )
                                    }
                                    promotedSlot
                                } else {
                                    attempt.promoted.await()
                                }
                            if (slot == null) break
                            promoted = slot
                            handleSlotUpdate(slot, update)
                            continue
                        }
                        if (pairingSlot !== attempt) break
                        if (update is RelayUpdate.State) {
                            attempt.state = update.state
                            if (update.state == ConnectionState.Open) attempt.openUpdate = update
                            pairingConnectionFlow.value = update.state
                            if (slots.isEmpty()) recomputeAndPublishAggregateState()
                        }
                    }
                }
            client.start()
            if (slots.isEmpty()) recomputeAndPublishAggregateState()
        }

    /** Cancels any pairing attempt in flight without affecting already-paired computers. */
    suspend fun cancelPairing() =
        withContext(dispatcher) {
            cancelPairingLocked()
            if (slots.isEmpty()) recomputeAndPublishAggregateState()
        }

    private suspend fun cancelPairingLocked() {
        val current = pairingSlot ?: return
        pairingSlot = null
        refreshOwnedEndpoints()
        pairingConnectionFlow.value = null
        current.promoted.complete(null)
        current.collector?.cancel()
        current.link.cancelPairing()
        current.client.close()
    }

    /**
     * Promotes a newly welcomed [PairingSlot] into [slots] without tearing down its open socket or
     * interrupting its update collector. If an existing slot for the same `hostId` is being
     * replaced (re-pairing), its active slot token advances immediately so late revocations from
     * the old slot are ignored, while the old slot remains eligible to forward buffered frames
     * until its connection and collector finish draining. Endpoint ownership is preserved across
     * promotion so concurrent cancellation/cleanup can never tear down the replacement endpoint.
     */
    private suspend fun promotePairingLocked(attempt: PairingSlot, welcomed: DirectPairing): Slot? {
        val promotedEndpoint = welcomed.iroh?.endpointId ?: attempt.endpointId
        if (promotedEndpoint != null) promotingEndpoints.add(promotedEndpoint)
        pairingSlot = null
        refreshOwnedEndpoints()
        pairingConnectionFlow.value = null

        val hostId = welcomed.hostId
        activeSlotTokens[hostId] = attempt.token
        try {
            pauseDrain?.join()
            if (stopped) {
                attempt.promoted.complete(null)
                return null
            }

            val previous = slots[hostId]
            if (previous != null) {
                val prevCollector = previous.collector
                previous.client.drainAndClose()
                prevCollector?.join()
                previous.collector = null
                if (stopped) {
                    attempt.promoted.complete(null)
                    return null
                }
                if (slots[hostId] === previous) slots.remove(hostId)
            }

            val promoted =
                Slot(attempt.token, hostId, welcomed, attempt.link, attempt.client).apply {
                    state = attempt.state
                    openUpdate = attempt.openUpdate
                    collector = attempt.collector
                }
            slots[hostId] = promoted
            activeSlotTokens[hostId] = promoted.token
            if (promotedEndpoint != null) promotingEndpoints.remove(promotedEndpoint)
            refreshOwnedEndpoints()
            attempt.promoted.complete(promoted)
            recomputeAndPublishHosts()
            publishSlotMaps()
            recomputeAndPublishAggregateState()
            return promoted
        } finally {
            if (promotedEndpoint != null && promotingEndpoints.remove(promotedEndpoint)) {
                refreshOwnedEndpoints()
            }
        }
    }

    /**
     * Removes one paired computer, closing its connection and removing its advertised hosts. When
     * `expectedToken` is supplied, only removes the slot if it still matches that token so a late
     * callback from an old slot can never tear down a replacement pairing.
     */
    suspend fun removePairing(hostId: String, expectedToken: Long? = null) =
        withContext(dispatcher) {
            pauseDrain?.join()
            val current = slots[hostId] ?: return@withContext
            if (expectedToken != null && current.token != expectedToken) return@withContext
            slots.remove(hostId)
            activeSlotTokens.remove(hostId, current.token)
            refreshOwnedEndpoints()
            current.collector?.cancel()
            current.link.forget()
            current.client.close()
            recomputeAndPublishHosts()
            publishSlotMaps()
            recomputeAndPublishAggregateState()
        }

    /**
     * Endpoint IDs currently active in any pairing attempt or non-paused slot (must not be released
     * during background pause).
     */
    fun activePairingEndpoints(): Set<String> = pairingSlot?.endpointId?.let(::setOf).orEmpty()

    override suspend fun call(host: String, name: String, args: JsonElement): JsonElement =
        callOn(host, name, args, on = null)

    override suspend fun callOn(
        host: String,
        name: String,
        args: JsonElement,
        on: RelayUpdate.State?,
    ): JsonElement {
        val target =
            withContext(dispatcher) {
                if (stopped) throw RelayError.NotConnected(name, host)
                if (on != null && on !== aggregateOpenUpdate) {
                    throw RelayError.NotConnected(name, host)
                }
                val slot =
                    hostRoute[host] ?: slots[host]?.takeIf { it.state == ConnectionState.Open }
                if (slot == null || slot.state != ConnectionState.Open) {
                    throw RelayError.NotConnected(name, host)
                }
                slot to slot.openUpdate
            }
        return target.first.client.callOn(
            host,
            name,
            args,
            on = if (on != null) target.second else null,
        )
    }

    private companion object {
        const val UPDATE_CAPACITY = 32
    }
}
