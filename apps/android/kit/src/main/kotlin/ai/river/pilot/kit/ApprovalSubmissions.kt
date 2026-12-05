package ai.river.pilot.kit

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch

enum class ApprovalDispatch {
    Sent,
    InProgress,
    NoLongerPending,
    HostUnavailable,
}

data class ApprovalKey(val thread: ThreadKey, val request: String) {
    fun isPendingOn(host: HostState): Boolean =
        host.id == thread.host &&
            host.snapshot?.items.orEmpty().any {
                it.threadId == thread.thread &&
                    it.kind == ItemKind.Approval &&
                    it.state == ItemState.Pending &&
                    (it.request?.id ?: it.id) == request
            }

    companion object {
        fun from(host: String, item: Item) =
            ApprovalKey(ThreadKey(host, item.threadId), item.request?.id ?: item.id)
    }
}

data class ApprovalDecision(
    val allow: Boolean,
    val feedback: ActionFeedback,
    internal val generation: Int,
)

/** Keeps one decision per host request until an event or a fresh snapshot settles it. */
class ApprovalSubmissions
internal constructor(private val store: ThreadStore, private val scope: CoroutineScope) {
    private val decisions = MutableStateFlow<Map<ApprovalKey, ApprovalDecision>>(emptyMap())
    val pending: StateFlow<Map<ApprovalKey, ApprovalDecision>> = decisions

    fun respond(key: ApprovalKey, allow: Boolean) {
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            submit(key, allow) {
                store.performAction(
                    key.thread.host,
                    Action.Approve(key.thread.thread, key.request, allow),
                )
            }
        }
    }

    /**
     * Sends one decision for `key` unless one is already on its way. Cancelling the caller can
     * leave the host's decision unknown, and the next fresh snapshot settles it.
     */
    internal suspend fun submit(
        key: ApprovalKey,
        allow: Boolean,
        send: suspend () -> Unit,
    ): Result<ApprovalDispatch> {
        val host = store.host(key.thread.host)
        if (host?.hasCurrentSnapshot != true)
            return Result.success(ApprovalDispatch.HostUnavailable)
        if (!key.isPendingOn(host)) return Result.success(ApprovalDispatch.NoLongerPending)
        if (decisions.value[key]?.feedback?.canSubmit == false)
            return Result.success(ApprovalDispatch.InProgress)
        val sending = ApprovalDecision(allow, ActionFeedback.Pending, host.syncGeneration)
        decisions.value += key to sending
        val outcome =
            try {
                send()
                Result.success(ApprovalDispatch.Sent)
            } catch (failure: Exception) {
                Result.failure(failure)
            }
        val failure = outcome.exceptionOrNull()
        if (decisions.value[key] === sending) {
            // A successful RPC can arrive without the event that removes the request.
            // Only a snapshot started after this reply can establish that it still needs a
            // decision.
            val feedback = failure?.let(ActionFeedback::of) ?: ActionFeedback.Unknown
            val generation = store.host(key.thread.host)?.syncGeneration ?: sending.generation
            decisions.value += key to sending.copy(feedback = feedback, generation = generation)
            if (feedback == ActionFeedback.Unknown) store.resync(key.thread.host)
        }
        if (failure is CancellationException) throw failure
        return outcome
    }

    internal fun reconcile(host: HostState) {
        if (decisions.value.isEmpty() || !host.hasCurrentSnapshot) return
        for ((key, decision) in decisions.value) {
            if (key.thread.host != host.id) continue
            if (!key.isPendingOn(host)) {
                decisions.value -= key
            } else if (
                decision.feedback == ActionFeedback.Unknown &&
                    host.syncGeneration > decision.generation
            ) {
                decisions.value += key to decision.copy(feedback = ActionFeedback.Unconfirmed)
            }
        }
    }
}
