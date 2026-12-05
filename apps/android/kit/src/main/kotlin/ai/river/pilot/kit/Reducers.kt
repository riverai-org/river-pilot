package ai.river.pilot.kit

/**
 * Applies `river-pilot-event` payloads to a `Snapshot`, as `src/state.ts` does on
 * the desktop and `SnapshotReducer` does on iOS. The snapshot keeps only
 * control items and in-flight tools; transcript items live in
 * `TranscriptReducer`.
 */
object SnapshotReducer {
    fun applyMetadata(
        state: Snapshot,
        event: RuntimeEvent,
    ): Snapshot {
        val item = event.item
        if ((event.kind == "item" || event.kind == "notification") && item != null && !item.isMetadata) {
            if (item.kind != ItemKind.Tool) return state
            val items = state.items.filterNot { it.threadId == event.threadId && it.id == item.id }
            return if (items.size == state.items.size) state else state.copy(items = items)
        }
        return apply(state, event.copy(items = event.items?.filter { it.isMetadata }))
    }

    fun apply(
        initial: Snapshot,
        event: RuntimeEvent,
    ): Snapshot {
        if (event.kind == "sidebar") return SidebarReducer.apply(initial, event)
        var state = initial
        event.outstandingRequests?.let { state = state.copy(outstandingRequests = it) }
        if (event.kind == "call") return state
        if (event.kind == "retry") {
            val discarded = event.discarded.orEmpty().toSet()
            state = state.copy(threads = state.threads.map { if (it.id == event.threadId) it.copy(retry = event.retry) else it })
            if (discarded.isNotEmpty()) {
                state = state.copy(items = state.items.filterNot { it.threadId == event.threadId && it.id in discarded })
            }
            return state
        }
        if (event.kind == "threadDeleted") {
            return state.copy(
                alerts = state.alerts - event.threadId,
                outstandingRequests =
                    state.outstandingRequests?.filter { it.callerId != event.threadId && it.threadId != event.threadId },
                threads = state.threads.filterNot { it.id == event.threadId },
                retiredTitles = state.retiredTitles?.minus(event.threadId),
                sidebarThreads =
                    if (event.deleted == true) state.sidebarThreads?.filterNot { it.id == event.threadId } else state.sidebarThreads,
                items = state.items.filterNot { it.threadId == event.threadId },
                queued = state.queued.filterNot { it.threadId == event.threadId },
            )
        }
        event.queued?.let { queued ->
            return state.copy(queued = state.queued.filterNot { it.threadId == event.threadId } + queued)
        }
        event.thread?.let { thread ->
            event.items?.let { items ->
                state = state.copy(items = state.items.filterNot { it.threadId == event.threadId } + items)
            }
            return state.copy(
                threads =
                    (state.threads.filterNot { it.id == event.threadId } + thread)
                        .sortedWith(compareBy({ it.position }, { it.id })),
            )
        }
        state =
            state.copy(
                threads =
                    state.threads.map { thread ->
                        if (thread.id != event.threadId) return@map thread
                        var updated = thread
                        if (event.kind == "compacting") updated = updated.copy(compacting = event.compacting)
                        if (event.kind == "tools") {
                            updated = updated.copy(runningTools = event.running, waitingOnTools = event.waiting)
                        }
                        val status = event.status
                        if (status != null) {
                            updated = updated.copy(status = status)
                            if (!(status == ThreadStatus.Running || status == ThreadStatus.Waiting || status == ThreadStatus.Delegating)) {
                                updated = updated.copy(compacting = false, runningTools = emptyList(), waitingOnTools = false)
                            }
                        }
                        updated
                    },
            )
        event.item?.let { item ->
            val index = state.items.indexOfFirst { it.id == item.id && it.threadId == event.threadId }
            val previous = state.items.getOrNull(index)
            if (previous != null && previous.isControl && previous.state == ItemState.Resolved) return initial
            if (item.kind == ItemKind.System) {
                val was = if (previous?.kind == ItemKind.System && previous.state != ItemState.Resolved) 1 else 0
                val delta = (if (item.state != ItemState.Resolved) 1 else 0) - was
                if (delta != 0) {
                    val count = (state.alerts[event.threadId] ?: 0) + delta
                    state =
                        state.copy(alerts = if (count == 0) state.alerts - event.threadId else state.alerts + (event.threadId to count))
                }
            }
            state =
                if (previous != null) {
                    val merged = item.copy(at = previous.at ?: item.at)
                    state.copy(items = state.items.toMutableList().also { it[index] = merged })
                } else {
                    state.copy(items = state.items + item)
                }
        }
        if (event.status?.endsTurn == true) {
            state = state.copy(items = state.items.map { if (it.threadId == event.threadId) endTurn(it) else it })
        }
        return state
    }
}

internal fun endTurn(item: Item): Item =
    when {
        item.kind == ItemKind.Approval && item.state == ItemState.Pending -> item.copy(state = ItemState.Resolved)
        (item.kind == ItemKind.Reasoning || item.kind == ItemKind.Assistant) && item.state == ItemState.Running ->
            item.copy(state = ItemState.Complete)
        else -> item
    }

/**
 * Keeps one thread's transcript in `seq` order and applies live events to
 * it, as `src/transcripts.ts` does on the desktop.
 */
object TranscriptReducer {
    fun merge(
        current: List<Item>,
        incoming: List<Item>,
    ): List<Item> {
        val byId = LinkedHashMap<String, Item>()
        for (item in current) byId[item.id] = item
        for (item in incoming) byId[item.id] = mergeItem(byId[item.id], item)
        return uncovered(byId.values.sortedBy { it.seq ?: Long.MAX_VALUE })
    }

    /**
     * `items`, in seq order, without the tool calls and reasoning a work summary already counts:
     * a summary stands for every item from its `seq` through `work.through`, so one of them held
     * as an item of its own, as the snapshot holds a call in flight, would be counted twice. An
     * item the conversation shows is never inside a summary and is always kept.
     */
    private fun uncovered(items: List<Item>): List<Item> {
        if (items.none { it.work != null }) return items
        var through = Long.MIN_VALUE
        return items.filter { item ->
            val seq = item.seq ?: return@filter true
            val work = item.work
            if (work != null) {
                through = maxOf(through, work.through)
                true
            } else {
                seq > through || item.showsInConversation
            }
        }
    }

    fun mergeItem(
        previous: Item?,
        item: Item,
    ): Item {
        // A run is what the host counted when it was read: the newest read of it wins.
        if (item.work != null) return item
        // A run is named by its first item, so this is a live event for one of the items it counts. The run stays whole.
        if (previous?.work != null) return previous
        if (previous != null &&
            (previous.state == ItemState.Resolved || (previous.state == ItemState.Complete && item.state == ItemState.Running))
        ) {
            // A later page can supply answers that the first resolved record did not carry.
            if (!item.showsRecordedAnswers || (previous.showsRecordedAnswers && (!previous.recordedPreview || item.recordedPreview))) return previous
        }
        return wholeText(previous, item).copy(
            notification = item.notification ?: previous?.notification,
            reply = item.reply ?: previous?.reply,
            answers = item.answers ?: previous?.answers,
            seq = previous?.seq ?: item.seq,
            at = previous?.at ?: item.at,
        )
    }

    /**
     * `item`, with the whole text `previous` holds when `item` is the same write of it cut short:
     * a row read again carries the first 1 KiB of a reply whose rest was already read. The host
     * counts its writes of a reply in `rev`, so the same `rev`, length and beginning are the same
     * text. An item without `rev` or one still being written is read again.
     */
    fun wholeText(
        previous: Item?,
        incoming: Item,
    ): Item {
        // Question replies are immutable. A compact refresh or an old host may omit answers we
        // already hold whole. Keep only the recorded response, so other fields can still update.
        val item = if (previous != null && !previous.recordedPreview &&
            (incoming.recordedPreview || (previous.isQuestionReply && (incoming.message == null || incoming.isQuestionReply) && incoming.recordedQuestions.isEmpty())) &&
            previous.recordedQuestions.any { it.answer != null }
        ) {
            incoming.copy(message = previous.message, request = previous.request, answerTo = previous.answerTo, recordedPreview = false)
        } else if (previous?.isQuestionReply == true && incoming.message == null && incoming.answerTo == null) {
            incoming.copy(answerTo = previous.answerTo, message = previous.message)
        } else incoming
        val bytes = item.textBytes ?: return item
        if (previous == null || previous.textBytes != null || item.rev == null || previous.rev != item.rev) return item
        if (item.state != ItemState.Complete || !previous.text.startsWith(item.text)) return item
        if (previous.text.toByteArray(Charsets.UTF_8).size.toLong() != bytes) return item
        return item.copy(text = previous.text, textBytes = null)
    }

    fun apply(
        items: List<Item>,
        event: RuntimeEvent,
    ): List<Item> {
        if (event.kind == "threadDeleted") return emptyList()
        val discarded = event.discarded
        if (event.kind == "retry" && !discarded.isNullOrEmpty()) {
            val gone = discarded.toSet()
            return items.filterNot { it.id in gone }
        }
        val incoming = event.item
        if ((event.kind == "item" || event.kind == "notification") && incoming != null) {
            val index = items.indexOfFirst { it.id == incoming.id }
            if (index >= 0) {
                val merged = mergeItem(items[index], incoming)
                if (merged == items[index]) return items
                if (merged.seq == items[index].seq) return items.toMutableList().also { it[index] = merged }
            }
            return merge(items, listOf(incoming))
        }
        if (event.kind == "reply" && event.human == true && event.itemId != null) {
            // The host marks the final answer when the turn ends, as `src/transcripts.ts` applies it.
            val index = items.indexOfFirst { it.id == event.itemId }
            if (index < 0 || items[index].reply == true) return items
            return items.toMutableList().also { it[index] = items[index].copy(reply = true) }
        }
        val fresh = event.items
        // A thread event carries its items again, and a status event the ones the change settled:
        // a reply cut off by Stop arrives there with the text it ended with.
        val settled =
            if (fresh != null && (event.kind == "thread" || event.status != null)) {
                val loaded = items.mapTo(HashSet()) { it.id }
                merge(items, fresh.filter { it.id in loaded })
            } else {
                items
            }
        if (event.kind != "thread" && event.status?.endsTurn == true) return settled.map(::endTurn)
        return settled
    }
}

object SidebarReducer {
    fun apply(
        initial: Snapshot,
        event: RuntimeEvent,
    ): Snapshot {
        val updates = event.sidebar ?: return initial
        val current = initial.sidebarThreads ?: return initial
        val threads = HashMap<String, SidebarThread>()
        for (thread in current) threads.putIfAbsent(thread.id, thread)
        for (update in updates) {
            val replacement = update.thread
            val existing = threads[update.id]
            if (update.removed == true || update.deleted == true) {
                threads.remove(update.id)
            } else if (replacement != null && replacement.id == update.id) {
                if (replacement.placement == Placement.Retired) threads.remove(update.id) else threads[update.id] = replacement
            } else if (existing != null) {
                var thread: SidebarThread = existing
                update.status?.let { status ->
                    thread = thread.copy(status = status)
                    if (status.endsTurn) thread = thread.copy(compacting = false)
                }
                update.compacting?.let { thread = thread.copy(compacting = it) }
                threads[update.id] = thread
            }
        }
        return initial.copy(sidebarThreads = threads.values.sortedBy { it.id })
    }
}

object SidebarOrdering {
    fun threads(host: HostState): List<RiverPilotThread> {
        val threads = host.snapshot?.sidebarThreads?.map { it.thread } ?: host.snapshot?.threads ?: emptyList()
        return threads
            .filter { it.placement != Placement.Retired }
            .sortedWith(compareBy({ it.placement != Placement.Active }, { it.position }, { it.id }))
    }
}
