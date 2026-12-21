package ai.river.pilot.kit

import java.time.Instant
import java.time.format.DateTimeParseException

enum class NeedFilter {
    All,
    Questions,
    Approvals,
    PullRequests,
    Actions,
}

enum class NeedPriority {
    P0,
    P1,
    P2,
    P3,
}

private fun Need.category(): NeedFilter =
    when {
        kind == "approval" -> NeedFilter.Approvals
        kind == "question" -> NeedFilter.Questions
        isPullRequest || (kind != "decision" && (declaredKind == "pr_approval" || pr != null)) ->
            NeedFilter.PullRequests
        isAction || !action.isNullOrBlank() -> NeedFilter.Actions
        else -> NeedFilter.Questions
    }

/** One request. A decision can supply context for a question, not another way to answer it. */
class InboxNeed internal constructor(val question: InboxQuestion?, val card: NeedCard?) {
    val id = question?.id ?: checkNotNull(card).id
    val threadKey = question?.threadKey ?: checkNotNull(card).threadKey
    val item = question?.item
    val need = card?.need
    val since = item?.at ?: need?.since
    internal val time =
        since
            ?.takeIf { it.isNotBlank() }
            ?.let {
                try {
                    Instant.parse(it)
                } catch (invalid: DateTimeParseException) {
                    null
                }
            }
    val filter =
        when {
            item?.kind == ItemKind.Approval -> NeedFilter.Approvals
            item != null -> NeedFilter.Questions
            else -> checkNotNull(need).category()
        }
    val priority =
        when (need?.priority) {
            "p0" -> NeedPriority.P0
            "p1" -> NeedPriority.P1
            "p2" -> NeedPriority.P2
            "p3" -> NeedPriority.P3
            else ->
                when (item?.kind) {
                    ItemKind.Approval -> NeedPriority.P0
                    ItemKind.Question -> NeedPriority.P1
                    else -> NeedPriority.P2
                }
        }
}

class NeedsInbox
private constructor(
    val requests: List<InboxNeed>,
    val dismissed: List<NeedCard>,
    val snoozed: List<InboxNeed> = emptyList(),
) {
    val openCount
        get() = requests.size

    val isEmpty
        get() = requests.isEmpty() && snoozed.isEmpty() && dismissed.isEmpty()

    private val counts = requests.groupingBy { it.filter }.eachCount()

    fun count(filter: NeedFilter) = if (filter == NeedFilter.All) openCount else counts[filter] ?: 0

    fun filtered(filter: NeedFilter) =
        if (filter == NeedFilter.All) requests else requests.filter { it.filter == filter }

    fun dismissedFor(filter: NeedFilter) =
        if (filter == NeedFilter.All) dismissed
        else dismissed.filter { it.need.category() == filter }

    companion object {
        /** The shell uses the same join without parsing dates or sorting the results. */
        fun openCount(
            hosts: List<HostState>,
            needs: Map<String, NeedsList>,
            snoozed: SnoozedRequests = SnoozedRequests(),
            nowMillis: Long = System.currentTimeMillis(),
        ): Int {
            var count = 0
            visit(
                hosts,
                needs,
                open = { row, _ ->
                    if (
                        row == null ||
                            !snoozed.isSnoozed(
                                row.threadKey.host,
                                row.threadKey.thread,
                                row.item.id,
                                nowMillis,
                            )
                    ) {
                        count++
                    }
                },
                dismissed = {},
            )
            return count
        }

        fun of(
            hosts: List<HostState>,
            needs: Map<String, NeedsList>,
            snoozed: SnoozedRequests = SnoozedRequests(),
            nowMillis: Long = System.currentTimeMillis(),
        ): NeedsInbox {
            val open = mutableListOf<InboxNeed>()
            val snoozedRows = mutableListOf<InboxNeed>()
            val dismissed = mutableListOf<NeedCard>()
            visit(
                hosts,
                needs,
                { row, card ->
                    val entry = InboxNeed(row, card)
                    if (
                        row != null &&
                            snoozed.isSnoozed(
                                row.threadKey.host,
                                row.threadKey.thread,
                                row.item.id,
                                nowMillis,
                            )
                    ) {
                        snoozedRows.add(entry)
                    } else {
                        open.add(entry)
                    }
                },
                dismissed::add,
            )
            val comparator =
                compareBy<InboxNeed> { it.priority }
                    .thenBy(nullsLast()) { it.time }
                    .thenBy { it.id }
            open.sortWith(comparator)
            snoozedRows.sortWith(
                compareBy<InboxNeed> { row ->
                        row.item?.let {
                            snoozed.untilMillis(
                                row.threadKey.host,
                                row.threadKey.thread,
                                it.id,
                                nowMillis,
                            )
                        } ?: Long.MAX_VALUE
                    }
                    .then(comparator)
            )
            dismissed.sortWith(compareBy({ it.need.since }, { it.id }))
            return NeedsInbox(open, dismissed, snoozedRows)
        }

        private fun visit(
            hosts: List<HostState>,
            needs: Map<String, NeedsList>,
            open: (InboxQuestion?, NeedCard?) -> Unit,
            dismissed: (NeedCard) -> Unit,
        ) {
            for (host in hosts) {
                if (host.snapshot == null) continue
                val rows = QuestionInbox.pending(host)
                val cards = needs[host.id]?.needs.orEmpty()
                if (cards.isEmpty()) {
                    rows.forEach { open(it, null) }
                    continue
                }
                // Both identifiers are scoped to a thread on this computer. Prefer exact item IDs.
                val aliases = rows.associateBy { it.item.threadId to it.item.id }.toMutableMap()
                for (row in rows) row.item.request?.let {
                    aliases.putIfAbsent(row.item.threadId to it.id, row)
                }
                val details = mutableMapOf<String, NeedCard>()
                val hidden = mutableSetOf<String>()
                val seen = mutableSetOf<Pair<String, String>>()
                for (need in cards) {
                    if (!seen.add(need.threadId to need.id)) continue
                    val row =
                        need.itemId?.let { aliases[need.threadId to it] }
                            ?: need.questionId?.let { aliases[need.threadId to it] }
                    val card = NeedCard(host.id, host.name, need)
                    when {
                        need.dismissed -> {
                            if (!need.legacy) dismissed(card)
                            if (row != null) hidden.add(row.id)
                        }
                        row != null -> {
                            // A decision carries richer context than a duplicate request summary.
                            if (!need.isRequest || row.id !in details) details[row.id] = card
                        }
                        !need.isRequest -> open(null, card)
                    }
                }
                for (row in rows) if (row.id !in hidden) open(row, details[row.id])
            }
        }

        /**
         * Keep the same request across reordering. Once resolved, prefer the next surviving one.
         */
        fun advance(id: String, old: List<String>, new: List<String>): String? {
            if (id in new) return id
            val index = old.indexOf(id)
            // A restored selection may no longer exist. Never focus an unrelated request.
            if (index < 0) return null
            val kept = new.toSet()
            return old.subList(index + 1, old.size).firstOrNull { it in kept }
                ?: old.subList(0, index).lastOrNull { it in kept }
        }
    }
}
