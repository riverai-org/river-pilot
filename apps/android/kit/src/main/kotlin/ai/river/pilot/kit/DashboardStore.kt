package ai.river.pilot.kit

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** The dashboard without rows of threads this phone knows are gone. */
fun MobileDashboard.visible(
    store: ThreadStore,
    sourceHost: String,
): MobileDashboard {
    val threads =
        store.hosts.value
            .mapNotNull { host -> host.snapshot?.let { snapshot -> host.id to snapshot.owned } }
            .toMap()

    fun removed(
        id: String,
        host: String?,
    ): Boolean = store.isDeleted(id) || threads[host ?: sourceHost]?.let { id !in it } == true
    val kept = prs.filterNot { removed(it.threadId, it.threadHost) }
    return copy(
        prs = kept,
        history = history.filterNot { removed(it.threadId, it.threadHost) },
        totalPRs = totalPRs - (prs.size - kept.size),
    )
}

/**
 * Each host's cached PR index and recent work log, as the iOS `DashboardStore`
 * keeps them. Call it on the dispatcher the `ThreadStore` runs on.
 */
class DashboardStore {
    private val snapshotsFlow = MutableStateFlow<Map<String, MobileDashboard>>(emptyMap())
    private val errorsFlow = MutableStateFlow<Map<String, String>>(emptyMap())
    private val loading = HashSet<String>()

    val snapshots: StateFlow<Map<String, MobileDashboard>> = snapshotsFlow
    val errors: StateFlow<Map<String, String>> = errorsFlow

    fun snapshot(
        host: HostState,
        store: ThreadStore,
    ): MobileDashboard? = snapshotsFlow.value[host.id]?.visible(store, host.id)

    /**
     * The newest copy of each open PR across hosts, unless a host saw it
     * merged or closed after that copy was checked: the rule the desktop
     * status board applies to its linked hosts.
     */
    fun pullRequests(store: ThreadStore): List<HostedPR> {
        val byUrl = HashMap<String, HostedPR>()
        for (host in store.hosts.value.sortedBy { it.id }) {
            for (pr in snapshot(host, store)?.prs.orEmpty()) {
                val previous = byUrl[pr.url]
                if (previous != null && (previous.pr.lastCheckedAt ?: "") >= (pr.lastCheckedAt ?: "")) continue
                byUrl[pr.url] = HostedPR(host.id, pr)
            }
        }
        val settled = newestSettled(snapshotsFlow.value.values.flatMap { it.settled.orEmpty() })
        return byUrl.values.filterNot { settled[it.pr.url]?.settles(it.pr) == true }.sortedBy { it.pr.url }
    }

    private fun newestSettled(observations: List<SettledPR>): Map<String, SettledPR> {
        val newest = HashMap<String, SettledPR>()
        for (row in observations) {
            val previous = newest[row.url]
            if (previous == null || (previous.lastCheckedAt ?: "") < (row.lastCheckedAt ?: "")) newest[row.url] = row
        }
        return newest
    }

    private val openUrls: Set<String> get() = snapshotsFlow.value.values.flatMapTo(HashSet()) { board -> board.prs.map { it.url } }

    private data class RefreshKey(
        val connection: ConnectionState,
        val revision: Int,
        val hosts: List<Triple<String, Boolean, Int>>,
    )

    /** Refreshes reactively when the hosts or their records change, and every 30 seconds, until cancelled. */
    suspend fun follow(store: ThreadStore) = coroutineScope {
        val changes = Channel<Unit>(Channel.CONFLATED)
        val watcher = launch {
            combine(store.connection, store.dashboardRevision, store.hosts) { connection, revision, hosts ->
                RefreshKey(connection, revision, hosts.map { Triple(it.id, it.online, it.syncGeneration) })
            }.distinctUntilChanged().collect { changes.trySend(Unit) }
        }
        try {
            while (true) {
                withTimeoutOrNull(30_000) { changes.receive() }
                refresh(store)
            }
        } finally {
            watcher.cancel()
        }
    }

    /**
     * Asks every online host for its dashboard and to settle the open PR
     * URLs held from all hosts. When an answer lists a URL no host was asked
     * about, every host is asked once more, so a merge one host saw retires
     * an open copy another host listed in the same refresh.
     */
    suspend fun refresh(store: ThreadStore) {
        var asked: Set<String>? = null
        repeat(2) {
            val open = openUrls
            if (asked?.containsAll(open) == true) return
            asked = open
            if (store.connection.value != ConnectionState.Open) return
            val hosts = store.hosts.value.filter { it.online && it.snapshot?.capabilities?.dashboard == true }
            val urls = open.sorted()
            val batches = if (urls.isEmpty()) listOf(emptyList()) else urls.chunked(1000)
            coroutineScope {
                for (host in hosts) launch { for (batch in batches) refresh(host, batch, store) }
            }
        }
    }

    private suspend fun refresh(
        host: HostState,
        open: List<String>,
        store: ThreadStore,
    ) {
        if (!loading.add(host.id)) return
        try {
            val result = store.dashboard(host.id, open)
            val current = store.host(host.id)
            if (current == null || current.syncGeneration != host.syncGeneration) return
            val observations = snapshotsFlow.value[host.id]?.settled.orEmpty() + result.settled.orEmpty()
            var settled = newestSettled(observations).values.sortedBy { it.url }
            if (settled.size > SETTLED_LIMIT) {
                val listed = openUrls + result.prs.map { it.url }
                settled = settled.filter { it.url in listed }
            }
            snapshotsFlow.value = snapshotsFlow.value + (host.id to result.copy(settled = settled).visible(store, current.id))
            errorsFlow.value = errorsFlow.value - host.id
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            errorsFlow.value = errorsFlow.value + (host.id to (failure.message ?: failure.toString()))
        } finally {
            loading.remove(host.id)
        }
    }

    internal companion object {
        const val SETTLED_LIMIT = 1000
    }
}
