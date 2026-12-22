package ai.river.pilot.kit

import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject

@ConsistentCopyVisibility
data class PlacementMove
internal constructor(
    val key: ThreadKey,
    val title: String,
    val from: Placement,
    val target: Placement,
    internal val at: Long,
    val token: String = UUID.randomUUID().toString(),
    internal val undoId: String? = null,
    internal val undoAt: Long? = null,
    val pending: Boolean = true,
    internal val forwardConfirmed: Boolean = false,
    val undoing: Boolean = false,
    val retryUndo: Boolean = false,
    val visible: Boolean = true,
) {
    val uncertain: Boolean
        get() = (!pending && !forwardConfirmed) || (retryUndo && undoId != null)

    // The inverse has its own receipt. Retrying it after a lost reply must reuse that receipt.
    internal fun command(undo: Boolean) = buildJsonObject {
        putJsonObject("command") {
            put("id", if (undo) checkNotNull(undoId) else token)
            put("at", if (undo) checkNotNull(undoAt) else at)
        }
        putJsonObject("action") {
            put("action", if (undo) "undo_placement" else "place_with_undo")
            put("id", key.thread)
            put("token", token)
            if (!undo) {
                put("from", from.toJson())
                put("placement", target.toJson())
            }
        }
    }
}

/** Session-only. The owning host, never the phone's sidebar, decides what a token restores. */
class PlacementUndo
internal constructor(
    private val store: ThreadStore,
    private val scope: CoroutineScope,
    private val now: () -> Long,
) {
    private val history = MutableStateFlow<List<PlacementMove>>(emptyList())
    val moves = history.asStateFlow()
    private val failures = MutableStateFlow<List<String>>(emptyList())
    val errors = failures.asStateFlow()
    private var timer: Job? = null
    private var paused = false
    private var remaining = DISPLAY_MS
    private var started = 0L

    fun acknowledgeErrors() {
        failures.value = emptyList()
    }

    private fun replace(next: List<PlacementMove>, reset: Boolean = false) {
        if (next.none { it.visible }) paused = false
        if (reset || next.none { it.visible }) remaining = DISPLAY_MS
        else if (timer != null) remaining -= now() - started
        timer?.cancel()
        timer = null
        history.value = next
        if (
            paused ||
                next.none { it.visible } ||
                next.any { it.visible && (it.pending || it.undoing) }
        )
            return
        started = now()
        timer =
            scope.launch {
                delay(remaining.coerceAtLeast(1))
                dismiss()
            }
    }

    fun fraction(): Float {
        val elapsed = if (timer == null) 0L else now() - started
        return ((remaining - elapsed).toFloat() / DISPLAY_MS).coerceIn(0f, 1f)
    }

    fun pause(value: Boolean) {
        if (paused == value) return
        paused = value
        replace(history.value)
    }

    fun dismiss() = replace(history.value.map { it.copy(visible = false) })

    fun review() = replace(history.value.map { it.copy(visible = true) }, reset = true)

    internal fun forget(hosts: Set<String>) {
        replace(history.value.filterNot { it.key.host in hosts })
    }

    internal fun supersede(key: ThreadKey) = replace(history.value.filterNot { it.key == key })

    private fun remove(token: String) = replace(history.value.filterNot { it.token == token })

    private fun change(
        token: String,
        reset: Boolean = false,
        update: (PlacementMove) -> PlacementMove,
    ) = replace(history.value.map { if (it.token == token) update(it) else it }, reset)

    fun place(
        key: ThreadKey,
        from: Placement,
        target: Placement,
        hasUnsentWork: suspend (Collection<ThreadKey>) -> Boolean,
    ) {
        val owner = store.host(key.host)
        val thread = owner?.snapshot?.threadById(key.thread)
        if (history.value.any { it.key == key && (it.pending || it.undoing) }) return
        if (
            owner?.hasCurrentSnapshot != true ||
                owner.snapshot?.capabilities?.placementUndo != true ||
                thread?.placement != from ||
                target == Placement.Active ||
                placementActions(thread, true, key.thread in owner.snapshot.threadsWithApproval)
                    .none { it.placement == target && it.enabled }
        ) {
            failures.value += "The thread or its computer changed. Check the list and try again."
            return
        }
        val move = PlacementMove(key, thread.title.ifEmpty { "Untitled" }, from, target, now())
        // Reserve the position before sending. Different computers may answer in either order.
        replace(listOf(move) + history.value, reset = true)
        scope.launch {
            if (target == Placement.Retired) {
                fun family() = familyPersistence(key.host, key.thread, store.hosts.value).familyKeys
                val before = family()
                val problem =
                    try {
                        when {
                            hasUnsentWork(before) -> UNSENT_WORK
                            before != family() ->
                                "The subthreads changed. Check the list and try again."
                            else -> null
                        }
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (_: Exception) {
                        "Couldn’t check for unsent messages. Try retiring the thread again."
                    }
                if (problem != null) {
                    if (history.value.any { it.token == move.token }) failures.value += problem
                    remove(move.token)
                    return@launch
                }
            }
            send(move, undo = false)
        }
        scope.launch {
            delay(LIFETIME_MS)
            // Let an in-flight undo report its outcome, even at the end of the recovery window.
            moves.first { entries -> entries.none { it.token == move.token && it.undoing } }
            remove(move.token)
        }
    }

    fun undoLatest(): Boolean {
        // Keep failed undos for explicit retry. Don't trap shortcuts on a disconnected host
        // or undo an older move underneath a failed one on the same thread.
        val blocked = mutableSetOf<ThreadKey>()
        for (move in history.value) {
            if (move.retryUndo) blocked += move.key
            if (!move.undoing && move.key !in blocked) return undo(move.token)
        }
        return false
    }

    fun undo(token: String): Boolean {
        val move = history.value.firstOrNull { it.token == token } ?: return false
        if (move.undoing || history.value.firstOrNull { it.key == move.key && !it.undoing } != move)
            return false
        if (now() - move.at >= LIFETIME_MS) {
            remove(token)
            failures.value += "Undo expired for “${move.title}”."
            return false
        }
        // Reserve synchronously so rapid shortcuts target successive moves, not one token twice.
        change(token) {
            it.copy(
                undoing = true,
                retryUndo = false,
                undoId = it.undoId ?: UUID.randomUUID().toString(),
                undoAt = it.undoAt ?: now(),
            )
        }
        scope.launch {
            // Only newer moves on this thread constrain ordering. Once accepted, let the
            // owner decide expiry even if reconciliation takes us past the phone's deadline.
            val current =
                moves.first { entries ->
                    val head = entries.firstOrNull { it.key == move.key } ?: return@first true
                    if (head.token == token) !head.pending else !head.undoing
                }
            val queued = current.firstOrNull { it.token == token } ?: return@launch
            if (current.first { it.key == move.key }.token == token) send(queued, undo = true)
            else change(token) { it.copy(undoing = false) } // A newer undo failed.
        }
        return true
    }

    // Only the owner can confirm a failed receipt. A transport or forwarding error can hide
    // a committed undo, so a retry must reuse the original command ID and timestamp.
    private fun retryUndo(token: String, refused: Boolean) =
        change(token, reset = true) {
            it.copy(
                visible = true,
                undoing = false,
                retryUndo = true,
                undoId = if (refused) null else it.undoId,
                undoAt = if (refused) null else it.undoAt,
            )
        }

    private suspend fun confirm(move: PlacementMove, undo: Boolean): Boolean {
        val reply =
            withTimeoutOrNull(20_000) { store.placementCommand(move, undo) }
                ?: throw StoreError.TimedOut()
        if (history.value.none { it.token == move.token }) return false
        if (reply is JsonObject) {
            check("id" !in reply || reply["id"] == JsonPrimitive(move.key.thread))
            if ("placementRefused" in reply) {
                check(reply.size == 1 && reply["placementRefused"] == JsonPrimitive(true))
                if (undo) retryUndo(move.token, refused = true)
                else {
                    failures.value +=
                        "Couldn’t move “${move.title}”. Check the thread and try again."
                    remove(move.token)
                }
                store.resync(move.key.host)
                return false
            }
            if (reply["repeated"] == JsonPrimitive(true)) {
                store.resync(move.key.host)
                return true
            }
        }
        val thread = reply.decode<RiverPilotThread>()
        val expected = if (undo) move.from else move.target
        check(thread.id == move.key.thread && thread.placement == expected)
        return true
    }

    private suspend fun send(move: PlacementMove, undo: Boolean) {
        if (history.value.none { it.token == move.token }) return
        try {
            // A forwarded error or a snapshot at the old placement does not settle a move.
            // Replay its original receipt first; otherwise Undo could overtake a delayed commit.
            if (!move.forwardConfirmed) {
                if (!confirm(move, undo = false)) return
                change(move.token) { it.copy(pending = false, forwardConfirmed = true) }
                store.usage?.track(move.target.usageEvent())
            }
            if (undo && confirm(move, undo = true)) remove(move.token)
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (failure: Exception) {
            if (history.value.none { it.token == move.token }) return
            val unsent = failure is StoreError.HostNotReady
            when {
                undo -> retryUndo(move.token, refused = false)
                unsent -> {
                    failures.value +=
                        "Reconnect to the computer running “${move.title}” and try again."
                    remove(move.token)
                }
                else ->
                    change(move.token, reset = true) { it.copy(visible = true, pending = false) }
            }
            if (!unsent) store.resync(move.key.host)
        }
    }

    companion object {
        const val UNSENT_WORK =
            "This thread has an unsent message or draft. Send, copy, or clear it before retiring the thread."
        private const val DISPLAY_MS = 8_000L
        private const val LIFETIME_MS = 300_000L
    }
}
