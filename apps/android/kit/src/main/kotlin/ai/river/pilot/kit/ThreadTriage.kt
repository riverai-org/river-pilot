package ai.river.pilot.kit

import java.time.Instant

private val ThreadRow.needsAttention: Boolean
    get() = attention == Attention.Waiting || mark == ThreadMark.Failed || mark == ThreadMark.Disconnected

/** Owner-scoped rows for cross-computer triage, search and addressing a message. */
object ThreadTriage {
    fun fleet(hosts: List<HostState>, includeBacklog: Boolean = false, orderingHost: String? = null, preferredOrderingHost: String? = null, liveHosts: Set<String>? = null): List<ThreadRow> {
        val owned = hosts.sortedBy { it.id }.flatMap { host ->
            val snapshot = host.snapshot ?: return@flatMap emptyList()
            val own = snapshot.threads.ifEmpty { snapshot.sidebarThreads.orEmpty().filter { it.host == host.id }.map { it.thread } }
            val activity = ActivityIndex(snapshot)
            // The host's warps: a live `river-pilot-warps` event renames them there, not in the snapshot.
            val warps = host.warps.associateBy { it.id }
            own.mapNotNull { thread ->
                if (thread.placement == Placement.Retired) return@mapNotNull null
                val attention = ThreadGrouping.attention(thread, activity.needsAttention(thread.id))
                val row = ThreadRow(host.id, host.name, host.online, thread, attention, warps[thread.warp]?.name, activity.label(thread),
                    alerts = snapshot.alerts[thread.id] ?: 0)
                row.takeIf { includeBacklog || thread.placement == Placement.Active || row.needsAttention }
            }
        }
        // Unlinked computers still appear in search. Append them in unified sidebar order.
        val order = mutableMapOf<ThreadKey, Int>()
        val children = mutableMapOf<ThreadKey, ChildWork>()
        fun append(display: String?) {
            for (section in ThreadGrouping.byWarp(hosts, display, preferredOrderingHost = preferredOrderingHost, liveHosts = liveHosts)) {
                for (row in section.rows) {
                    if (order.putIfAbsent(row.key, order.size) == null) row.childWork?.let { children[row.key] = it }
                }
            }
        }
        append(orderingHost)
        if (!ThreadGrouping.isAllHosts(orderingHost) && owned.any { it.key !in order }) append(null)
        return owned.map { row -> children[row.key]?.let { row.copy(childWork = it) } ?: row }
            .sortedBy { order[it.key] ?: Int.MAX_VALUE }
    }

    fun needsYou(fleet: List<ThreadRow>): List<ThreadRow> =
        fleet.filter { it.needsAttention }.sortedBy { if (it.attention == Attention.Waiting) 0 else 1 }

    fun chief(rows: List<ThreadRow>, host: String?): ThreadRow? =
        rows.firstOrNull { it.hostId == host && it.thread.delegate == true } ?: rows.firstOrNull { it.thread.delegate == true }

    /** Add activity labels without changing the display computer's family order. */
    fun sections(
        hosts: List<HostState>,
        hostId: String?,
        placement: Placement,
        preferredOrderingHost: String? = null,
        pairedHostNames: Map<String, String> = emptyMap(),
        liveHosts: Set<String>? = null,
    ): List<WarpSection> {
        val activity = hosts.associate { it.id to ActivityIndex(it.snapshot) }
        return ThreadGrouping.byWarp(hosts, hostId, placement, preferredOrderingHost, pairedHostNames, liveHosts).map { section ->
            section.copy(rows = section.rows.map { row -> row.copy(activity = (activity[row.hostId] ?: emptyActivity).label(row.thread)) })
        }
    }

    private val emptyActivity = ActivityIndex(null)

    private class ActivityIndex(private val snapshot: Snapshot?) {
        private val requests = snapshot?.items.orEmpty().filter { it.isPendingRequest }.associateByFirst { it.threadId }
        private val tools = snapshot?.items.orEmpty().mapNotNull { item -> item.tool?.let { item.id to it.name } }.toMap()
        private val children = snapshot?.threads.orEmpty().filter { it.isRunning }.mapNotNull { it.parent }.groupingBy { it }.eachCount()

        private fun hasAlert(threadId: String) = (snapshot?.alerts?.get(threadId) ?: 0) > 0

        fun needsAttention(threadId: String) = threadId in requests || hasAlert(threadId)

        fun label(thread: RiverPilotThread): String? {
            val tool = thread.runningTools?.lastOrNull()?.let { tools[it] ?: it }
            return activity(thread, requests[thread.id]?.kind, hasAlert(thread.id), tool, children[thread.id] ?: 0)
        }
    }

    private fun activity(thread: RiverPilotThread, request: ItemKind?, alert: Boolean, tool: String?, runningChildren: Int): String? =
        when {
            request == ItemKind.Approval -> "Needs your approval"
            request == ItemKind.Question || thread.status == ThreadStatus.Waiting -> "Asked you a question"
            alert -> "Has an alert for you"
            thread.status == ThreadStatus.Failed -> "Stopped before it finished"
            thread.status == ThreadStatus.Disconnected -> "Lost its connection"
            thread.status == ThreadStatus.Killed -> "Stopped"
            thread.status == ThreadStatus.Delegating -> when (runningChildren) {
                0 -> "Waiting on its subthreads"
                1 -> "Waiting on 1 subthread"
                else -> "Waiting on $runningChildren subthreads"
            }
            thread.compacting == true -> "Compacting its context"
            thread.status == ThreadStatus.Running && thread.retry?.unreachableSince != null ->
                "Model service unavailable, retrying"
            thread.status == ThreadStatus.Running && thread.retry != null -> "Retrying the model"
            thread.status == ThreadStatus.Running -> tool?.let { ToolKind.from(it).activity } ?: "Thinking"
            thread.unread -> "Finished"
            else -> null
        }

    data class Member(val row: ThreadRow, val depth: Int)
    data class Fold(val members: List<Member>, val quiet: Int)

    /** Rows already follow family order. Keep the whole family of a request, including its quiet parents. */
    fun fold(
        rows: List<ThreadRow>,
        expanded: Boolean,
        now: Instant,
        foldIdle: Boolean = true,
    ): Fold {
        val parents = if (rows.all { it.parentResolved }) null else ParentLookup(rows.map { it.key })
        val depthByKey = mutableMapOf<ThreadKey, Int>()
        val families = mutableListOf<MutableList<Member>>()
        for (row in rows) {
            val parentKey =
                if (row.parentResolved) row.resolvedParentKey
                else row.thread.parent?.let { parents?.resolveParentKey(row.hostId, it) }
            val depth = parentKey?.let { depthByKey[it] }?.plus(1) ?: 0
            if (depth == 0 || families.isEmpty()) families.add(mutableListOf())
            depthByKey[row.key] = depth
            families.last().add(Member(row, depth))
        }
        if (!foldIdle) return Fold(families.flatten(), 0)
        val cutoff = now.minusSeconds(3_600)
        val quiet = families.filter { family ->
            family.all { member ->
                val row = member.row
                val last = row.thread.lastUsedAt?.let { runCatching { Instant.parse(it) }.getOrNull() }
                row.attention == Attention.Idle && row.mark == ThreadMark.Quiet && row.thread.sidebarPending != true &&
                    row.thread.delegation != "result_ready" && (last == null || last < cutoff)
            }
        }
        if (quiet.size <= 4 || quiet.size == families.size) return Fold(families.flatten(), 0)
        val hidden = quiet.mapTo(hashSetOf()) { it.first().row.id }
        return Fold(if (expanded) families.flatten() else families.filterNot { it.first().row.id in hidden }.flatten(), quiet.size)
    }

    /** A collapsed warp skips a finished child's branch unless it contains the selection. */
    fun branchNeeds(rows: List<ThreadRow>, selected: ThreadKey?, count: (ThreadRow) -> Int): Int {
        if (rows.none { it.thread.delegation == "finished" }) return rows.sumOf(count)
        val subtotals = mutableMapOf<ThreadKey, Int>()
        var path = selected
        var total = 0
        for (row in rows.asReversed()) {
            val parent = row.resolvedParentKey
            if (parent != null && row.thread.delegation == "finished" && row.key != path) continue
            val needs = count(row) + (subtotals[row.key] ?: 0)
            if (parent == null) total += needs else subtotals[parent] = (subtotals[parent] ?: 0) + needs
            if (row.key == path) path = parent
        }
        return total
    }

    /** Backlog shows families separately, but the arrange sheet moves whole warps. */
    fun arrangeSections(sections: List<WarpSection>): List<WarpSection> {
        val seen = mutableSetOf<String>()
        return sections.filter { it.warpId == null || seen.add(it.warpId) }
    }

    /** move_warp takes the first thread of the block the moved warp must precede. */
    fun moveBefore(sections: List<WarpSection>, warp: String, target: Int): String? {
        val others = sections.filterNot { it.warpId == warp }
        val warps = others.filter { it.warpId != null }
        val next = warps.getOrNull(target) ?: warps.lastOrNull()?.let { others.getOrNull(others.indexOf(it) + 1) }
        return next?.rows?.firstOrNull()?.thread?.id
    }

    /** A transcript page can trail the live snapshot in either direction. */
    fun docked(thread: String, snapshot: List<Item>, items: List<Item>): List<Item> {
        fun Item.requestInThread(): Boolean = threadId == thread && (kind == ItemKind.Question || kind == ItemKind.Approval)
        val known = snapshot.asSequence().filter { it.requestInThread() }.associateBy { it.id }
        // Resolved requests can already be folded into work in the rendered transcript.
        val shown = items.asSequence().filter { it.requestInThread() }.associateBy { it.id }
        // A resolved version from either source takes precedence over the older pending copy.
        return (known.keys + shown.keys).mapNotNull { id ->
            val fresh = known[id]
            val loaded = shown[id]
            if (fresh?.isPendingRequest == false || loaded?.isPendingRequest == false) null else fresh ?: loaded
        }.sortedWith(compareBy({ it.at.orEmpty() }, { it.seq ?: Long.MAX_VALUE }, { it.id }))
    }

    /**
     * Keep the selected request across updates; when it leaves the list (answered, dismissed, or
     * snoozed), roll forward to the next surviving request, wrapping to the first if it was last.
     */
    fun advanceRequest(currentId: String?, previousIds: List<String>, currentIds: List<String>): Int {
        if (currentIds.isEmpty()) return 0
        if (currentId != null) {
            val kept = currentIds.indexOf(currentId)
            if (kept >= 0) return kept
            val oldIndex = previousIds.indexOf(currentId)
            if (oldIndex >= 0) {
                val present = currentIds.toSet()
                val nextId = previousIds.subList(oldIndex + 1, previousIds.size).firstOrNull { it in present }
                if (nextId != null) return currentIds.indexOf(nextId)
            }
        }
        return 0
    }
}
