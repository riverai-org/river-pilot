package ai.river.pilot.kit

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable

@Serializable
data class QueuedThread(
    val start: NewThreadRequest,
    val failed: Boolean = false,
    val device: String? = null,
    /** What the computer said when it refused the start. */
    val refusal: String? = null,
)

/**
 * Accessed on the store dispatcher. The disk mutex serializes replacements, never calls to a
 * computer. Only committed entries are published or eligible for replay, one at a time per host.
 */
class ThreadStarts
internal constructor(
    private val disk: PhoneStorage?,
    private val scope: CoroutineScope,
    private val io: CoroutineDispatcher,
    private val sync: (String) -> Any?,
    private val start: suspend (NewThreadRequest) -> ThreadKey,
    private val onStarted: (Boolean) -> Unit,
) {
    private val writes = Mutex()
    private var loaded = disk == null
    private val entries = MutableStateFlow<List<QueuedThread>>(emptyList())
    val queued = entries.asStateFlow()
    private val active = MutableStateFlow<Set<String>>(emptySet())
    val busy = active.asStateFlow()
    private val storageFailure = MutableStateFlow(false)
    val storageProblem = storageFailure.asStateFlow()
    private val draining = mutableSetOf<String>()
    private val forgetting = mutableSetOf<String>()

    /** The public device id assigned by a direct pairing. A replacement pairing needs consent. */
    var pairedDevice: (String) -> String? = { null }

    internal fun forget(hosts: Set<String>) {
        if (disk == null) return
        val removed = hosts.filterTo(mutableSetOf()) { forgetting.add(it) }
        if (removed.isEmpty()) return
        fun pause(rows: List<QueuedThread>) =
            rows.map { if (it.start.host in removed) it.copy(failed = true) else it }
        scope.launch {
            try {
                restore()
                if (loaded) change(::pause)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                entries.value = pause(entries.value)
            } finally {
                forgetting -= removed
            }
        }
    }

    internal suspend fun restore() {
        if (disk == null || loaded) return
        writes.withLock {
            if (loaded) return
            try {
                entries.value = withContext(io) { disk.readThreadStarts() }
                loaded = true
                storageFailure.value = false
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                storageFailure.value = true
            }
        }
        entries.value.map { it.start.host }.distinct().forEach(::drain)
    }

    fun retryStorage() =
        scope.launch {
            if (!loaded) return@launch restore()
            try {
                change { it }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                // The form keeps the same retry affordance until storage is available again.
                storageFailure.value = true
            }
        }

    fun queues(host: String) = disk != null && sync(host) == null

    /** Null means the identical start is safely in the outbox, not that the host accepted it. */
    suspend fun submit(request: NewThreadRequest): ThreadKey? {
        restore()
        check(loaded && request.host !in forgetting)
        val existing = entries.value.firstOrNull { it.start.id == request.id }
        if (existing != null) {
            check(existing.start == request)
            return null
        }
        if (!queues(request.host)) return start(request).also { onStarted(false) }
        var inserted = false
        change { previous ->
            val same = previous.firstOrNull { it.start.id == request.id }
            check(request.host !in forgetting)
            if (same == null) {
                inserted = true
                previous + QueuedThread(request, device = pairedDevice(request.host))
            } else {
                check(same.start == request)
                previous
            }
        }
        if (inserted) onStarted(true)
        drain(request.host) // A snapshot may have arrived during the write.
        return null
    }

    private suspend fun change(update: (List<QueuedThread>) -> List<QueuedThread>) {
        val storage = checkNotNull(disk)
        writes.withLock {
            check(loaded)
            val updated = update(entries.value)
            if (updated == entries.value && !storageFailure.value) return
            // Once the replacement commits, cancellation of a sheet must not leave live state
            // behind disk (the next writer could otherwise overwrite the just-saved start).
            withContext(NonCancellable) {
                try {
                    withContext(io) { storage.writeThreadStarts(updated) }
                    entries.value = updated
                    storageFailure.value = false
                } catch (failure: Exception) {
                    storageFailure.value = true
                    throw failure
                }
            }
        }
    }

    fun retry(id: String) = edit(id, discard = false)

    fun discard(id: String) = edit(id, discard = true)

    private fun edit(id: String, discard: Boolean) {
        val row = entries.value.firstOrNull { it.start.id == id } ?: return
        if (id in active.value) return
        active.value += id
        scope.launch {
            try {
                change { rows ->
                    if (discard) rows.filterNot { it.start.id == id }
                    else
                        rows.map {
                            if (it == row)
                                it.copy(
                                    failed = false,
                                    device = pairedDevice(row.start.host),
                                    refusal = null,
                                )
                            else it
                        }
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                // A failed discard cannot report success or quietly start in this session.
                entries.value = entries.value.map { if (it == row) it.copy(failed = true) else it }
            } finally {
                active.value -= id
            }
            drain(row.start.host)
        }
    }

    internal fun drain(host: String) {
        val connection = sync(host) ?: return
        if (host in draining || host in forgetting) return
        val next = entries.value.firstOrNull { it.start.host == host && !it.failed } ?: return
        val id = next.start.id
        if (id in active.value) return
        draining += host
        active.value += id
        scope.launch {
            var advance = false
            try {
                if (host in forgetting || sync(host) !== connection) return@launch
                var refusal: String? = null
                val refused =
                    try {
                        check(next.device == pairedDevice(host))
                        start(next.start)
                        false
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (failure: Exception) {
                        // Lost replies stay pending. A fresh snapshot triggers replay with both
                        // ids;
                        // an explicit refusal on the current connection waits for a manual retry.
                        if (
                            sync(host) !== connection ||
                                failure !is RelayError.HostError &&
                                    failure !is IllegalStateException
                        )
                            return@launch
                        refusal = (failure as? RelayError.HostError)?.hostMessage
                        true
                    }
                change { rows ->
                    if (refused)
                        rows.map {
                            if (it == next) it.copy(failed = true, refusal = refusal) else it
                        }
                    else rows.filterNot { it.start.id == id }
                }
                advance = true
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                entries.value = entries.value.map { if (it == next) it.copy(failed = true) else it }
            } finally {
                draining -= host
                active.value -= id
                if (advance || sync(host) !== connection) drain(host)
            }
        }
    }
}
