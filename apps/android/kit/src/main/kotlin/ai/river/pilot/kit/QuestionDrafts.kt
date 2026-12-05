package ai.river.pilot.kit

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch

/** An unfinished answer to one question batch. `sending` stays set until the host resolves the item. */
data class QuestionDraft(
    val answers: Map<String, Answer> = emptyMap(),
    val sending: Boolean = false,
    val error: String? = null,
)

data class DraftKey(
    val host: String,
    val thread: String,
    val item: String,
)

/**
 * The answers the user is still writing, kept outside the cards that show
 * them: a card scrolled out of a list or hidden by another page must not lose
 * what was typed, and a submission must not end with the card. In memory
 * only. Call it on the dispatcher the `ThreadStore` runs on.
 *
 * A draft lasts as long as its host lists the request as pending. A host that
 * is offline keeps its last snapshot, so a disconnect discards nothing.
 */
class QuestionDrafts(
    private val store: ThreadStore,
    private val scope: CoroutineScope,
) {
    private val flow = MutableStateFlow<Map<DraftKey, QuestionDraft>>(emptyMap())
    val drafts: StateFlow<Map<DraftKey, QuestionDraft>> = flow

    init {
        scope.launch { store.hosts.collect(::prune) }
    }

    fun key(
        host: String,
        item: Item,
    ) = DraftKey(host, item.threadId, item.id)

    /** Drops the drafts of requests a loaded snapshot no longer lists as pending: answered, dismissed or deleted. */
    private fun prune(hosts: List<HostState>) {
        val snapshots = hosts.mapNotNull { host -> host.snapshot?.let { host.id to it } }.toMap()
        val kept =
            flow.value.filterKeys { key ->
                val snapshot = snapshots[key.host] ?: return@filterKeys true
                snapshot.items.any { it.threadId == key.thread && it.id == key.item && it.isPendingRequest }
            }
        if (kept.size != flow.value.size) flow.value = kept
    }

    private fun update(
        key: DraftKey,
        change: (QuestionDraft) -> QuestionDraft,
    ) {
        flow.value = flow.value + (key to change(flow.value[key] ?: QuestionDraft()))
    }

    fun set(
        host: String,
        item: Item,
        question: String,
        answer: Answer,
    ) = update(key(host, item)) { it.copy(answers = it.answers + (question to answer)) }

    fun answer(
        host: String,
        item: Item,
    ) = submit(key(host, item)) { draft -> store.answer(host, item.threadId, item.id, draft.answers) }

    /** Resolves the batch without sending the agent anything. */
    fun dismiss(
        host: String,
        item: Item,
    ) = submit(key(host, item)) { store.dismiss(host, item.threadId, item.id) }

    private fun submit(
        key: DraftKey,
        request: suspend (QuestionDraft) -> Unit,
    ) {
        val draft = flow.value[key] ?: QuestionDraft()
        if (draft.sending) return
        update(key) { it.copy(sending = true, error = null) }
        scope.launch {
            try {
                request(draft)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                // A request resolved meanwhile has no draft, and a late failure must not bring one back.
                if (key in flow.value) update(key) { it.copy(sending = false, error = failure.message) }
            }
        }
    }
}
