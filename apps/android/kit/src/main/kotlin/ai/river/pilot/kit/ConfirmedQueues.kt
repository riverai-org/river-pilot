package ai.river.pilot.kit

/** Queue membership confirmed by the owning computer on its current connection. */
class ConfirmedQueues
private constructor(
    private val hosts: Map<String, HostQueues>,
    internal val deletedThreads: Set<String>,
) {
    internal constructor() : this(emptyMap(), emptySet())

    /**
     * A true deletion is terminal; a missing owner, cache or import reset leaves the thread
     * unknown.
     */
    fun threadExists(thread: ThreadKey): Boolean? {
        if (thread.thread in deletedThreads) return false
        val host = hosts[thread.host] ?: return null
        return true.takeIf { thread.thread in host.known || thread.thread in host.awaitingQueue }
    }

    /** Null while the owner is unavailable or the thread's queue has not been confirmed. */
    fun contains(thread: ThreadKey, message: String): Boolean? {
        if (thread.thread in deletedThreads) return false
        val host = hosts[thread.host] ?: return null
        if (thread.thread !in host.known) return null
        return message in host.requests[thread.thread].orEmpty()
    }

    internal fun disconnected(host: String? = null): ConfirmedQueues =
        when {
            host == null && hosts.isNotEmpty() -> ConfirmedQueues(emptyMap(), deletedThreads)
            host != null && host in hosts -> ConfirmedQueues(hosts - host, deletedThreads)
            else -> this
        }

    internal fun deleted(thread: String) = ConfirmedQueues(hosts, deletedThreads + thread)

    /** Replay buffered queue changes before publishing the snapshot. */
    internal fun snapshot(
        host: String,
        base: HostQueues,
        shown: Snapshot,
        buffered: List<RuntimeEvent>,
    ): ConfirmedQueues {
        val latest = buffered.fold(base) { queues, event -> queues.apply(event, shown) }
        return ConfirmedQueues(hosts + (host to latest), deletedThreads)
    }

    internal fun event(host: String, event: RuntimeEvent, snapshot: Snapshot?): ConfirmedQueues {
        val queues = hosts[host] ?: return this
        val next = queues.apply(event, snapshot)
        return if (next === queues) this
        else ConfirmedQueues(hosts + (host to next), deletedThreads)
    }

    /** Index the decoded snapshot next to decoding it, off the interaction thread. */
    internal data class HostQueues(
        val known: Set<String>,
        val requests: Map<String, Set<String>>,
        /** Owned rows created since the snapshot, whose queue the host has yet to send. */
        val awaitingQueue: Set<String> = emptySet(),
    ) {
        constructor(
            snapshot: Snapshot
        ) : this(
            snapshot.owned,
            snapshot.queued
                .groupBy { it.threadId }
                .mapValues { (_, messages) -> messages.mapTo(HashSet()) { it.id } },
        )

        fun apply(event: RuntimeEvent, snapshot: Snapshot?): HostQueues {
            val thread = event.threadId
            if (event.kind == "threadDeleted") {
                return if (thread in known || thread in awaitingQueue) {
                    HostQueues(known - thread, requests - thread, awaitingQueue - thread)
                } else this
            }
            val messages = event.queued
            if (messages == null) {
                return if (
                    event.thread?.id == thread && thread !in known && thread !in awaitingQueue
                ) {
                    copy(awaitingQueue = awaitingQueue + thread)
                } else this
            }
            val previouslyKnown = thread in known
            if (
                !previouslyKnown &&
                    (snapshot == null ||
                        (thread !in snapshot.retiredTitles.orEmpty() &&
                            snapshot.threads.none { it.id == thread }))
            ) {
                // Only a row or retired title owned by this computer confirms a queue, even when a
                // peer's sidebar lists it.
                return this
            }
            val ids = messages.filter { it.threadId == thread }.mapTo(HashSet()) { it.id }
            if (previouslyKnown && ids == requests[thread].orEmpty()) return this
            return HostQueues(
                if (previouslyKnown) known else known + thread,
                if (ids.isEmpty()) requests - thread else requests + (thread to ids),
                if (thread in awaitingQueue) awaitingQueue - thread else awaitingQueue,
            )
        }
    }
}
