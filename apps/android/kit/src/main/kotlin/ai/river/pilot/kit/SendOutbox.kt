package ai.river.pilot.kit

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject
import java.util.UUID

/** The phone's handoff of an editor submission, before host acknowledgement. */
enum class SendReceipt { SavedOnDevice, ConfirmedByHost, OnlineOnly, StorageUnavailable }

/** Holds each thread's FIFO until its host has a live snapshot and has acknowledged the command. */
internal class SendOutbox(
    private val storage: PhoneStorage,
    private val pending: MutableStateFlow<Map<ThreadKey, List<PendingSend>>>,
    private val set: (ThreadKey, List<PendingSend>) -> Unit,
    private val host: (String) -> HostState?,
    private val ready: (String) -> Boolean,
    private val relay: RelayTransport,
    private val scope: CoroutineScope,
    private val io: CoroutineDispatcher,
    private val now: () -> Long,
    private val diagnostic: (String) -> Unit,
) {
    private val writes = Mutex()
    private val running = mutableMapOf<ThreadKey, Job>()
    private var loaded = false
    private val committed = MutableStateFlow<Set<String>>(emptySet())
    val savedCommands: StateFlow<Set<String>> = committed

    suspend fun restore() {
        try {
            writes.withLock { load() }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            diagnostic("Could not read saved messages: ${failure.message}")
        }
        scope.launch {
            pending.map { threads ->
                threads.values.asSequence().flatten().filter { it.commandId != null && it.error == null }.minOfOrNull { it.queuedAt }
            }.distinctUntilChanged().flowOn(io).collectLatest { oldest ->
                if (oldest == null) return@collectLatest
                delay((oldest + LIFETIME - now()).coerceAtLeast(0))
                for ((key, sends) in pending.value) {
                    if (sends.any(::expired)) {
                        set(key, sends.map { if (expired(it)) it.copy(error = "Not delivered within 24 hours") else it })
                    }
                }
            }
        }
    }

    /** Called under writes so an unreadable outbox can never be overwritten by a new send. */
    private suspend fun load() {
        if (loaded) return
        val backups = ArrayList<String>()
        val entries = withContext(io) { storage.readOutbox { backups.add(it) } }
        if (backups.isNotEmpty()) diagnostic("Could not decode saved messages. Originals were kept in ${backups.joinToString()}.")
        val restored = entries.groupBy { ThreadKey(it.host, it.send.item.threadId) }.mapValues { (key, group) ->
            (group.map { it.send } + pending.value[key].orEmpty()).distinctBy { it.id }
        }
        pending.value += restored
        committed.value = storage.savedCommands
        loaded = true
        // A retry after a temporary read failure can recover queues for already connected hosts.
        restored.keys.forEach(::drain)
    }

    private fun expired(send: PendingSend) = send.commandId != null && send.error == null && now() - send.queuedAt >= LIFETIME

    fun accepts(key: ThreadKey): Boolean {
        val snapshot = host(key.host)?.snapshot ?: return false
        return snapshot.capabilities?.commands == true &&
            (snapshot.retiredTitles?.containsKey(key.thread) == true || snapshot.threads.any { it.id == key.thread })
    }

    /** A send to keep until the host confirms it. It waits for the turn: `ThreadStore.joinsNow` says why. */
    fun command(item: Item) = PendingSend(item = item, commandId = UUID.randomUUID().toString(), queuedAt = now())

    /** Save after every durable mutation, including an echo, deletion or expiry while offline. */
    fun changed(key: ThreadKey, command: String? = null, receipt: (Boolean) -> Unit = {}): Job = scope.launch {
        val previouslyCommitted = command != null && command in savedCommands.value
        val written = save(key)
        // Deletion or a host echo can remove the pending row before this write takes its snapshot.
        val committedCommand = previouslyCommitted || (command != null && command in savedCommands.value)
        if (written) drain(key)
        receipt(committedCommand)
    }

    /** A failed deletion on disk still exists after relaunch; put it back so it remains actionable. */
    fun deleted(key: ThreadKey, removed: PendingSend, index: Int) {
        scope.launch {
            if (save(key) || (loaded && removed.commandId !in savedCommands.value)) {
                drain(key)
            } else {
                val current = pending.value[key].orEmpty().toMutableList()
                if (current.none { it.id == removed.id }) {
                    current.add(index.coerceAtMost(current.size), removed.copy(error = "Could not delete from this device"))
                    set(key, current)
                }
            }
        }
    }

    /** Only an explicit retry may use a live older host after a downgrade. Keep the send on disk until it replies. */
    fun retryOnLegacyHost(key: ThreadKey, send: PendingSend): Job? {
        if (running[key] != null) return null
        val worker = scope.launch(start = CoroutineStart.LAZY) {
            try {
                set(key, pending.value[key].orEmpty().map { if (it.id == send.id) it.copy(error = null) else it })
                relay.call(key.host, "act", buildJsonObject { put("action", send.action(key.thread).json) })
                set(key, pending.value[key].orEmpty().filterNot { it.id == send.id })
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                fail(key, send, "The computer could not confirm this message")
                diagnostic(failure.message.orEmpty())
            } finally {
                running.remove(key)
                drain(key)
            }
        }
        running[key] = worker
        worker.start()
        return worker
    }

    private suspend fun save(key: ThreadKey): Boolean = writes.withLock {
        try {
            load()
            val snapshot = pending.value
            try {
                withContext(io) {
                    val entries = snapshot.flatMap { (thread, sends) ->
                        sends.filter { it.commandId != null }.map { PhoneStorage.Envelope(thread.host, it) }
                    }
                    storage.writeOutbox(entries)
                }
            } finally {
                committed.value = storage.savedCommands
            }
            true
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            diagnostic("Could not save queued messages: ${failure.message}")
            val current = pending.value[key].orEmpty()
            if (current.any { it.commandId != null && it.error == null }) {
                // Keep the failed drafts in memory. Do not retry a failed write implicitly.
                pending.value += key to current.map { send ->
                    when {
                        send.commandId == null || send.error != null -> send
                        send.commandId in savedCommands.value -> send.copy(error = "Could not update this device's queue")
                        else -> send.copy(error = "Could not save on this device")
                    }
                }
            }
            false
        }
    }

    fun drain(key: ThreadKey) {
        if (!loaded || running[key] != null || !ready(key.host)) return
        val next = pending.value[key]?.firstOrNull { it.commandId != null } ?: return
        if (next.error != null) return
        val worker = scope.launch(start = CoroutineStart.LAZY) {
            try {
                deliver(key)
            } finally {
                running.remove(key)
            }
        }
        running[key] = worker
        worker.start()
    }

    private suspend fun deliver(key: ThreadKey) {
        var refusal: Pair<String?, Int>? = null
        var backoff = RETRY
        while (ready(key.host)) {
            val send = pending.value[key]?.firstOrNull { it.commandId != null } ?: return
            if (send.error != null || expired(send)) return
            if (!accepts(key)) {
                // A thread row can disappear between an import's reset and replacement events.
                if (host(key.host)?.snapshot?.capabilities?.commands != true) {
                    fail(key, send, "This computer can no longer accept this queued message")
                }
                return
            }
            // The send that became the head during another send must be durable before any call.
            if (!save(key)) return
            if (!ready(key.host) || pending.value[key]?.firstOrNull { it.commandId != null } != send) continue
            val generation = host(key.host)?.syncGeneration ?: return
            val args = buildJsonObject {
                putJsonObject("command") { put("id", send.commandId); put("at", send.queuedAt) }
                put("action", send.action(key.thread).json)
            }
            try {
                relay.call(key.host, "command", args)
                set(key, pending.value[key].orEmpty().filterNot { it.commandId == send.commandId })
                refusal = null
                backoff = RETRY
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: RelayError) {
                if (failure is RelayError.HostError && !failure.hostMessage.startsWith("command still in progress:")) {
                    // The relay also sends a host-error frame just before announcing a disconnect.
                    if (refusal == (send.commandId to generation) && ready(key.host) && host(key.host)?.syncGeneration == generation) {
                        fail(key, send, "The computer could not send this message")
                        diagnostic(failure.message.orEmpty())
                        return
                    }
                    refusal = send.commandId to generation
                } else {
                    refusal = null
                }
                delay(backoff)
                backoff = (backoff * 2).coerceAtMost(60_000L)
            }
        }
    }

    private fun fail(key: ThreadKey, send: PendingSend, message: String) {
        set(key, pending.value[key].orEmpty().map { if (it.commandId == send.commandId) it.copy(error = message) else it })
    }

    private companion object {
        const val RETRY = 1000L
        const val LIFETIME = 24 * 60 * 60 * 1000L
    }
}
