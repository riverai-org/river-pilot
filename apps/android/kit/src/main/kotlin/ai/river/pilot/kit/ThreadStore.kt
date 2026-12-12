package ai.river.pilot.kit

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.mapNotNull
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import java.io.File
import java.time.Instant
import java.time.temporal.ChronoUnit
import java.util.UUID

/** One River Pilot host as the phone sees it. */
data class HostState(
    val id: String,
    val name: String,
    val online: Boolean,
    val lastSeen: Long,
    val snapshot: Snapshot? = null,
    val warps: List<Warp> = emptyList(),
    /** The GitHub URL of each thread's workspace, by thread ID, once the host has resolved it. */
    val repoUrls: Map<String, String> = emptyMap(),
    val questionBatches: Boolean = false,
    /** The host resolves a question batch without answering it. */
    val questionDismiss: Boolean = false,
    /** The host serves `turns`, `items` and `body`: messages load as rows, without tool output. */
    val turns: Boolean = false,
    val error: String? = null,
    /** Counts successful snapshots; a transcript loaded under an older generation is reloaded. */
    val syncGeneration: Int = 0,
    /** A snapshot is on its way: what the phone shows for this host may be behind. */
    val syncing: Boolean = false,
) {
    /** This host's latest snapshot has been confirmed on the current connection. */
    val hasCurrentSnapshot: Boolean get() = online && !syncing && error == null && syncGeneration > 0 && snapshot != null

    /**
     * Whether the host sent thread `id`'s row. A thread known only by its retired title has a row
     * made up here, with no model, effort or context window: nothing to change its settings from.
     */
    fun hasRow(id: String): Boolean = snapshot?.hasRow(id) == true

    /** A retired, read, idle thread may be represented by just its title in the snapshot. */
    fun thread(id: String): RiverPilotThread? =
        snapshot?.threadById(id)
            ?: snapshot?.sidebarById(id)?.thread
            ?: snapshot?.retiredTitles?.get(id)?.let { title ->
                RiverPilotThread(
                    id = id,
                    title = title,
                    cwd = "",
                    model = "",
                    placement = Placement.Retired,
                    position = 0,
                    status = ThreadStatus.Idle,
                    unread = false,
                )
            }
}

/**
 * The host that owns thread `id`: the one whose snapshot has it as its own, else the owner a
 * sidebar names, else `fallback`.
 */
fun List<HostState>.owner(
    id: String,
    fallback: String,
): String =
    firstOrNull { host -> host.snapshot?.owned?.contains(id) == true }?.id
        ?: firstNotNullOfOrNull { host -> host.snapshot?.sidebarById(id)?.host }
        ?: fallback

/** The title of thread `id` across all connected hosts and sidebars, or null when unknown. */
fun List<HostState>.threadTitle(id: String): String? =
    firstNotNullOfOrNull { host -> host.snapshot?.titles?.get(id) }
        ?: firstNotNullOfOrNull { host -> host.snapshot?.sidebarById(id)?.title }

/**
 * One thread's loaded transcript, and the window of its entries the conversation renders (`shown`):
 * newest [WINDOW] entries widened to hold `scrollAnchor`, `revealEarlier()`, or `showFrom()`.
 */
data class TranscriptState(
    val items: List<Item> = emptyList(),
    val entries: List<TranscriptEntry> = emptyList(),
    val loaded: Boolean = false,
    val loading: Boolean = false,
    val before: Long? = null,
    val error: String? = null,
    val generation: Int = -1,
    val scrollAnchor: TranscriptAnchor? = null,
    /**
     * The last "Load earlier" reached its limit having found only tool calls and reasoning: they
     * joined the "Working" row, no row was added, and older history remains.
     */
    val earlierWorkOnly: Boolean = false,
    /** Oldest sequenced entry seq pinned by explicit reveal/loadEarlier/seek; null means dynamically follow the newest [WINDOW] entries. */
    val floor: Long? = null,
) {
    private val entrySeqs: LongArray by lazy(LazyThreadSafetyMode.PUBLICATION) {
        val byId = if (entries.isEmpty()) emptyMap() else items.associateBy { it.id }
        LongArray(entries.size) { index ->
            when (val entry = entries[index]) {
                is TranscriptEntry.Message -> entry.item.seq ?: Long.MAX_VALUE
                is TranscriptEntry.Work ->
                    entry.itemIds.asReversed().firstNotNullOfOrNull { byId[it]?.seq } ?: Long.MAX_VALUE
            }
        }
    }

    private val shownStart: Int by lazy(LazyThreadSafetyMode.PUBLICATION) {
        if (entries.isEmpty()) return@lazy 0
        var start =
            if (floor == null) {
                (entries.size - WINDOW).coerceAtLeast(0)
            } else {
                var i = entries.size
                while (i > 0 && entrySeqs[i - 1] >= floor) i--
                i
            }
        val anchorId = scrollAnchor?.entryId
        if (anchorId != null && start > 0) {
            for (i in start - 1 downTo 0) {
                if (entries[i].id == anchorId) {
                    start = i
                    break
                }
            }
        }
        start
    }

    /** The newest slice of [entries] the conversation renders. */
    val shown: List<TranscriptEntry> by lazy(LazyThreadSafetyMode.PUBLICATION) {
        if (shownStart == 0) entries else entries.subList(shownStart, entries.size)
    }

    /** Whether loaded entries lie above [shown]. */
    val hidesEarlier: Boolean get() = shownStart > 0

    fun withItems(next: List<Item>): TranscriptState =
        copy(items = next, entries = TranscriptEntry.blocks(next))

    /** Widens [shown] to reveal up to [WINDOW] earlier already-loaded entries. */
    fun revealEarlier(): TranscriptState {
        if (!hidesEarlier) return this
        val nextStart = (shownStart - WINDOW).coerceAtLeast(0)
        val nextFloor = if (nextStart == 0) Long.MIN_VALUE else sequencedFloorAtOrBefore(entrySeqs, nextStart) ?: Long.MIN_VALUE
        return copy(floor = nextFloor)
    }

    /** Pins [floor] at the current [shown] start so incoming messages cannot advance the window while reading away from bottom. */
    fun pinCurrentWindow(): TranscriptState {
        if (floor != null || entries.isEmpty()) return this
        val pinnedFloor = if (shownStart == 0) Long.MIN_VALUE else sequencedFloorAtOrBefore(entrySeqs, shownStart) ?: Long.MIN_VALUE
        return copy(floor = pinnedFloor)
    }

    /** Returns [shown] to dynamically tracking the newest [WINDOW] entries when following the bottom. */
    fun pinToNewest(): TranscriptState = if (floor == null) this else copy(floor = null)

    /** Widens [shown] to include every entry at or after [seq]. */
    fun showFrom(seq: Long): TranscriptState {
        if (seq == Long.MAX_VALUE) return this
        val nextFloor = minOf(floor ?: seq, seq)
        return if (nextFloor == floor) this else copy(floor = nextFloor)
    }

    override fun equals(other: Any?): Boolean {
        if (this === other) return true
        if (other !is TranscriptState) return false
        if (loaded != other.loaded ||
            loading != other.loading ||
            before != other.before ||
            error != other.error ||
            generation != other.generation ||
            scrollAnchor != other.scrollAnchor ||
            earlierWorkOnly != other.earlierWorkOnly ||
            floor != other.floor
        ) {
            return false
        }
        return (items === other.items || items == other.items) &&
            (entries === other.entries || entries == other.entries)
    }

    override fun hashCode(): Int {
        var result = items.hashCode()
        result = 31 * result + entries.hashCode()
        result = 31 * result + loaded.hashCode()
        result = 31 * result + loading.hashCode()
        result = 31 * result + (before?.hashCode() ?: 0)
        result = 31 * result + (error?.hashCode() ?: 0)
        result = 31 * result + generation
        result = 31 * result + (scrollAnchor?.hashCode() ?: 0)
        result = 31 * result + earlierWorkOnly.hashCode()
        result = 31 * result + (floor?.hashCode() ?: 0)
        return result
    }

    companion object {
        /** Entries shown when pinned to the newest, and added per reveal. */
        const val WINDOW = 100

        internal val Empty = TranscriptState()

        private fun sequencedFloorAtOrBefore(seqs: LongArray, index: Int): Long? {
            var i = index.coerceAtMost(seqs.lastIndex)
            while (i >= 0) {
                if (seqs[i] < Long.MAX_VALUE) return seqs[i]
                i--
            }
            return null
        }
    }
}

sealed class StoreError(message: String) : Exception(message) {
    class HostNotReady : StoreError("Wait for the desktop host to reconnect before answering.")

    class TimedOut : StoreError("timed out")

    class BatchesUnsupported : StoreError("Update River Pilot on the desktop host to answer question batches.")

    class DismissUnsupported : StoreError("Update River Pilot on the desktop host to close questions without answering.")

    class DashboardUnsupported : StoreError("Update River Pilot on the desktop host to see its pull requests and history.")

    class WrongThread(got: String, wanted: String) : StoreError("Transcript page for $got does not belong to $wanted")

    class InvalidTranscriptCursor(next: Long, previous: Long) :
        StoreError("Transcript cursor $next did not advance before $previous")

    class BodyChanged(item: String) : StoreError("The text of item $item changed while it was read")

    class WorkTooLong(from: Long, through: Long) :
        StoreError("The items from $from through $through did not fit in ${TranscriptReader.WORK_PAGE_LIMIT} pages")

    class AttachmentTooLarge(name: String) :
        StoreError("$name is over 8 MB, the most a phone can attach.")

    class VisibleHistoryLimit :
        StoreError("The visible history could not be refreshed within 20 pages or 8 MiB; cached messages were kept.")
}

/**
 * Everything the UI renders: connection, hosts and their snapshots,
 * transcripts, and sends in flight. Drives `RelayClient`. A port of the iOS
 * `ThreadStore`: the same calls, in the same order, with the same caches.
 *
 * Every field is read and written on `scope`'s dispatcher, which must run one
 * task at a time (the main thread in the app). Payloads are decoded on `work`.
 *
 * Unlike iOS, it also loads messages before they are opened: after each
 * snapshot it refreshes the cached transcripts and loads up to
 * `prefetchLimit` threads per host that wait on the user, are unread, or are
 * busy, and it loads a thread when an event makes it one of those. Prefetched
 * transcripts are cached like closed ones, in memory only, and evicted first.
 */
/** How a search for an earlier message ended. */
enum class Sought {
    /** The conversation holds it now. */
    Found,

    /** The thread's history does not hold it. */
    Unfound,

    /** The search gave up; it may be begun again. */
    Stopped,
}

class ThreadStore(
    private val relay: RelayTransport,
    private val scope: CoroutineScope,
    private val work: CoroutineDispatcher,
    private val now: () -> Long = System::currentTimeMillis,
    private val prefetchLimit: Int = PREFETCH_LIMIT,
    storageDirectory: File? = null,
    private val isMetered: () -> Boolean = { false },
) {
    private val connectionFlow = MutableStateFlow<ConnectionState>(ConnectionState.Connecting)
    // A queued Hosts update belongs to its preceding Open, even after the connection is replaced.
    private var observedConnection = RelayUpdate.State(ConnectionState.Connecting)
    private val hostsFlow = MutableStateFlow<List<HostState>>(emptyList())
    private val cacheRestoredFlow = MutableStateFlow(storageDirectory == null)
    private val transcriptsFlow = MutableStateFlow<Map<ThreadKey, TranscriptState>>(emptyMap())
    private val pendingFlow = MutableStateFlow<Map<ThreadKey, List<PendingSend>>>(emptyMap())
    private val revisionFlow = MutableStateFlow(0)

    val connection: StateFlow<ConnectionState> = connectionFlow
    val hostConnections: StateFlow<Map<String, ConnectionState>> get() = relay.hostConnections
    val hosts: StateFlow<List<HostState>> = hostsFlow
    val cacheRestored: StateFlow<Boolean> = cacheRestoredFlow
    val transcripts: StateFlow<Map<ThreadKey, TranscriptState>> = transcriptsFlow
    val pending: StateFlow<Map<ThreadKey, List<PendingSend>>> = pendingFlow

    val approvals = ApprovalSubmissions(this, scope)

    private val needsFlow = MutableStateFlow<Map<String, NeedsList>>(emptyMap())
    private val needsLoading = HashSet<String>()
    private val needsStale = HashSet<String>()
    private val needsCurrentFlow = MutableStateFlow<Set<String>>(emptySet())

    /** Hosts whose Needs you list has answered the latest change on the current connection. */
    val needsCurrent: StateFlow<Set<String>> = needsCurrentFlow

    /** Each host's Needs you list, by host ID, for a host that serves `needs`. */
    val needs: StateFlow<Map<String, NeedsList>> = needsFlow

    private val queuedChangesFlow = MutableStateFlow<Map<String, QueuedChange>>(emptyMap())
    private val queuedJobs = HashMap<String, Job>()
    private val attachmentUploads = Mutex()

    /** A queued message this phone opened for editing on `host`. `closed`: its editor is gone and the release is owed. */
    private class EditorHold(val host: String, val thread: String, var closed: Boolean = false)

    private val editorHolds = HashMap<String, EditorHold>()

    /** The Send now, Delete or edit in flight for each queued message, by the message's id. */
    val queuedChanges: StateFlow<Map<String, QueuedChange>> = queuedChangesFlow
    val dashboardRevision: StateFlow<Int> = revisionFlow
    val error = MutableStateFlow<String?>(null)

    private val lastFailureFlow = MutableStateFlow<ConnectionFailure?>(null)

    /** Why the connection last failed, and when; kept after it recovers. */
    val lastFailure: StateFlow<ConnectionFailure?> = lastFailureFlow

    private val syncs = HashMap<String, Sync>()
    private val loads = HashMap<ThreadKey, TranscriptLoad>()
    private val activeTranscripts = HashSet<ThreadKey>()
    private val cachedOrder = ArrayList<ThreadKey>()
    private val workDetailAnchors = HashMap<Pair<ThreadKey, String>, String>()
    private val cachedBytes = HashMap<ThreadKey, Int>()
    private val deferredReloads = HashSet<ThreadKey>()
    private val bufferedTranscriptEvents = HashMap<ThreadKey, MutableList<RuntimeEvent>>()
    private val confirmedQueuesFlow = MutableStateFlow(ConfirmedQueues())
    val confirmedQueues: StateFlow<ConfirmedQueues> = confirmedQueuesFlow
    private val deletedThreads get() = confirmedQueuesFlow.value.deletedThreads

    private val cutFailuresFlow = MutableStateFlow<Set<String>>(emptySet())

    /** The items whose text is cut short because reading the rest failed; `readWholeText` tries again. */
    val cutFailures: StateFlow<Set<String>> = cutFailuresFlow

    /** The reads of whole texts in flight, by thread and item; a transcript that goes takes its reads with it. */
    private val textReads = HashMap<ThreadKey, HashMap<String, Job>>()
    private val reader = TranscriptReader(relay, work)
    private val bodyGate = Semaphore(BODY_CALLS)

    /** Hosts whose reload `resyncSettled` put off until their transcripts have loaded. */
    private val unsettled = HashSet<String>()
    private var pump: Job? = null
    private val storage = storageDirectory?.let { PhoneStorage(it, relay.url) }
    private val changedSidebars = mutableMapOf<String, HostState>()
    private val changedConversations = mutableMapOf<ThreadKey, TranscriptState?>()
    private var cacheWriter: Job? = null
    private val cacheAccess = Mutex()
    private var cacheGeneration = 0L
    private val outbox: SendOutbox? = storage?.let {
        SendOutbox(it, pendingFlow, { key, sends -> setPending(key, sends) }, ::host,
            { id -> connectionFlow.value == ConnectionState.Open && host(id)?.online == true && syncs[id]?.ready == true },
            relay, scope, work, now, { error.value = it })
    }

    /** Coalesce streaming changes; encoding and filesystem work run on the worker dispatcher. */
    private fun scheduleCache() {
        val disk = storage ?: return
        if (cacheWriter?.isActive == true) return
        cacheWriter = scope.launch {
            while (changedSidebars.isNotEmpty() || changedConversations.isNotEmpty()) {
                delay(500)
                val generation = cacheGeneration
                val sidebars = changedSidebars.values.toList()
                changedSidebars.clear()
                val conversations = changedConversations.toMap()
                changedConversations.clear()
                try {
                    cacheAccess.withLock {
                        if (generation == cacheGeneration) withContext(work) {
                            sidebars.forEach(disk::saveSidebar)
                            conversations.forEach { (key, state) -> disk.saveConversation(key, state) }
                        }
                    }
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (failure: Exception) {
                    error.value = "Could not update the saved cache: ${failure.message}"
                }
            }
        }
    }

    suspend fun savedCacheBytes(): Long {
        val disk = storage ?: return 0
        return cacheAccess.withLock { withContext(work) { disk.cacheBytes() } }
    }

    /** Keep live data and unsent commands; discard previews loaded from disk and queued old writes. */
    suspend fun clearSavedCache() {
        val disk = storage ?: return
        cacheGeneration++
        changedSidebars.clear()
        changedConversations.clear()
        hostsFlow.value = hostsFlow.value.map { host ->
            if (host.syncGeneration == 0 && host.snapshot != null) host.copy(snapshot = null, warps = emptyList(), repoUrls = emptyMap())
            else host
        }
        for ((key, transcript) in transcriptsFlow.value) if (transcript.generation < 0 && !transcript.loading) dropCached(key)
        cacheAccess.withLock { withContext(work) { disk.clearCache() } }
    }

    /**
     * Removes forgotten or obsolete hosts from in-memory state and disk cache immediately.
     * Unsent outbox entries are left untouched.
     */
    fun forgetHosts(ids: Set<String>) {
        if (ids.isEmpty()) return
        for (id in ids) {
            syncs.remove(id)
            unsettled.remove(id)
            needsLoading.remove(id)
            needsStale.remove(id)
            changedSidebars.remove(id)
            confirmedQueuesFlow.value = confirmedQueuesFlow.value.disconnected(id)
        }
        needsCurrentFlow.value -= ids
        needsFlow.value = needsFlow.value.filterKeys { it !in ids }
        hostsFlow.value = hostsFlow.value.filterNot { it.id in ids }
        for (key in loads.keys.toList()) if (key.host in ids) cancelTranscriptLoad(key)
        for (key in activeTranscripts.toList()) if (key.host in ids) activeTranscripts.remove(key)
        for (key in transcriptsFlow.value.keys.toList()) {
            if (key.host in ids) {
                changedConversations.remove(key)
                deferredReloads.remove(key)
                bufferedTranscriptEvents.remove(key)
                dropCached(key)
            }
        }
        val disk = storage ?: return
        scope.launch {
            cacheAccess.withLock {
                withContext(work) {
                    for (id in ids) disk.deleteHostCache(id)
                }
            }
        }
    }

    /**
     * Drops cached offline hosts that have never synced in this session and are neither in
     * `keepHostIds` nor currently online (e.g. leftovers from an earlier single-pairing cache).
     */
    fun pruneUnownedCachedHosts(keepHostIds: Set<String>) {
        val stale =
            hostsFlow.value
                .filter { !it.online && it.syncGeneration == 0 && it.id !in keepHostIds }
                .mapTo(HashSet()) { it.id }
        if (stale.isNotEmpty()) forgetHosts(stale)
    }

    private class TranscriptLoad {
        var job: Job? = null
        var stagedItems: List<Item> = emptyList()
        var stagedBytes = 0
        var pinnedToNewest = false
    }

    private class Sync(val connection: RelayUpdate.State) {
        var ready = false
        val buffered = ArrayList<RuntimeEvent>()
        var warps: List<Warp>? = null
        var repoUrls: Map<String, String>? = null
    }

    /** Starts the client and applies its updates for as long as `scope` lives. */
    fun start() {
        if (pump != null) return
        pump =
            scope.launch {
                // The relay buffers frames while the first cached view is read.
                relay.start()
                storage?.let { disk ->
                    outbox?.restore()
                    try {
                        val generation = cacheGeneration
                        val cache = cacheAccess.withLock { withContext(work) { disk.readCache() } }
                        if (generation == cacheGeneration) {
                            hostsFlow.value = cache.hosts
                            transcriptsFlow.value = cache.transcripts
                            for (key in cache.transcripts.keys.toList().asReversed()) cacheReleasedTranscript(key)
                        }
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (failure: Exception) {
                        error.value = "Could not read the saved cache: ${failure.message}"
                    } finally {
                        cacheRestoredFlow.value = true
                    }
                }
                cacheRestoredFlow.value = true
                for (update in relay.updates) apply(update)
            }
    }

    fun reconnectNow(fresh: Boolean = false) {
        scope.launch { relay.reconnectNow(fresh) }
    }

    /** The phone switched network: see [RelayClient.networkSwitched]. */
    fun networkSwitched() {
        scope.launch { relay.networkSwitched() }
    }

    /** Reloads every online host's snapshot; on foreground, in case events were missed while suspended. */
    fun resync(host: String? = null) {
        for (state in hostsFlow.value) {
            if (state.online && (host == null || state.id == host)) sync(state.id)
        }
    }

    /**
     * Reloads the snapshot of each online host without discarding work on its way: a host whose
     * snapshot is loading is left alone, and one with a transcript loading is reloaded when that
     * has finished. A new snapshot would discard the first's answer and start the second again.
     */
    fun resyncSettled() {
        for (state in hostsFlow.value) {
            if (!state.online || state.syncing) continue
            // A thread's own load does not bring the host up to date, so the reload waits for it and is not dropped.
            if (loads.keys.any { it.host == state.id }) unsettled.add(state.id) else sync(state.id)
        }
    }

    /** Reloads a host `resyncSettled` left for later, once the last of its transcripts has loaded. */
    private fun settle(id: String) {
        if (id !in unsettled || loads.keys.any { it.host == id }) return
        unsettled.remove(id)
        val host = host(id) ?: return
        if (host.online && !host.syncing) sync(id)
    }

    /**
     * A reader's request to look again at `key`: probes the connection and reloads the thread's
     * host. A check already running is left to finish, since a new snapshot would discard its
     * answer and restart the thread's messages; repeated requests would then never complete.
     */
    fun refresh(key: ThreadKey) {
        reconnectNow()
        if (currentSyncStatus(key) != ThreadSyncStatus.Checking) resync(key.host)
    }

    fun host(id: String): HostState? = hostsFlow.value.firstOrNull { it.id == id }

    fun isDeleted(thread: String): Boolean = thread in deletedThreads

    internal fun apply(update: RelayUpdate) {
        when (update) {
            is RelayUpdate.State -> {
                observedConnection = update
                if (connectionFlow.value == ConnectionState.Open && update.state != ConnectionState.Open) {
                    val at = now()
                    hostsFlow.value =
                        hostsFlow.value.map { if (it.online) it.copy(online = false, lastSeen = at, syncing = false) else it }
                    syncs.clear()
                    confirmedQueuesFlow.value = confirmedQueuesFlow.value.disconnected()
                    needsCurrentFlow.value = emptySet()
                    unsettled.clear()
                    for (key in loads.keys.toList()) cancelTranscriptLoad(key)
                }
                (update.state as? ConnectionState.Offline)?.let { lastFailureFlow.value = ConnectionFailure(it.reason, now()) }
                connectionFlow.value = update.state
            }
            is RelayUpdate.Hosts -> {
                val online = update.hosts.associateByFirst { it.id }
                val known = hostsFlow.value.mapTo(HashSet()) { it.id }
                val at = now()
                val lost = ArrayList<String>()
                hostsFlow.value =
                    hostsFlow.value.map { host ->
                        val info = online[host.id]
                        when {
                            info != null -> host.copy(name = info.name, online = true)
                            host.online -> {
                                lost.add(host.id)
                                host.copy(online = false, lastSeen = at, syncing = false)
                            }
                            else -> host
                        }
                    } + update.hosts.filter { it.id !in known }.map { HostState(it.id, it.name, online = true, lastSeen = at) }
                for (id in lost) {
                    syncs.remove(id)
                    confirmedQueuesFlow.value = confirmedQueuesFlow.value.disconnected(id)
                    needsCurrentFlow.value -= id
                    for (key in loads.keys.toList()) if (key.host == id) cancelTranscriptLoad(key)
                }
                for (info in update.hosts) if (syncs[info.id] == null) sync(info.id)
            }
            is RelayUpdate.Event -> receive(update.host, update.event, update.payload, update.decoded)
        }
    }

    private fun receive(
        id: String,
        event: String,
        payload: JsonElement,
        decoded: DecodedPayload? = null,
    ) {
        if (event == "river-pilot-changed") {
            revisionFlow.value += 1
            return
        }
        val sync = syncs[id]
        if (event != "river-pilot-event") {
            if (sync == null) return
            when (event) {
                "river-pilot-warps" -> {
                    val warps = (decoded as? DecodedPayload.Warps)?.warps ?: runCatching { payload.decode<List<Warp>>() }.getOrNull() ?: return
                    if (sync.ready) update(id) { it.copy(warps = warps) } else sync.warps = warps
                }
                "river-pilot-needs-changed" -> loadNeeds(id)
                "river-pilot-repo-urls" -> {
                    val urls = (decoded as? DecodedPayload.RepoUrls)?.urls ?: runCatching { payload.decode<Map<String, String>>() }.getOrNull() ?: return
                    if (sync.ready) update(id) { it.copy(repoUrls = urls) } else sync.repoUrls = urls
                }
            }
            return
        }
        // A reconnect can reject a listed host's snapshot before we consume its final deletions.
        if (sync == null && host(id)?.online != true) return
        var runtime = (decoded as? DecodedPayload.Event)?.event ?: runCatching { payload.decode<RuntimeEvent>() }.getOrNull() ?: return
        if (runtime.kind == "threadDeleted" && runtime.deleted == true) deleteThread(runtime.threadId)
        for (row in runtime.sidebar.orEmpty()) if (row.deleted == true) deleteThread(row.id)
        if (sync == null) return
        if (runtime.kind == "notification") runtime = runtime.copy(item = runtime.item?.copy(notification = true))
        runtime =
            runtime.copy(
                outstandingRequests =
                    runtime.outstandingRequests?.filter { it.callerId !in deletedThreads && it.threadId !in deletedThreads },
                sidebar = runtime.sidebar?.map { if (it.id in deletedThreads) SidebarUpdate(it.id, deleted = true) else it },
            )
        if (runtime.threadId in deletedThreads) {
            runtime =
                RuntimeEvent(
                    kind = "threadDeleted",
                    threadId = runtime.threadId,
                    outstandingRequests = runtime.outstandingRequests,
                    deleted = true,
                )
        }
        applyTranscript(id, runtime)
        if (!sync.ready) {
            sync.buffered.add(runtime)
            return
        }
        val setupCleared = runtime.thread?.let { it.setup == null && host(id)?.thread(it.id)?.setup != null } ?: false
        val before = host(id)
        update(id) { host -> host.copy(snapshot = host.snapshot?.let { SnapshotReducer.applyMetadata(it, runtime) }) }
        if (runtime.queued != null || runtime.thread != null || runtime.kind == "threadDeleted") {
            confirmedQueuesFlow.value = confirmedQueuesFlow.value.event(id, runtime, host(id)?.snapshot)
        }
        val key = ThreadKey(id, runtime.threadId)
        if (setupCleared) reloadTranscript(key)
        prunePending(key)
        if (runtime.thread != null && key in pendingFlow.value) outbox?.drain(key)
        val after = host(id)
        if (after != null && wantsPrefetch(after, key.thread) && (before == null || !wantsPrefetch(before, key.thread))) {
            prefetch(after, key)
        }
    }

    private fun deleteThread(id: String) {
        if (id in deletedThreads) return
        confirmedQueuesFlow.value = confirmedQueuesFlow.value.deleted(id)
        val deletion = tombstone(id)
        for (host in hostsFlow.value) update(host.id) { current ->
            current.copy(snapshot = current.snapshot?.let { SnapshotReducer.applyMetadata(it, deletion) })
        }
        val keys = transcriptsFlow.value.keys + loads.keys + pendingFlow.value.keys
        for (key in keys) if (key.thread == id) applyTranscript(key.host, deletion)
    }

    private fun tombstone(thread: String) = RuntimeEvent(kind = "threadDeleted", threadId = thread, deleted = true)

    private fun reloadTranscript(key: ThreadKey) {
        val current = transcriptsFlow.value[key] ?: return
        if (loads[key] != null) {
            deferredReloads.add(key)
            return
        }
        val host = host(key.host) ?: return
        if (!current.loaded || !host.online || syncs[key.host]?.ready != true) return
        load(key, current, before = null, generation = host.syncGeneration)
    }

    private fun update(
        id: String,
        change: (HostState) -> HostState,
    ) {
        val current = hostsFlow.value
        val index = current.indexOfFirst { it.id == id }
        if (index < 0) return
        val next = change(current[index])
        if (next != current[index]) {
            hostsFlow.value = current.toMutableList().also { it[index] = next }
            if (next.snapshot !== current[index].snapshot || next.syncGeneration != current[index].syncGeneration) approvals.reconcile(next)
            if (storage != null && next.snapshot != null &&
                (next.snapshot !== current[index].snapshot || next.warps !== current[index].warps || next.repoUrls !== current[index].repoUrls)
            ) {
                changedSidebars[id] = next
                scheduleCache()
            }
        }
    }

    private fun setTranscript(
        key: ThreadKey,
        state: TranscriptState?,
    ) {
        if (state == null) {
            textReads.remove(key)?.values?.toList()?.forEach { it.cancel() }
        }
        val previous = transcriptsFlow.value[key]
        transcriptsFlow.value = if (state == null) transcriptsFlow.value - key else transcriptsFlow.value + (key to state)
        if (storage != null && key in activeTranscripts && state?.loaded == true &&
            (previous?.loaded != true || previous.items !== state.items)
        ) {
            changedConversations[key] = state
            scheduleCache()
        }
    }

    private fun setPending(
        key: ThreadKey,
        sends: List<PendingSend>,
        persist: Boolean = true,
    ): Job? {
        val previous = pendingFlow.value[key].orEmpty()
        pendingFlow.value = if (sends.isEmpty()) pendingFlow.value - key else pendingFlow.value + (key to sends)
        return if (persist && outbox != null && (sends.any { it.commandId != null } || previous.any { it.commandId != null })) outbox.changed(key) else null
    }

    private fun sync(id: String) {
        confirmedQueuesFlow.value = confirmedQueuesFlow.value.disconnected(id)
        needsCurrentFlow.value -= id
        unsettled.remove(id)
        val entry = Sync(observedConnection)
        syncs[id] = entry
        update(id) { it.copy(error = null, syncing = true) }
        scope.launch {
            try {
                // Retired threads with nothing open come as titles, without their rows, edits or repositories.
                val result = relay.callOn(id, "snapshot", buildJsonObject { put("retired", false) }, on = entry.connection)
                if (syncs[id] !== entry) return@launch
                val (decoded, queues) = withContext(work) {
                    val snapshot = result.decode<Snapshot>()
                    snapshot to ConfirmedQueues.HostQueues(snapshot)
                }
                if (syncs[id] !== entry) return@launch
                var snapshot = entry.buffered.fold(decoded, SnapshotReducer::applyMetadata)
                for (thread in deletedThreads) snapshot = SnapshotReducer.applyMetadata(snapshot, tombstone(thread))
                entry.ready = true
                confirmedQueuesFlow.value = confirmedQueuesFlow.value.snapshot(id, queues, snapshot, entry.buffered)
                entry.buffered.clear()
                update(id) { host ->
                    host.copy(
                        snapshot = snapshot,
                        questionBatches = snapshot.capabilities?.questionBatches == true,
                        questionDismiss = snapshot.capabilities?.questionDismiss == true,
                        turns = snapshot.capabilities?.let { it.turns == true && it.items == true } == true,
                        warps = entry.warps ?: snapshot.warps ?: emptyList(),
                        repoUrls = entry.repoUrls ?: snapshot.repoUrls.orEmpty(),
                        error = null,
                        syncGeneration = host.syncGeneration + 1,
                        syncing = false,
                    )
                }
                reconcilePending(id, decoded, snapshot)
                for (key in loads.keys.toList()) if (key.host == id) cancelTranscriptLoad(key)
                for (key in activeTranscripts.toList()) if (key.host == id) ensureTranscript(key)
                prefetch(id)
                loadNeeds(id)
                releaseClosedEditors(id)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                if (syncs[id] !== entry) return@launch
                syncs.remove(id)
                update(id) { it.copy(error = "Could not load threads: ${failure.message}", syncing = false) }
            }
        }
    }

    /** Sends `name` to `host` as it is, for a call the store keeps no state for. */
    suspend fun call(
        host: String,
        name: String,
        args: JsonElement = JsonObject(emptyMap()),
    ): JsonElement = relay.call(host, name, args)

    suspend fun dashboard(
        host: String,
        open: List<String> = emptyList(),
    ): MobileDashboard {
        if (host(host)?.snapshot?.capabilities?.dashboard != true) throw StoreError.DashboardUnsupported()
        val result = relay.call(host, "dashboard", buildJsonObject { put("open", JsonArray(open.map(::JsonPrimitive))) })
        return withContext(work) { result.decode<MobileDashboard>() }
    }

    suspend fun startThread(host: String, id: String, request: String, prompt: String, warp: String? = null): ThreadKey {
        if (syncs[host]?.ready != true) throw StoreError.HostNotReady()
        check(host(host)?.snapshot?.capabilities?.newThreads == true) { "Update River Pilot on this computer to start a thread." }
        relay.call(host, "create_thread", buildJsonObject {
            put("id", id)
            put("request", request)
            put("prompt", prompt)
            if (warp != null) put("warp", warp)
        })
        return ThreadKey(host, id)
    }

    /** Runs `action` on the host; a failure is also kept in `error`. */
    suspend fun performAction(
        host: String,
        action: Action,
    ) {
        try {
            if (action is Action.MoveWarp || action is Action.UpdateWarp) {
                if (syncs[host]?.ready != true) throw StoreError.HostNotReady()
                check(host(host)?.snapshot?.capabilities?.warpEdits == true) { "Update River Pilot on this computer to edit warps." }
            }
            relay.call(host, "act", buildJsonObject { put("action", action.json) })
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            error.value = failure.message
            throw failure
        }
    }

    suspend fun act(
        host: String,
        action: Action,
    ): Boolean =
        try {
            performAction(host, action)
            true
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            false
        }

    suspend fun answer(
        host: String,
        threadId: String,
        id: String,
        answers: Map<String, Answer>,
    ) {
        if (syncs[host]?.ready != true) throw StoreError.HostNotReady()
        if (host(host)?.questionBatches == true) {
            relay.call(
                host,
                "answer_question",
                buildJsonObject {
                    put("threadId", threadId)
                    put("id", id)
                    put("answers", answers.toJson())
                },
            )
            return
        }
        val answer = answers[id]
        if (answers.size != 1 || answer == null) throw StoreError.BatchesUnsupported()
        relay.call(
            host,
            "answer_question",
            buildJsonObject {
                put("threadId", threadId)
                put("id", id)
                put("answer", answer.toJson())
            },
        )
    }

    /** Resolves a question batch without sending the agent anything. */
    suspend fun dismiss(
        host: String,
        threadId: String,
        id: String,
    ) {
        if (syncs[host]?.ready != true) throw StoreError.HostNotReady()
        if (host(host)?.questionDismiss != true) throw StoreError.DismissUnsupported()
        relay.call(
            host,
            "dismiss_question",
            buildJsonObject {
                put("threadId", threadId)
                put("id", id)
            },
        )
    }

    /**
     * Sends `prompt` to the thread and shows it as pending until the host echoes it back as a
     * transcript item or a queued message. `delivery` says what a working thread does with it:
     * take it into the running turn, or hold it until the turn ends. `attachments` are files
     * `saveAttachment` put on the host.
     *
     * A message that joins the turn is the user's word now, and is sent once (`joinsNow`). Every
     * other message waits for the turn, and one the host has not confirmed is kept and sent again
     * when the host returns, for up to a day.
     * The receipt reports local acceptance. On a storage failure the caller returns true if its editor still holds the submission.
     */
    fun send(
        host: String,
        threadId: String,
        prompt: String,
        request: String = UUID.randomUUID().toString(),
        delivery: Delivery = Delivery.Queue,
        attachments: List<Attachment> = emptyList(),
        onReceipt: (SendReceipt) -> Boolean = { false },
    ): Job {
        val key = ThreadKey(host, threadId)
        val item =
            Item(
                id = request,
                threadId = threadId,
                kind = ItemKind.User,
                text = prompt,
                state = ItemState.Complete,
                at = Instant.ofEpochMilli(now()).truncatedTo(ChronoUnit.SECONDS).toString(),
                attachments = attachments.ifEmpty { null },
            )
        val current = pendingFlow.value[key].orEmpty()
        val existing = current.firstOrNull { it.id == request }
        if (existing == null && joinsNow(key, delivery, current)) {
            val steer = PendingSend(item, delivery = Delivery.Steer)
            setPending(key, current + steer)
            onReceipt(SendReceipt.OnlineOnly)
            return sendOnline(key, steer)
        }
        if (outbox != null && (existing?.commandId != null || (existing == null && outbox.accepts(key)))) {
            val queued = existing ?: outbox.command(item)
            if (existing == null) setPending(key, current + queued, persist = false)
            return outbox.changed(key, queued.commandId) { saved ->
                val receipt = when {
                    saved -> SendReceipt.SavedOnDevice
                    host(key.host)?.snapshot?.queued.orEmpty().any { it.threadId == key.thread && it.id == request } ||
                        transcript(key).items.any { it.kind == ItemKind.User && it.id == request } -> SendReceipt.ConfirmedByHost
                    else -> SendReceipt.StorageUnavailable
                }
                if (onReceipt(receipt) && receipt == SendReceipt.StorageUnavailable && existing == null) {
                    // The editor owns the original. Drop just its uncommitted row so Retry has one owner.
                    setPending(key, pendingFlow.value[key].orEmpty().filterNot { it.commandId == queued.commandId }, persist = false)
                }
            }
        }
        val job = if (existing == null) {
            val send = PendingSend(item)
            setPending(key, current + send)
            sendOnline(key, send)
        } else scope.launch {}
        onReceipt(SendReceipt.OnlineOnly)
        return job
    }

    /**
     * Whether a message sent now with `delivery` joins the thread's turn. One that does releases
     * a queue a Stop paused, as the user's own word does, so it must be the user's word now: it
     * goes to a host the phone sees, in one call, and is never sent again unless the user taps
     * Retry. A send the phone keeps to deliver later is not that. It may first reach the host
     * hours on, after a Stop the phone never saw, so it waits for the turn, as every phone send
     * did before steering, and so does a message sent behind one, to arrive in order.
     *
     * Even the one call can cross a Stop on its way. A host with `Capabilities.steers` makes such
     * a steer wait behind that Stop's pause; one without would lift the pause, and is sent none.
     */
    private fun joinsNow(
        key: ThreadKey,
        delivery: Delivery,
        others: List<PendingSend>,
    ): Boolean =
        delivery == Delivery.Steer && others.none { it.commandId != null } &&
            connectionFlow.value == ConnectionState.Open && syncs[key.host]?.ready == true &&
            host(key.host)?.let { it.online && it.snapshot?.capabilities?.steers == true } == true

    fun queuesSends(key: ThreadKey): Boolean = outbox?.accepts(key) == true

    fun retryPending(key: ThreadKey, id: String): Job? {
        val current = pendingFlow.value[key].orEmpty()
        val send = current.firstOrNull { it.id == id && it.error != null } ?: return null
        // Retry is the user's word again: a message that was to join the turn is sent once more.
        if (send.commandId == null && joinsNow(key, send.delivery, current.filterNot { it.id == id })) {
            val again = PendingSend(send.item, delivery = Delivery.Steer)
            setPending(key, current.map { if (it.id == id) again else it })
            return sendOnline(key, again)
        }
        if (outbox != null && outbox.accepts(key)) {
            return setPending(key, current.map { if (it.id == id) outbox.command(send.item) else it })
        }
        if (host(key.host)?.online != true || syncs[key.host]?.ready != true) return null
        if (send.commandId != null && outbox != null) return outbox.retryOnLegacyHost(key, send)
        // Every steer this host may be sent left above (`joinsNow`): one first sent to a host
        // that has since lost the capability waits for the turn here.
        val again = PendingSend(send.item)
        setPending(key, current.map { if (it.id == id) again else it })
        return sendOnline(key, again)
    }

    private fun sendOnline(key: ThreadKey, send: PendingSend): Job {
        return scope.launch {
            try {
                relay.call(key.host, "act", buildJsonObject { put("action", send.action(key.thread).json) })
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                val current = pendingFlow.value[key] ?: return@launch
                setPending(key, current.map { if (it.id == send.id) it.copy(error = failure.message) else it })
            }
        }
    }

    /**
     * Sends or deletes a queued message. The change is in flight only until the call settles: the
     * host's queue then says what became of the message, which stays queued when delivery fails.
     */
    fun changeQueued(
        host: String,
        message: QueuedMessage,
        change: QueuedChange,
    ): Job? {
        if (message.id in queuedChangesFlow.value) return null
        val action =
            when (change) {
                QueuedChange.Sending -> Action.SendQueued(message.threadId, message.id)
                QueuedChange.Deleting -> Action.DeleteQueued(message.threadId, message.id)
                // An edit is held and released by `holdQueued`, `saveQueued` and `releaseQueued`.
                QueuedChange.Editing, QueuedChange.Saving -> return null
            }
        return runQueued(host, message.id, change, action)
    }

    /**
     * Opens a queued message for editing: the host holds it back until the editor closes, so it
     * is not sent half-edited, and keeps the only copy, so an edit never sends it twice. The store
     * owes the host a release from here on, and pays it however the editor ends (`saveQueued`,
     * `releaseQueued`). A message another client left open is held already and is not asked for
     * again. Returns false while a Send now or Delete is in flight.
     */
    fun holdQueued(
        host: String,
        message: QueuedMessage,
    ): Boolean {
        val inFlight = queuedChangesFlow.value[message.id]
        if (inFlight == QueuedChange.Sending || inFlight == QueuedChange.Deleting) return false
        val owed = editorHolds[message.id]
        editorHolds[message.id] = EditorHold(host, message.threadId)
        // Held already by this phone, with no release on its way to undo it.
        if (owed != null && !owed.closed) return true
        if (message.isEditing && owed == null) return true
        runQueued(host, message.id, QueuedChange.Editing, Action.EditQueued(message.threadId, message.id, prompt = null, editing = true))
        return true
    }

    /**
     * Saves `prompt` as the text of a message `holdQueued` opened and lets the host send it when
     * its turn comes. False when the host did not confirm it: the message is still held, and the
     * editor keeps its text for another try.
     */
    suspend fun saveQueued(
        host: String,
        message: QueuedMessage,
        prompt: String,
    ): Boolean {
        // The editor may close and open again before the host answers: that hold is another one.
        val hold = editorHolds[message.id]
        var saved = false
        runQueued(host, message.id, QueuedChange.Saving, Action.EditQueued(message.threadId, message.id, prompt, editing = false)) { confirmed ->
            saved = confirmed
            if (confirmed && editorHolds[message.id] === hold) editorHolds.remove(message.id)
        }.join()
        return saved
    }

    /**
     * Closes an editor without a change: the host may send the message again. A release the host
     * did not confirm is still owed, and is sent again after the host's next snapshot while the
     * message is still held there.
     */
    fun releaseQueued(
        host: String,
        message: QueuedMessage,
    ) {
        val hold = editorHolds[message.id] ?: return
        hold.closed = true
        runQueued(host, message.id, QueuedChange.Editing, Action.EditQueued(message.threadId, message.id, prompt = null, editing = false)) { confirmed ->
            if (confirmed && editorHolds[message.id] === hold) editorHolds.remove(message.id)
        }
    }

    /** Pays the releases `host` is still owed, and forgets the ones its queue no longer needs. */
    private fun releaseClosedEditors(host: String) {
        val queued = host(host)?.snapshot?.queued.orEmpty().associateByFirst { it.id }
        for ((id, hold) in editorHolds.toList()) {
            if (hold.host != host || !hold.closed || id in queuedChangesFlow.value) continue
            val message = queued[id]
            if (message?.isEditing == true) releaseQueued(host, message) else editorHolds.remove(id)
        }
    }

    /** Runs one change to queued message `id` after any change to it already on its way. */
    private fun runQueued(
        host: String,
        id: String,
        change: QueuedChange,
        action: Action,
        done: (Boolean) -> Unit = {},
    ): Job {
        val after = queuedJobs[id]
        queuedChangesFlow.value += id to change
        val job =
            scope.launch(start = CoroutineStart.LAZY) {
                after?.join()
                try {
                    done(act(host, action))
                } finally {
                    // A change that follows this one owns the entry now.
                    if (queuedJobs[id] === coroutineContext[Job]) {
                        queuedJobs.remove(id)
                        queuedChangesFlow.value -= id
                    }
                }
            }
        queuedJobs[id] = job
        job.start()
        return job
    }

    /** The host's model catalog, with each model's efforts and context windows. */
    suspend fun models(host: String): ModelList {
        if (syncs[host]?.ready != true) throw StoreError.HostNotReady()
        check(host(host)?.snapshot?.capabilities?.modelSettings == true) { "Update River Pilot on this computer to change a thread's model." }
        val result = relay.call(host, "models")
        return withContext(work) { result.decode<ModelList>() }
    }

    /**
     * Puts a file on `host` for the next message to carry; the host keeps it under its hash, so
     * the same file sent twice is stored once. The whole file travels in one call, and one call
     * at a time.
     */
    suspend fun saveAttachment(
        host: String,
        name: String,
        mediaType: String,
        bytes: ByteArray,
    ): Attachment {
        if (bytes.size > ATTACHMENT_LIMIT) throw StoreError.AttachmentTooLarge(name)
        val args =
            withContext(work) {
                buildJsonObject {
                    put("name", name)
                    put("mediaType", mediaType)
                    put("bytesBase64", java.util.Base64.getEncoder().encodeToString(bytes))
                }
            }
        // One file on the wire at a time: the next goes when the host has answered this one, or
        // the socket that carried it is gone. Two of the largest are more than a socket queues
        // to send, and one over that limit is closed, which fails every other call with it. The
        // call runs in the store's scope: a caller that goes away, as when its screen closes,
        // stops waiting for the answer, but the socket still holds the file's bytes, and the
        // next file waits for this one all the same.
        val saved = CompletableDeferred<JsonElement>()
        scope.launch {
            try {
                saved.complete(
                    attachmentUploads.withLock {
                        // A call waits for its answer as long as its socket lives, so the next
                        // file never joins this one's bytes there: it goes when the host has
                        // answered, or on a new socket once this one has dropped, as one whose
                        // pings stop does.
                        uploadWhenReady(host, args)
                    },
                )
            } catch (failure: Throwable) {
                saved.completeExceptionally(failure)
                if (failure is CancellationException) throw failure
            }
        }
        val result = saved.await()
        return withContext(work) { result.decode<Attachment>() }
    }

    /** A file picked while the connection is replaced waits for the computer on the new socket. */
    private suspend fun uploadWhenReady(host: String, args: JsonObject): JsonElement {
        suspend fun send(): JsonElement {
            val sync = withTimeoutOrNull(READY_WAIT) {
                hostsFlow.mapNotNull { syncs[host]?.takeIf { it.ready && it.connection === relay.openUpdate } }.first()
            } ?: throw StoreError.HostNotReady()
            check(host(host)?.snapshot?.capabilities?.attachments == true) { "Update River Pilot on this computer to attach files." }
            return relay.callOn(host, "save_attachment", args, on = sync.connection)
        }
        return try {
            send()
        } catch (_: RelayError.NotConnected) {
            // The connection retired between the readiness check and admission. No bytes were
            // sent, so wait for the replacement's snapshot once.
            send()
        }
    }

    /** A picture on `host`'s disk: an attachment's path, or one a reply names, relative to `cwd`. */
    suspend fun readImage(
        host: String,
        path: String,
        cwd: String,
    ): HostImage {
        val result =
            relay.call(
                host,
                "read_image",
                buildJsonObject {
                    put("path", path)
                    put("cwd", cwd)
                },
            )
        return withContext(work) { result.decode<ImageDocument>().image() }
    }

    /** Stops every running turn and pauses every persistent thread on `host` and the hosts linked to it. */
    suspend fun stopAll(
        host: String,
        perHostTimeoutMs: Long = STOP_ALL_PER_HOST_TIMEOUT_MS,
    ): StoppedAll = withTimeoutOrNull(perHostTimeoutMs) { sendStopAll(host) } ?: throw StoreError.TimedOut()

    private suspend fun sendStopAll(host: String): StoppedAll {
        val result = relay.call(host, "act", buildJsonObject { put("action", Action.StopAll.json) })
        return withContext(work) { result.decode<StoppedAll>() }
    }

    /** Stops every running turn across `hosts` sequentially so every directly reachable host is reached without double-counting. */
    suspend fun stopAll(
        hosts: List<HostState>,
        perHostTimeoutMs: Long = STOP_ALL_PER_HOST_TIMEOUT_MS,
    ): Pair<Int, StoppedAll> =
        runHostAction(hosts, perHostTimeoutMs, ::sendStopAll) { it.failures }.let { (ok, vals, failures) ->
            ok to StoppedAll(vals.sumOf { it.stopped }, vals.sumOf { it.paused }, failures)
        }

    /** Releases what Stop All paused: persistent threads tick again and interrupted turns resume. */
    suspend fun resumeAll(
        host: String,
        perHostTimeoutMs: Long = STOP_ALL_PER_HOST_TIMEOUT_MS,
    ): ResumedAll = withTimeoutOrNull(perHostTimeoutMs) { sendResumeAll(host) } ?: throw StoreError.TimedOut()

    private suspend fun sendResumeAll(host: String): ResumedAll {
        val result = relay.call(host, "act", buildJsonObject { put("action", Action.ResumeAll.json) })
        return withContext(work) { result.decode<ResumedAll>() }
    }

    /** Releases Stop All across `hosts` sequentially so every directly reachable host is reached without double-counting. */
    suspend fun resumeAll(
        hosts: List<HostState>,
        perHostTimeoutMs: Long = STOP_ALL_PER_HOST_TIMEOUT_MS,
    ): Pair<Int, ResumedAll> =
        runHostAction(hosts, perHostTimeoutMs, ::sendResumeAll) { it.failures }.let { (ok, vals, failures) ->
            ok to ResumedAll(vals.sumOf { it.resumed }, failures)
        }

    private suspend fun <T> runHostAction(
        hosts: List<HostState>,
        perHostTimeoutMs: Long,
        call: suspend (String) -> T,
        extractFailures: (T) -> List<String>,
    ): Triple<Int, List<T>, List<String>> {
        val values = mutableListOf<T>()
        val failures = mutableListOf<String>()
        for (host in hosts.sortedBy { it.id }) {
            val label = cleanHostDisplayName(host.name) ?: "A computer"
            try {
                val res = withTimeoutOrNull(perHostTimeoutMs) { call(host.id) }
                if (res == null) {
                    failures.add("$label: timed out")
                } else {
                    values.add(res)
                    failures.addAll(extractFailures(res))
                }
            } catch (c: CancellationException) {
                throw c
            } catch (e: Exception) {
                failures.add("$label: ${hostFailureReason(e)}")
            }
        }
        return Triple(values.size, values, failures)
    }

    /**
     * Reads `id`'s Needs you list. A change reported while a read is in flight starts another
     * when it ends, so the list shown is never older than the last change.
     */
    private fun loadNeeds(id: String) {
        needsCurrentFlow.value -= id
        val sync = syncs[id]?.takeIf { it.ready } ?: return
        if (host(id)?.snapshot?.capabilities?.needs != true) {
            // A host that serves no list has none here either. One read from it before, when it
            // ran a newer build, would never change again: that host reports no change to it.
            needsFlow.value -= id
            needsStale.remove(id)
            return
        }
        if (!needsLoading.add(id)) {
            needsStale.add(id)
            return
        }
        scope.launch {
            try {
                val result = relay.call(id, "needs")
                val list = withContext(work) { result.decode<NeedsList>() }
                // A change during this call already requires another read. An old connection's
                // answer cannot confirm an empty list for the new connection.
                if (syncs[id] === sync && id !in needsStale) {
                    needsFlow.value += id to list
                    needsCurrentFlow.value += id
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                // The list read before stays; the next snapshot or change reads it again.
                if (syncs[id] === sync) error.value = "Could not read what needs you on ${host(id)?.name ?: id}: ${failure.message}"
            } finally {
                needsLoading.remove(id)
                if (needsStale.remove(id)) loadNeeds(id)
            }
        }
    }

    fun discardPending(
        key: ThreadKey,
        id: String,
    ) {
        val current = pendingFlow.value[key].orEmpty()
        val removed = current.firstOrNull { it.id == id } ?: return
        setPending(key, current.filterNot { it.id == id }, persist = false)
        if (removed.commandId != null) outbox?.deleted(key, removed, current.indexOf(removed))
    }

    private fun prunePending(key: ThreadKey) {
        val current = pendingFlow.value[key]
        if (current.isNullOrEmpty()) return
        val items = transcriptsFlow.value[key]?.items.orEmpty()
        val queued = host(key.host)?.snapshot?.queued?.filter { it.threadId == key.thread }.orEmpty()
        val remaining = PendingSend.undelivered(current, items, queued)
        if (remaining.size != current.size) setPending(key, remaining)
    }

    /** An import can reset or create a thread while the owner's snapshot is in flight. */
    private fun reconcilePending(host: String, received: Snapshot, shown: Snapshot) {
        val pending = pendingFlow.value.filterKeys { it.host == host }
        if (pending.isEmpty()) return
        val owned = if (received === shown) shown.owned else received.owned + shown.owned
        for ((key, sends) in pending) {
            if (key.thread !in owned && sends.any { it.commandId != null }) {
                setPending(key, sends.filter { it.commandId == null })
            }
            prunePending(key)
            outbox?.drain(key)
        }
    }

    /** A thread worth loading before it is opened: it waits on the user, is unread, or is busy. */
    private fun wantsPrefetch(
        host: HostState,
        thread: String,
    ): Boolean {
        val state = host.snapshot?.threads?.firstOrNull { it.id == thread } ?: return false
        return wantsPrefetch(state) { host.snapshot?.items?.any { it.threadId == thread && it.isPendingRequest } == true }
    }

    private inline fun wantsPrefetch(thread: RiverPilotThread, waiting: () -> Boolean): Boolean =
        thread.placement == Placement.Active && thread.id !in deletedThreads && (thread.unread || thread.status.isBusy || waiting())

    /** After a snapshot: refreshes the host's cached transcripts, then loads the threads most likely to be opened next. */
    private fun prefetch(id: String) {
        if (prefetchLimit <= 0 || isMetered()) return
        val host = host(id) ?: return
        for (key in cachedOrder.toList()) if (key.host == id) refreshCached(key, host)
        val snapshot = host.snapshot ?: return
        val waiting = snapshot.items.asSequence().filter { it.isPendingRequest }.map { it.threadId }.toHashSet()
        val loaded = transcriptsFlow.value
        val candidates =
            snapshot.threads
                .filter { thread ->
                    wantsPrefetch(thread) { thread.id in waiting } && ThreadKey(id, thread.id) !in loaded
                }
                .sortedWith(
                    compareByDescending<RiverPilotThread> { it.id in waiting }
                        .thenByDescending { it.unread }
                        .thenByDescending { it.lastUsedAt.orEmpty() },
                )
        for (thread in candidates.take(prefetchLimit)) prefetch(host, ThreadKey(id, thread.id))
    }

    /**
     * Loads a closed thread's first page into the cache while a slot is free.
     * It goes to the front of the eviction order, so the transcripts the user
     * opened outlive it; opening it moves it to the back as usual.
     */
    private fun prefetch(
        host: HostState,
        key: ThreadKey,
    ) {
        if (prefetchLimit <= 0 || isMetered() || cachedOrder.size >= CACHE_COUNT_LIMIT) return
        if (key in activeTranscripts || transcriptsFlow.value[key] != null || loads[key] != null) return
        if (!host.online || syncs[key.host]?.ready != true || host.thread(key.thread) == null) return
        cachedOrder.add(0, key)
        load(key, TranscriptState().withItems(metadata(host, key.thread)), before = null, generation = host.syncGeneration)
    }

    /** Brings a closed transcript up to the host's newest snapshot, keeping its messages meanwhile. */
    private fun refreshCached(
        key: ThreadKey,
        host: HostState,
    ) {
        val current = transcriptsFlow.value[key] ?: return
        if (key in activeTranscripts || loads[key] != null || !host.online || syncs[key.host]?.ready != true) return
        if (host.thread(key.thread) == null) return
        if (current.loaded && current.generation == host.syncGeneration && current.error == null) return
        val state = if (current.loaded) current else current.withItems(TranscriptReducer.merge(current.items, metadata(host, key.thread)))
        load(key, state, before = null, generation = host.syncGeneration)
    }

    fun transcript(key: ThreadKey): TranscriptState = transcriptsFlow.value[key] ?: TranscriptState.Empty

    fun observeTranscript(key: ThreadKey): Flow<TranscriptState> =
        transcriptsFlow.map { it[key] ?: TranscriptState.Empty }.distinctUntilChanged()

    fun observePending(key: ThreadKey): Flow<List<PendingSend>> =
        pendingFlow.map { it[key].orEmpty() }.distinctUntilChanged()

    /** Observes one host without waking when unrelated hosts change. */
    fun observeHost(id: String): Flow<HostState?> =
        hostsFlow.map { list -> list.firstOrNull { it.id == id } }.distinctUntilChanged()

    /** Observes the workspace link context (`repoUrl`, `cwd`) for one thread without waking on other threads' events. */
    fun observeLinkContext(key: ThreadKey): Flow<Pair<String?, String?>> =
        hostsFlow.map { list ->
            val host = list.firstOrNull { it.id == key.host }
            val repo = host?.repoUrls?.get(key.thread)
            val cwd = host?.takeIf { it.hasRow(key.thread) }?.thread(key.thread)?.cwd
            repo to cwd
        }.distinctUntilChanged()

    /** Observes titles of a bounded set of referenced peer threads across all hosts without waking on unrelated events. */
    fun observeThreadTitles(ids: Set<String>): Flow<Map<String, String>> =
        if (ids.isEmpty()) {
            flowOf(emptyMap())
        } else {
            hostsFlow.map { list ->
                val found = HashMap<String, String>(ids.size)
                for (host in list) {
                    val snapshot = host.snapshot ?: continue
                    val titles = snapshot.titles
                    for (id in ids) {
                        if (id !in found) titles[id]?.let { found[id] = it }
                    }
                    if (found.size == ids.size) break
                }
                if (found.size < ids.size) {
                    for (host in list) {
                        val snapshot = host.snapshot ?: continue
                        for (id in ids) {
                            if (id !in found) snapshot.sidebarById(id)?.title?.let { found[id] = it }
                        }
                        if (found.size == ids.size) break
                    }
                }
                found
            }.distinctUntilChanged()
        }

    /** Reveals up to [TranscriptState.WINDOW] earlier already-loaded entries above the current window. */
    fun revealEarlier(key: ThreadKey) {
        val current = transcriptsFlow.value[key] ?: return
        val next = current.revealEarlier()
        if (next !== current) setTranscript(key, next)
    }

    /** Returns the visible window to dynamically following the newest [TranscriptState.WINDOW] entries. */
    fun pinTranscriptToNewest(key: ThreadKey) {
        loads[key]?.pinnedToNewest = true
        val current = transcriptsFlow.value[key] ?: return
        val next = current.pinToNewest()
        if (next !== current) setTranscript(key, next)
    }

    /** A restored draft can outlive its committed send. The sheet may reopen before a recipient is selected. */
    suspend fun awaitRestoredMessage(key: ThreadKey?, request: String) {
        val savedCommands = outbox?.savedCommands ?: flowOf(emptySet())
        combine(pendingFlow, savedCommands, hostsFlow, transcriptsFlow) { pending, committed, hosts, transcripts ->
            val sends = if (key == null) pending.values.asSequence() else sequenceOf(pending[key].orEmpty())
            val history = if (key == null) transcripts.values.asSequence() else sequenceOf(transcripts[key]).filterNotNull()
            val snapshots = hosts.asSequence().filter { key == null || it.id == key.host }.mapNotNull { it.snapshot }
            fun matches(item: Item) = item.id == request && item.kind == ItemKind.User && (key == null || item.threadId == key.thread)
            sends.any { list -> list.any { it.id == request && it.commandId in committed } } ||
                snapshots.any { snapshot ->
                    snapshot.queued.any { it.id == request && (key == null || it.threadId == key.thread) } || snapshot.items.any(::matches)
                } || history.any { it.items.any(::matches) }
        }.flowOn(work).first { it }
    }

    private fun effectiveConnection(
        hostId: String,
        aggregate: ConnectionState,
        perHost: Map<String, ConnectionState>,
    ): ConnectionState = perHost[hostId] ?: aggregate

    /** `key`'s status now: what `syncStatus` publishes first. */
    fun currentSyncStatus(key: ThreadKey): ThreadSyncStatus =
        ThreadSyncStatus.of(
            effectiveConnection(key.host, connectionFlow.value, relay.hostConnections.value),
            host(key.host),
            key.thread,
            transcript(key),
        )

    /** `key`'s status, published only when it changes; other threads' messages do not wake its reader. */
    fun syncStatus(key: ThreadKey): Flow<ThreadSyncStatus> =
        combine(connectionFlow, relay.hostConnections, hostsFlow, transcriptsFlow) { connection, perHost, hosts, transcripts ->
            ThreadSyncStatus.of(
                effectiveConnection(key.host, connection, perHost),
                hosts.firstOrNull { it.id == key.host },
                key.thread,
                transcripts[key] ?: TranscriptState(),
            )
        }.distinctUntilChanged()

    /** Retains the visible transcript and refreshes stale data without clearing it. */
    fun ensureTranscript(key: ThreadKey) {
        if (key.thread in deletedThreads) return
        if (activeTranscripts.add(key) && storage != null) {
            transcript(key).takeIf { it.loaded }?.let {
                changedConversations[key] = it
                scheduleCache()
            }
        }
        cachedOrder.remove(key)
        cachedBytes.remove(key)
        val host = host(key.host) ?: return
        if (loads[key] != null || !host.online || syncs[key.host]?.ready != true || host.thread(key.thread) == null) return
        var current = transcriptsFlow.value[key] ?: TranscriptState.Empty
        if (current.loaded && current.generation == host.syncGeneration && current.error == null) {
            readCutTexts(key)
            return
        }
        if (!current.loaded) current = current.withItems(TranscriptReducer.merge(current.items, metadata(host, key.thread)))
        load(key, current, before = null, generation = host.syncGeneration)
    }

    /** Reads the page before the oldest one held. False when no read of it began: nothing earlier, a read under way, or a host that cannot answer now. */
    fun loadEarlier(key: ThreadKey): Boolean {
        val current = transcriptsFlow.value[key] ?: TranscriptState()
        val before = current.before ?: return false
        val host = host(key.host) ?: return false
        if (loads[key] != null || !current.loaded || !host.online || syncs[key.host]?.ready != true) return false
        if (current.generation != host.syncGeneration) {
            ensureTranscript(key)
            return false
        }
        load(key, current, before, current.generation)
        return true
    }

    /**
     * Reads earlier pages until the conversation holds the item `itemId`, as "Show question" on an
     * answer does. It waits for each read to end and not for anyone to see it loading, so a read
     * that fails at once ends the search. A failed read, a read that cannot begin and a page that
     * brings nothing earlier end it as [Sought.Stopped]; the caller may search again.
     */
    suspend fun seekEarlier(
        key: ThreadKey,
        itemId: String,
    ): Sought {
        var asked: Long? = null
        while (true) {
            val current = transcriptsFlow.value[key] ?: return Sought.Stopped
            if (current.entries.any { it.contains(itemId) }) {
                if (current.shown.none { it.contains(itemId) }) {
                    val seq = current.items.firstOrNull { it.id == itemId }?.seq ?: Long.MIN_VALUE
                    setTranscript(key, current.showFrom(seq))
                }
                return Sought.Found
            }
            val under = loads[key]?.job
            if (under != null) {
                // Someone else's read, such as a refresh: the search goes on from what it brings.
                under.join()
                continue
            }
            val before = current.before ?: return if (current.loaded) Sought.Unfound else Sought.Stopped
            if (before == asked || !loadEarlier(key)) return Sought.Stopped
            asked = before
            loads[key]?.job?.join()
            if (transcriptsFlow.value[key]?.error != null) return Sought.Stopped
        }
    }

    fun setTranscriptAnchor(
        key: ThreadKey,
        entryId: String?,
        itemId: String? = null,
    ) {
        val current = transcriptsFlow.value[key] ?: return
        val next =
            if (entryId == null) {
                current.copy(scrollAnchor = null)
            } else {
                val anchor = TranscriptAnchor.capture(entryId, itemId, current.items, current.entries) ?: return
                current.pinCurrentWindow().copy(scrollAnchor = anchor)
            }
        if (current.scrollAnchor != next.scrollAnchor || current.floor != next.floor) setTranscript(key, next)
    }

    /** Saved top visible step ID inside a work-detail sheet, including fetched folded-run children. */
    fun workDetailAnchor(
        key: ThreadKey,
        entryId: String,
    ): String? = workDetailAnchors[key to entryId]

    fun setWorkDetailAnchor(
        key: ThreadKey,
        entryId: String,
        itemId: String?,
    ) {
        if (itemId == null) workDetailAnchors.remove(key to entryId)
        else workDetailAnchors[key to entryId] = itemId
    }

    private fun metadata(
        host: HostState?,
        thread: String,
    ): List<Item> = host?.snapshot?.items?.filter { it.threadId == thread && it.isMetadata }.orEmpty()

    private fun load(
        key: ThreadKey,
        state: TranscriptState,
        before: Long?,
        generation: Int,
    ) {
        setTranscript(key, state.copy(loading = true, error = null))
        bufferedTranscriptEvents[key] = ArrayList()
        val load = TranscriptLoad()
        loads[key] = load
        val job = scope.launch(start = CoroutineStart.LAZY) { runLoad(key, load, before, generation) }
        load.job = job
        job.start()
    }

    private suspend fun runLoad(
        key: ThreadKey,
        load: TranscriptLoad,
        before: Long?,
        generation: Int,
    ) {
        try {
            var cursor = before
            var pageCount = 0
            var workOnly = false
            // A pending question or approval is in the conversation from the snapshot, and an earlier page holds it again.
            val shown = transcriptsFlow.value[key]?.items.orEmpty().filter { it.showsInConversation }.mapTo(HashSet()) { it.id }
            // An earlier page joins the items held when the load began; the newest page replaces them,
            // so there only what the pages name is placed. An event during the load adds its item to
            // the transcript at once, which does not place it.
            val heldAtStart = if (before == null) emptySet() else transcriptsFlow.value[key]?.items.orEmpty().mapTo(HashSet()) { it.id }
            while (true) {
                val asked = cursor
                val page = reader.page(key, host(key.host)?.turns == true, load.stagedItems, asked, heldAtStart) {
                    bufferedTranscriptEvents[key].orEmpty()
                }
                if (loads[key] !== load || host(key.host)?.syncGeneration != generation) return
                cursor = stage(page, key, load, asked)
                cacheReleasedTranscript(key)
                if (loads[key] !== load) return
                pageCount += 1
                val next = cursor
                if (before != null) {
                    // A page of tool calls and reasoning only joins the "Working" row and shows nothing
                    // new, so the next page follows until a row appears, the history ends or a limit is met.
                    workOnly = next != null && load.stagedItems.none { it.showsInConversation && it.id !in shown }
                    if (!workOnly || pageCount >= EARLIER_PAGE_LIMIT || load.stagedBytes >= CACHE_BYTE_LIMIT) break
                    continue
                }
                if (pageCount > 1 && load.stagedBytes > CACHE_BYTE_LIMIT) throw StoreError.VisibleHistoryLimit()
                val anchor = transcriptsFlow.value[key]?.scrollAnchor
                val anchorMissing =
                    anchor != null &&
                        next != null &&
                        next > anchor.seq &&
                        load.stagedItems.none { it.id == anchor.itemId } &&
                        host(key.host)?.snapshot?.items?.any { it.threadId == key.thread && it.id == anchor.itemId } != true
                if (!anchorMissing) break
                if (pageCount >= ANCHOR_PAGE_LIMIT || load.stagedBytes >= CACHE_BYTE_LIMIT) throw StoreError.VisibleHistoryLimit()
            }
            val current = transcriptsFlow.value[key] ?: return
            val notifications = current.items.filter { it.notification == true }.mapTo(HashSet()) { it.id }
            val held = current.items.associateBy { it.id }
            val pageItems =
                load.stagedItems.map {
                    val item = TranscriptReducer.wholeText(held[it.id], it)
                    if (item.notification == null && item.id in notifications) item.copy(notification = true) else item
                }
            val merged =
                if (before == null) {
                    val metadata = metadata(host(key.host), key.thread)
                    // A row cuts a question's strings to 1 KiB; the snapshot holds a pending one whole.
                    TranscriptReducer.merge(TranscriptReducer.merge(metadata, pageItems), metadata.filter { it.isPendingRequest })
                } else {
                    TranscriptReducer.merge(pageItems, current.items)
                }
            val buffered = bufferedTranscriptEvents[key].orEmpty()
            var next = current.withItems(buffered.fold(merged, TranscriptReducer::apply))
            // An earlier page widens what shows to its first row, and never narrows it: a row already
            // shown that is older than the page, such as a pending question the snapshot holds, stays
            // shown, whether or not the reader's place had pinned the window before the page came.
            if (before != null && !load.pinnedToNewest) {
                next = next.showFrom(minOf(cursor ?: Long.MIN_VALUE, current.pinCurrentWindow().floor ?: Long.MIN_VALUE))
            }
            setTranscript(
                key,
                next.copy(
                    before = cursor,
                    scrollAnchor = next.scrollAnchor?.restored(next.items, next.entries),
                    loaded = true,
                    loading = false,
                    generation = generation,
                    earlierWorkOnly = workOnly,
                ),
            )
            prunePending(key)
            if (key in activeTranscripts) readCutTexts(key)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            val current = transcriptsFlow.value[key]
            if (loads[key] !== load || current == null) return
            if (!current.loaded && key !in activeTranscripts) {
                // A closed thread that never loaded has nothing to keep; opening it loads it again.
                dropCached(key)
                return
            }
            // Either way the transcript says it failed, so the thread shows a retry and not a refresh in progress.
            if (failure is StoreError.VisibleHistoryLimit) {
                error.value = "Could not refresh visible history for ${key.thread} on ${key.host}: ${failure.message}"
                setTranscript(key, current.copy(loading = false, error = failure.message))
            } else {
                setTranscript(key, current.copy(loading = false, error = "Could not load messages: ${failure.message}"))
            }
        } finally {
            load.stagedItems = emptyList()
            load.stagedBytes = 0
            if (loads[key] === load) {
                loads.remove(key)
                bufferedTranscriptEvents.remove(key)
                transcriptsFlow.value[key]?.let { if (it.loading) setTranscript(key, it.copy(loading = false)) }
                val host = host(key.host)
                if (deferredReloads.remove(key) && transcriptsFlow.value[key]?.loaded == true) {
                    reloadTranscript(key)
                } else if (key in activeTranscripts && host != null && host.online && host.syncGeneration != generation) {
                    ensureTranscript(key)
                }
                cacheReleasedTranscript(key)
                settle(key.host)
            }
        }
    }

    /** The individual steps represented by a folded work row. */
    suspend fun workItems(key: ThreadKey, run: Item): List<Item> = reader.workItems(key, run)

    /**
     * A turns header truncates nested strings, while `body` only returns the agent-facing text.
     * Read the page ending at this exact seq only when the reader opens a clipped answer.
     */
    suspend fun readRecordedAnswer(key: ThreadKey, preview: Item): Item {
        require(preview.threadId == key.thread)
        if (!preview.recordedPreview) return preview
        val current = transcript(key).items.firstOrNull { it.id == preview.id }
        if (current != null && !current.recordedPreview && current.recordedQuestions.any { it.answer != null }) return current
        requireNotNull(preview.seq)
        val full = readPageItem(key, preview)
        require(full.recordedQuestions.any { it.answer != null })
        val state = transcriptsFlow.value[key]
        if (state != null && state.items.any { it.id == full.id }) {
            setTranscript(key, state.withItems(TranscriptReducer.merge(state.items, listOf(full))))
        }
        return full
    }

    /** One chunk of an item's text or tool output, from `offset`. */
    suspend fun body(key: ThreadKey, item: String, part: BodyPart, offset: Long = 0): BodyChunk =
        reader.body(key, item, part, offset)

    /** Explicitly requested full text, including a locally clipped cache from a computer without the body RPC. */
    suspend fun fullText(key: ThreadKey, item: Item): String {
        require(item.threadId == key.thread)
        if (host(key.host)?.turns == true) {
            return bodyGate.withPermit { withContext(work) { reader.wholeText(key, item.id, limit = null).text } }
        }
        val full = readPageItem(key, item)
        require(full.textBytes == null)
        return full.text
    }

    /** Fetch one page ending at this item. Old cached rows without a sequence can use the newest page. */
    private suspend fun readPageItem(key: ThreadKey, item: Item): Item {
        val args = buildJsonObject {
            put("threadId", key.thread)
            item.seq?.let { put("before", Math.addExact(it, 1L)) }
        }
        val result = relay.call(key.host, "transcript_page", args)
        return withContext(work) {
            val page = result as? JsonObject
            require(page?.get("threadId") == JsonPrimitive(key.thread))
            val items = page?.get("items") as? JsonArray
            val row = items?.filterIsInstance<JsonObject>()?.firstOrNull { it["id"] == JsonPrimitive(item.id) }
            requireNotNull(row).decode<Item>().also {
                require(it.threadId == key.thread && it.kind == item.kind && (item.seq == null || it.seq == item.seq))
            }
        }
    }

    /**
     * Reads the rest of every message of `key` that a row cut short, newest first, and the text
     * so far of a reply still being written, which a row carries empty. Tool calls and reasoning
     * are read when their run is opened. A text over `AUTO_TEXT_BYTES` is read only when `asked`
     * names its item, so a thread of very long messages does not fill memory unread.
     */
    fun readCutTexts(
        key: ThreadKey,
        asked: String? = null,
    ) {
        if (host(key.host)?.turns != true) return
        val state = transcriptsFlow.value[key] ?: return
        val reads = textReads.getOrPut(key) { HashMap() }
        for (item in state.items.asReversed()) {
            val unwritten = item.kind == ItemKind.Assistant && item.state == ItemState.Running && item.text.isEmpty()
            val bytes = item.textBytes
            if (item.isQuestionReply || item.kind == ItemKind.Error || !item.showsInConversation || (bytes == null && !unwritten) || item.id in reads) continue
            if (bytes != null && bytes > AUTO_TEXT_BYTES && item.id != asked) continue
            val limit = if (item.id == asked) null else AUTO_TEXT_BYTES
            val job = scope.launch(start = CoroutineStart.LAZY) { readWholeText(key, item, limit) }
            reads[item.id] = job
            job.start()
        }
        if (reads.isEmpty()) textReads.remove(key)
    }

    private suspend fun readWholeText(
        key: ThreadKey,
        cut: Item,
        limit: Long?,
    ) {
        var stale = false
        try {
            val read = bodyGate.withPermit { reader.wholeText(key, cut.id, limit) }
            cutFailuresFlow.value -= cut.id
            val state = transcriptsFlow.value[key] ?: return
            val index = state.items.indexOfFirst { it.id == cut.id }
            if (index < 0) return
            val current = state.items[index]
            // The read is of the item as it was when the read began. A refresh or an event since
            // then may hold a later write of it, which this text is not; that one is read again.
            if (cut.textBytes == null) {
                // The text so far of a reply that was being written. It is still wanted while the
                // reply shows none, whether or not the turn has ended since; any text it has is newer.
                if (current.textBytes != null) {
                    // It has ended since, and a refresh holds its final text cut short: that is read next.
                    stale = true
                    return
                }
                if (current.text.isNotEmpty()) return
            } else if (current.text != cut.text || current.textBytes != cut.textBytes || current.rev != cut.rev || current.state != cut.state) {
                stale = true
                return
            }
            if (cut.textBytes == null && read.text.isEmpty()) return
            // What the host holds now, which is the row's text or a later write of it. A reply being
            // written that is already too long to read unasked keeps its beginning and its length.
            val whole = current.copy(text = read.text, textBytes = read.cutAt)
            val next = state.withItems(state.items.toMutableList().also { it[index] = whole })
            setTranscript(key, next.copy(scrollAnchor = next.scrollAnchor?.restored(next.items, next.entries)))
            cacheReleasedTranscript(key)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            if (cut.textBytes != null) cutFailuresFlow.value += cut.id
        } finally {
            val reads = textReads[key]
            if (reads != null && reads[cut.id] === currentCoroutineContext()[Job]) {
                reads.remove(cut.id)
                if (reads.isEmpty()) textReads.remove(key)
                if (stale) readCutTexts(key)
            }
        }
    }

    private fun stage(
        page: TranscriptPage,
        key: ThreadKey,
        load: TranscriptLoad,
        before: Long?,
    ): Long? {
        if (page.threadId != key.thread) throw StoreError.WrongThread(page.threadId, key.thread)
        val next = page.before
        if (before != null && next != null && next >= before) throw StoreError.InvalidTranscriptCursor(next, before)
        load.stagedItems = TranscriptReducer.merge(page.items + page.related.orEmpty(), load.stagedItems)
        load.stagedBytes = load.stagedItems.sumOf(::cacheCost)
        return next
    }

    private fun applyTranscript(
        host: String,
        event: RuntimeEvent,
    ) {
        val key = ThreadKey(host, event.threadId)
        if (event.kind == "threadDeleted") {
            cancelTranscriptLoad(key)
            setTranscript(key, null)
            if (event.deleted == true) setPending(key, emptyList()) else setPending(key, pendingFlow.value[key].orEmpty().filter { it.commandId != null })
            if (storage != null) {
                changedConversations[key] = null
                scheduleCache()
            }
            activeTranscripts.remove(key)
            cachedOrder.remove(key)
            cachedBytes.remove(key)
            return
        }
        val state = transcriptsFlow.value[key] ?: return
        if (loads[key] != null) bufferedTranscriptEvents.getOrPut(key) { ArrayList() }.add(event)
        val items = TranscriptReducer.apply(state.items, event)
        if (items != state.items) {
            val next = state.withItems(items)
            setTranscript(key, next.copy(scrollAnchor = next.scrollAnchor?.restored(next.items, next.entries)))
        }
        cacheReleasedTranscript(key)
        // A run of work counts its items, and the ones a retry discarded cannot be taken out of the count.
        if (event.kind == "retry" && !event.discarded.isNullOrEmpty() && state.items.any { it.work != null }) reloadTranscript(key)
    }

    /** Keeps recently viewed transcripts ready when the reader returns. */
    fun releaseTranscript(key: ThreadKey) {
        setTranscriptAnchor(key, entryId = null)
        workDetailAnchors.keys.removeAll { it.first == key }
        activeTranscripts.remove(key)
        cachedOrder.remove(key)
        cacheReleasedTranscript(key)
    }

    private fun dropCached(key: ThreadKey) {
        setTranscript(key, null)
        cachedOrder.remove(key)
        cachedBytes.remove(key)
    }

    private fun cancelTranscriptLoad(key: ThreadKey) {
        val load = loads.remove(key)
        load?.stagedItems = emptyList()
        load?.stagedBytes = 0
        bufferedTranscriptEvents.remove(key)
        deferredReloads.remove(key)
        transcriptsFlow.value[key]?.let { if (it.loading) setTranscript(key, it.copy(loading = false)) }
        cacheReleasedTranscript(key)
        load?.job?.cancel()
        settle(key.host)
    }

    private fun cacheReleasedTranscript(key: ThreadKey) {
        val state = transcriptsFlow.value[key]
        if (key in activeTranscripts || state == null) return
        if (key !in cachedOrder) cachedOrder.add(key)
        val buffered =
            bufferedTranscriptEvents[key].orEmpty().sumOf { event ->
                128 + (event.item?.let(::cacheCost) ?: 0) + event.items.orEmpty().sumOf(::cacheCost) +
                    event.discarded.orEmpty().sumOf { it.utf8Size() }
            }
        cachedBytes[key] = buffered + (loads[key]?.stagedBytes ?: 0) + state.items.sumOf(::cacheCost)
        var bytes = cachedBytes.values.sum()
        while (cachedOrder.size > CACHE_COUNT_LIMIT || (bytes > CACHE_BYTE_LIMIT && cachedOrder.isNotEmpty())) {
            val oldest = cachedOrder.removeAt(0)
            bytes -= cachedBytes.remove(oldest) ?: 0
            setTranscript(oldest, null)
            cancelTranscriptLoad(oldest)
        }
    }

    companion object {
        fun hostFailureReason(e: Throwable): String = when (e) {
            is RelayError.HostError -> e.hostMessage
            is RelayError.NotConnected -> "not connected"
            is RelayError.ConnectionLost -> "connection lost"
            else -> e.message ?: "did not confirm"
        }

        /** The longest text read without being asked: a longer one stays cut until the reader asks for it. */
        const val AUTO_TEXT_BYTES = 256L * 1024

        /** The largest file `saveAttachment` sends: with base64 it stays under the socket's 16 MiB send queue. */
        const val ATTACHMENT_LIMIT = 8 * 1024 * 1024

        /** Total disk budget across saved sidebars and cached thread previews. */
        const val CACHE_BUDGET_BYTES: Long = PhoneStorage.CACHE_BUDGET_BYTES

        /** How long a picked file waits for its host to load before it is refused. */
        const val READY_WAIT = 30_000L

        /** Per-computer deadline for Stop All / Resume fan-out so one hung route never blocks the rest. */
        const val STOP_ALL_PER_HOST_TIMEOUT_MS = 15_000L

        private const val CACHE_COUNT_LIMIT = 8
        private const val PREFETCH_LIMIT = 4
        private const val CACHE_BYTE_LIMIT = 8 * 1024 * 1024
        private const val ANCHOR_PAGE_LIMIT = 20

        /** The texts read at once. */
        private const val BODY_CALLS = 4

        /** Pages one "Load earlier" reads while they show nothing: 1,000 items of a host that sends 100 a page. */
        private const val EARLIER_PAGE_LIMIT = 10

        private fun String.utf8Size(): Int {
            var bytes = 0
            var i = 0
            val len = length
            while (i < len) {
                val c = this[i].code
                when {
                    c < 0x80 -> bytes += 1
                    c < 0x800 -> bytes += 2
                    c in 0xD800..0xDBFF && i + 1 < len && this[i + 1].code in 0xDC00..0xDFFF -> {
                        bytes += 4
                        i++
                    }
                    else -> bytes += 3
                }
                i++
            }
            return bytes
        }

        private fun cacheCost(item: Item): Int {
            var bytes = 512 + item.text.utf8Size()
            item.tool?.let { bytes += it.name.utf8Size() + (it.output?.utf8Size() ?: 0) + cacheCost(it.arguments) }
            bytes += item.request?.questions.orEmpty().sumOf(::cacheCost)
            bytes += item.message?.questions.orEmpty().sumOf(::cacheCost)
            return bytes
        }

        private fun cacheCost(question: Question): Int =
            question.question.utf8Size() + question.options.orEmpty().sumOf { it.utf8Size() } +
                (question.answer?.text?.utf8Size() ?: 0) + question.answer?.selected.orEmpty().sumOf { it.utf8Size() }

        private fun cacheCost(value: JsonElement): Int =
            when (value) {
                is JsonArray -> 32 + value.sumOf(::cacheCost)
                is JsonObject -> 32 + value.entries.sumOf { 32 + it.key.utf8Size() + cacheCost(it.value) }
                is JsonPrimitive -> if (value.isString) 32 + value.content.utf8Size() else 32
            }
    }
}
