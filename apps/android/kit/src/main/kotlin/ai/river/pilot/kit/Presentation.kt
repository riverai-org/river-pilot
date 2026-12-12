package ai.river.pilot.kit

import kotlinx.serialization.Serializable
import kotlin.math.abs

/** Why a thread wants the user's eyes, from most to least pressing. */
enum class Attention {
    Waiting,
    Running,
    Unread,
    Idle,
}

data class ThreadRow(
    val hostId: String,
    val hostName: String,
    val hostOnline: Boolean,
    val thread: RiverPilotThread,
    val attention: Attention,
    val warpName: String?,
    val activity: String? = null,
    val parentResolved: Boolean = false,
    val resolvedParentKey: ThreadKey? = null,
) {
    val id: String get() = "$hostId/${thread.id}"
    val key: ThreadKey get() = ThreadKey(hostId, thread.id)
}

data class WarpSection(
    val id: String,
    val hostId: String,
    val warpId: String?,
    val placement: Placement,
    val title: String,
    val color: Int?,
    val rows: List<ThreadRow>,
)

internal fun Snapshot.pendingThreadIds(): Set<String> =
    items.asSequence().filter { it.isPendingRequest }.mapTo(hashSetOf()) { it.threadId }

private val UUID_HOST_ID = Regex("^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")

fun cleanHostDisplayName(raw: String?): String? =
    raw?.let(::displayPairingName)?.takeIf { it.isNotEmpty() && !UUID_HOST_ID.matches(it) }

/**
 * Resolves a child's `parent` ID to its owning [ThreadKey]: same-host always wins;
 * falls back to a cross-host key only when exactly one distinct host holds that thread ID.
 */
internal class ParentLookup(keys: Iterable<ThreadKey>) {
    private val present = HashSet<ThreadKey>()
    private val uniqueByThreadId = HashMap<String, ThreadKey>()

    init {
        val ambiguous = HashSet<String>()
        for (key in keys) {
            if (!present.add(key)) continue
            if (key.thread in ambiguous) continue
            val existing = uniqueByThreadId[key.thread]
            if (existing == null) {
                uniqueByThreadId[key.thread] = key
            } else if (existing != key) {
                uniqueByThreadId.remove(key.thread)
                ambiguous.add(key.thread)
            }
        }
    }

    fun resolveParentKey(childHostId: String, parentId: String): ThreadKey? {
        val sameHost = ThreadKey(childHostId, parentId)
        if (sameHost in present) return sameHost
        return uniqueByThreadId[parentId]
    }
}

object ThreadGrouping {
    const val ALL_HOSTS = "all"

    fun isAllHosts(hostId: String?): Boolean = hostId.isNullOrEmpty() || hostId == ALL_HOSTS

    fun attention(thread: RiverPilotThread, pending: Boolean): Attention =
        when {
            thread.status == ThreadStatus.Waiting || pending ->
                Attention.Waiting
            thread.status.isBusy || thread.compacting == true -> Attention.Running
            thread.unread -> Attention.Unread
            else -> Attention.Idle
        }

    /** Each desktop owns its sidebar order, including positions of replicated threads. */
    fun byWarp(
        hosts: List<HostState>,
        orderingHost: String? = null,
        placement: Placement? = null,
        preferredOrderingHost: String? = null,
        pairedHostNames: Map<String, String> = emptyMap(),
    ): List<WarpSection> {
        val owners = hosts.associateByFirst { it.id }
        val waitingByOwner = owners.mapValues { (_, owner) ->
            val snapshot = owner.snapshot ?: return@mapValues emptySet<String>()
            val pending = snapshot.pendingThreadIds()
            val alerted = snapshot.alerts.filterValues { it > 0 }.keys
            if (alerted.isEmpty()) pending else pending + alerted
        }
        val directOwned = buildMap {
            for (h in hosts) h.snapshot?.let { s ->
                for (t in s.threads) putIfAbsent(ThreadKey(h.id, t.id), t)
                for (r in s.sidebarThreads.orEmpty()) if (r.host == h.id) putIfAbsent(ThreadKey(h.id, r.id), r.thread)
            }
        }
        val retiredByOwner = hosts.associate { h ->
            h.id to (h.snapshot?.retiredTitles?.keys.orEmpty() + h.snapshot?.threads.orEmpty().filter { it.placement == Placement.Retired }.map { it.id })
        }
        val unified = isAllHosts(orderingHost)
        val orderedHosts = hosts.filter { it.snapshot != null && (unified || it.id == orderingHost) }
            .sortedWith(compareBy({ if (it.id == preferredOrderingHost) 0 else 1 }, { if (it.online) 0 else 1 }, { it.id }))
        val warpsById = (orderedHosts + hosts.sortedBy { it.id }).flatMap { it.warps }.associateByFirst { it.id }
        val allKeys = HashSet<ThreadKey>()
        val seenKeys = HashSet<ThreadKey>()
        val resolvedByKey = HashMap<ThreadKey, RiverPilotThread>()
        val entriesByHost =
            orderedHosts.mapIndexed { hostIndex, host ->
                val snapshot = host.snapshot!!
                val rawEntries =
                    (snapshot.sidebarThreads?.map { Triple(it.host, it.hostName, it.thread) }
                        ?: snapshot.threads.map { Triple(host.id, null, it) })
                        .filter { it.third.placement != Placement.Retired }
                        .sortedWith(compareBy({ it.third.placement != Placement.Active }, { it.third.position }, { it.third.id }, { it.first }))
                val resolved = mutableListOf<Triple<String, String?, RiverPilotThread>>()
                for ((ownerId, entryHostName, raw) in rawEntries) {
                    val dedupKey = ThreadKey(ownerId, raw.id)
                    if (dedupKey in seenKeys) continue
                    val direct = directOwned[dedupKey]
                    if (unified && ownerId != host.id && (direct?.placement == Placement.Retired || raw.id in retiredByOwner[ownerId].orEmpty())) continue
                    val thread =
                        when {
                            direct == null -> raw
                            unified -> direct.copy(position = raw.position)
                            else -> direct.copy(placement = raw.placement, position = raw.position, warp = raw.warp, parent = raw.parent)
                        }
                    if (thread.placement == Placement.Retired) continue
                    allKeys.add(dedupKey)
                    if (placement != null && thread.placement != placement) continue
                    seenKeys.add(dedupKey)
                    resolvedByKey[dedupKey] = thread
                    resolved.add(Triple(ownerId, entryHostName, thread))
                }
                Triple(hostIndex, host, resolved)
            }
        val parents = ParentLookup(allKeys)
        val sections = LinkedHashMap<String, WarpSection>()
        val rowsBySection = HashMap<String, MutableList<ThreadRow>>()
        val sectionByKey = HashMap<ThreadKey, String>()
        val loose = HashMap<Pair<ThreadKey, Placement>, String>()
        val lastLoose = HashMap<Placement, String>()
        for ((hostIndex, host, resolvedEntries) in entriesByHost) {
            val warps = host.warps.associateByFirst { it.id }
            var run: Pair<String, Placement>? = null
            for ((ownerId, entryHostName, thread) in resolvedEntries) {
                val dedupKey = ThreadKey(ownerId, thread.id)
                var curKey = dedupKey
                var curThread = thread
                val visited = hashSetOf(curKey)
                var ancestorSection: String? = null
                var ancestorWarp: String? = null
                while (true) {
                    val parentId = curThread.parent ?: break
                    val parentKey = parents.resolveParentKey(curKey.host, parentId) ?: break
                    if (ancestorSection == null) {
                        ancestorSection = sectionByKey[parentKey]?.takeIf { sections[it]?.placement == thread.placement }
                    }
                    val parent = resolvedByKey[parentKey] ?: break
                    if (ancestorWarp == null && parent.placement == thread.placement && parent.warp != null) {
                        ancestorWarp = parent.warp
                    }
                    if (!visited.add(parentKey)) break
                    curKey = parentKey
                    curThread = parent
                }
                val rootKey = curKey
                val effectiveWarp = thread.warp ?: ancestorWarp
                val rowWarp = thread.warp?.let { warps[it] ?: warpsById[it] }
                val sectionWarp = effectiveWarp?.let { warps[it] ?: warpsById[it] }
                val place = thread.placement.name.lowercase()
                val key = if (effectiveWarp != null) {
                    run = null
                    if (unified) "all/$place/warp/$effectiveWarp" else "${host.id}/$place/$effectiveWarp"
                } else {
                    val trailing = if (unified && hostIndex > 0) lastLoose[thread.placement]?.takeIf { sections[it]?.warpId == null } else null
                    val chosen = ancestorSection ?: loose[rootKey to thread.placement] ?: run?.takeIf { it.second == thread.placement }?.first ?: trailing
                        ?: if (unified) "all/$place/loose/${host.id}/${rootKey.thread}" else "${host.id}/$place/${rootKey.thread}"
                    if (sections[chosen]?.warpId == null) {
                        loose[rootKey to thread.placement] = chosen
                        run = chosen to thread.placement
                    } else {
                        run = null
                    }
                    chosen
                }
                sectionByKey.putIfAbsent(dedupKey, key)
                val owner = owners[ownerId]
                val hostName = cleanHostDisplayName(owner?.name) ?: cleanHostDisplayName(pairedHostNames[ownerId])
                    ?: cleanHostDisplayName(entryHostName) ?: hosts.ownerHostName(ownerId, thread.id, pairedHostNames[ownerId]) ?: ""
                val row =
                    ThreadRow(
                        hostId = ownerId,
                        hostName = hostName,
                        hostOnline = owner?.online == true,
                        thread = thread,
                        attention = attention(thread, thread.id in waitingByOwner[ownerId].orEmpty()),
                        warpName = rowWarp?.name,
                        parentResolved = true,
                        resolvedParentKey = thread.parent?.let { parents.resolveParentKey(ownerId, it) },
                    )
                val sectionHostId = if (!unified || effectiveWarp == null) host.id
                    else listOfNotNull(host, owner).firstOrNull { h -> h.warps.any { it.id == effectiveWarp } && h.snapshot?.capabilities?.warpEdits == true }?.id
                        ?: orderedHosts.firstOrNull { h -> h.warps.any { it.id == effectiveWarp } && h.snapshot?.capabilities?.warpEdits == true }?.id
                        ?: orderedHosts.firstOrNull { h -> h.warps.any { it.id == effectiveWarp } }?.id
                        ?: if (warps[effectiveWarp] != null) host.id else ownerId
                sections.getOrPut(key) {
                    lastLoose[thread.placement] = key
                    WarpSection(
                        id = key,
                        hostId = sectionHostId,
                        warpId = effectiveWarp,
                        placement = thread.placement,
                        title = sectionWarp?.name ?: if (effectiveWarp == null) "Threads" else "Warp",
                        color = sectionWarp?.color,
                        rows = emptyList(),
                    )
                }
                rowsBySection.getOrPut(key) { mutableListOf() }.add(row)
            }
        }
        return sections.values.map { it.copy(rows = familyOrder(rowsBySection[it.id].orEmpty(), parents)) }
    }

    private fun familyOrder(rows: List<ThreadRow>, parents: ParentLookup? = null): List<ThreadRow> {
        if (rows.none { it.thread.parent != null }) return rows.distinctBy { it.id }
        val byKey = rows.associateByFirst { it.key }
        val lookup = parents ?: if (rows.all { it.parentResolved }) null else ParentLookup(byKey.keys)
        fun parentOf(row: ThreadRow): ThreadRow? {
            val parentKey =
                if (row.parentResolved) row.resolvedParentKey
                else row.thread.parent?.let { lookup?.resolveParentKey(row.hostId, it) }
            return parentKey?.let { byKey[it] }
        }
        val children = HashMap<String, MutableList<ThreadRow>>()
        for (row in rows) parentOf(row)?.let { children.getOrPut(it.id) { mutableListOf() }.add(row) }
        val emitted = HashSet<String>()
        val result = mutableListOf<ThreadRow>()
        for (row in rows) {
            if (row.id in emitted) continue
            var root = row
            val ancestors = hashSetOf(root.id)
            while (true) {
                val parent = parentOf(root) ?: break
                if (!ancestors.add(parent.id)) { root = row; break }
                root = parent
            }
            val pending = ArrayDeque(listOf(root))
            while (true) {
                val member = pending.removeLastOrNull() ?: break
                if (!emitted.add(member.id)) continue
                result.add(member)
                pending.addAll(children[member.id].orEmpty().asReversed())
            }
        }
        return result
    }

    fun timeAgo(
        sinceMillis: Long,
        nowMillis: Long,
    ): String {
        val minutes = (nowMillis - sinceMillis) / 60_000
        if (minutes < 1) return "just now"
        if (minutes < 60) return "${minutes}m ago"
        val hours = minutes / 60
        return if (hours < 24) "${hours}h ago" else "${hours / 24}d ago"
    }
}

/**
 * Whether `hostId` belongs to a computer not paired with (and not advertised to) this phone.
 *
 * A host currently in `hosts` (online, syncing, or cached) or in `pairedHostIds` is known/paired,
 * never unpaired: while a paired host is temporarily unreachable or reconnecting, callers keep the
 * waiting/offline state instead of claiming it is not paired. When `pairedHostIds` is empty
 * (single-relay test harnesses), a missing host is treated as unpaired only once the relay is open
 * and another host has delivered its snapshot.
 */
fun isUnpairedHost(
    hostId: String,
    hosts: List<HostState>,
    pairedHostIds: Set<String>,
    connection: ConnectionState,
): Boolean {
    if (hosts.any { it.id == hostId }) return false
    if (hostId in pairedHostIds) return false
    if (pairedHostIds.isNotEmpty()) return true
    return connection == ConnectionState.Open && hosts.any { it.online && it.snapshot != null }
}

/**
 * Display name for `hostId` from live host state, a saved pairing, or optional sidebar host
 * metadata (`SidebarThread.hostName`, which current daemons do not yet emit), sanitized for
 * display. Returns null when only a raw host ID is known so callers fall back to "another
 * computer" rather than exposing a UUID.
 */
fun List<HostState>.ownerHostName(
    hostId: String,
    threadId: String? = null,
    pairedName: String? = null,
): String? {
    fun clean(raw: String?): String? = cleanHostDisplayName(raw)
    clean(firstOrNull { it.id == hostId }?.name)?.let { return it }
    clean(pairedName)?.let { return it }
    if (threadId != null) {
        firstNotNullOfOrNull { host ->
            host.snapshot?.sidebarById(threadId)?.takeIf { it.host == hostId }?.hostName?.let(::clean)
        }?.let { return it }
    }
    return firstNotNullOfOrNull { host ->
        host.snapshot?.sidebarThreads?.firstNotNullOfOrNull { row ->
            row.takeIf { it.host == hostId }?.hostName?.let(::clean)
        }
    }
}

/** The first value wins for a repeated key, as on iOS. */
internal fun <T, K> Iterable<T>.associateByFirst(key: (T) -> K): Map<K, T> {
    val result = LinkedHashMap<K, T>()
    for (value in this) result.putIfAbsent(key(value), value)
    return result
}

/** What the phone asked the host to do with a queued message, until the call settles. */
enum class QueuedChange(val note: String) {
    Sending("Sending…"),
    Deleting("Deleting…"),

    /** The host is asked to open it for editing, or to close the editor without a change. */
    Editing("Opening…"),
    Saving("Saving…"),
}

/** A message the phone sent that the host has not yet echoed back. */
@Serializable
data class PendingSend(
    val item: Item,
    val error: String? = null,
    val commandId: String? = null,
    val queuedAt: Long = 0,
    /** A send saved by a build from before steering waits for the turn, as it did then. */
    val delivery: Delivery = Delivery.Queue,
) {
    val id: String get() = item.id

    /** A send as every build has written it: it waits for the turn and carries no files. The store keeps no other delivery. */
    val isLegacyShape: Boolean get() = delivery == Delivery.Queue && item.attachments.isNullOrEmpty()

    /** The `send` this stands for; a command repeats it unchanged until the host answers. */
    fun action(thread: String): Action.Send = Action.Send(thread, item.id, item.text, delivery, item.attachments.orEmpty())

    companion object {
        /** Drops sends the transcript or queue now carries. */
        fun undelivered(
            pending: List<PendingSend>,
            items: List<Item>,
            queued: List<QueuedMessage>,
        ): List<PendingSend> {
            if (pending.isEmpty()) return pending
            val received = items.mapTo(HashSet()) { it.id }
            val enqueued = queued.mapTo(HashSet()) { it.id }
            val remaining = pending.filter { it.item.id !in received && it.item.id !in enqueued }
            return if (remaining.size == pending.size) pending else remaining
        }
    }
}

/**
 * The phone's conversation surface, in transcript order: the user's prompts, what the agent
 * wrote to the user, and pending requests. Tool calls, reasoning and background prose are
 * work, folded into one row and opened on a separate screen.
 */
sealed interface TranscriptEntry {
    val id: String

    data class Message(val item: Item) : TranscriptEntry {
        override val id: String get() = item.id
    }

    data class Work(val first: String, val itemIds: List<String>, val running: Boolean) : TranscriptEntry {
        override val id: String get() = "work-$first"
    }

    fun contains(itemId: String): Boolean =
        when (this) {
            is Message -> item.id == itemId
            is Work -> itemId in itemIds
        }

    companion object {
        private fun Item.showsAnswer(reply: Question, replyIsPreview: Boolean): Boolean {
            val answer = reply.answer ?: return true
            val shown = request?.questions.orEmpty().firstOrNull { it.id == reply.id }?.answer ?: return false
            return when {
                shown == answer -> true
                recordedPreview == replyIsPreview -> false
                recordedPreview -> Turns.matchesAnswerPreview(shown, answer)
                else -> Turns.matchesAnswerPreview(answer, shown)
            }
        }

        fun blocks(items: List<Item>): List<TranscriptEntry> {
            val entries = mutableListOf<TranscriptEntry>()
            var work = mutableListOf<String>()
            var running = false

            fun flush() {
                val first = work.firstOrNull() ?: return
                entries.add(Work(first, work, running))
                work = mutableListOf()
                running = false
            }
            val answeredCards = items.asSequence().filter { it.showsRecordedAnswers }.associateBy { it.id }
            val oldReplyIds = answeredCards.keys.associateBy { "answer-$it" }
            for (item in items) {
                if (item.kind == ItemKind.User || item.kind == ItemKind.Peer) {
                    val questionId = when {
                        item.isQuestionReply -> item.message?.question ?: item.answerTo
                        item.message == null -> oldReplyIds[item.id]
                        else -> null
                    }
                    val card = answeredCards[questionId]
                    if (card != null && item.recordedQuestions.all { card.showsAnswer(it, item.recordedPreview) }) continue
                }
                // Open alerts are rendered as dedicated AlertCards at the end of the conversation,
                // so never fold them into a phantom "Worked" row.
                if (item.isOpenAlert) continue
                if (item.showsInConversation) {
                    flush()
                    entries.add(Message(item))
                } else {
                    work.add(item.id)
                    running = running || item.state == ItemState.Running || item.state == ItemState.Pending
                }
            }
            flush()
            return entries
        }
    }
}

/** A visible row and the host history item it represents. */
data class TranscriptAnchor(
    val entryId: String,
    val itemId: String,
    val seq: Long,
) {
    fun restored(
        items: List<Item>,
        entries: List<TranscriptEntry>,
    ): TranscriptAnchor? {
        val item =
            items.firstOrNull { it.id == itemId && it.seq != null }
                ?: items.filter { it.seq != null }.minByOrNull { abs(it.seq!!.toDouble() - seq.toDouble()) }
                ?: return null
        val found = item.seq ?: return null
        val entry = entries.firstOrNull { it.contains(item.id) } ?: return null
        return TranscriptAnchor(entry.id, item.id, found)
    }

    companion object {
        fun capture(
            entryId: String,
            itemId: String? = null,
            items: List<Item>,
            entries: List<TranscriptEntry>,
        ): TranscriptAnchor? {
            val captured =
                when (val entry = entries.firstOrNull { it.id == entryId } ?: return null) {
                    is TranscriptEntry.Message -> if (itemId == null || itemId == entry.item.id) entry.item.id else return null
                    is TranscriptEntry.Work -> (itemId ?: entry.itemIds.firstOrNull())?.takeIf { it in entry.itemIds } ?: return null
                }
            val seq = items.firstOrNull { it.id == captured }?.seq ?: return null
            return TranscriptAnchor(entryId, captured, seq)
        }
    }
}

data class InboxQuestion(
    val hostId: String,
    val hostName: String,
    val threadTitle: String,
    val item: Item,
) {
    val id: String get() = "$hostId/${item.threadId}/${item.id}"
    val threadKey: ThreadKey get() = ThreadKey(hostId, item.threadId)
}

object QuestionInbox {
    fun rows(hosts: List<HostState>): List<InboxQuestion> =
        hosts
            .flatMap { host ->
                val snapshot = host.snapshot ?: return@flatMap emptyList()
                val titles = snapshot.threads.associateByFirst { it.id }
                snapshot.items.mapNotNull { item ->
                    val thread = titles[item.threadId]
                    if (item.isPendingRequest && thread != null) InboxQuestion(host.id, host.name, thread.title, item) else null
                }
            }.sortedWith(compareBy({ it.item.at ?: "" }, { it.id }))
}

/** One Needs you item of one host, as the inbox shows it. */
data class NeedCard(
    val hostId: String,
    val hostName: String,
    val need: Need,
) {
    val id: String get() = "$hostId/${need.id}"
    val threadKey: ThreadKey get() = ThreadKey(hostId, need.threadId)
}

/**
 * What the inbox shows of the hosts' Needs you lists beside the questions and approvals the
 * snapshots carry. A question or approval is the snapshot's item and has no card here. A decision
 * whose question is pending is that question's row, which `decisions` gives its context; any
 * other item is a card. A dismissed item is a card in `dismissed`, and its question leaves `rows`.
 */
data class NeedsInbox(
    val rows: List<InboxQuestion>,
    /** The decision each question row answers, by the row's ID. */
    val decisions: Map<String, NeedCard>,
    val open: List<NeedCard>,
    val dismissed: List<NeedCard>,
) {
    val isEmpty: Boolean get() = rows.isEmpty() && open.isEmpty() && dismissed.isEmpty()

    companion object {
        fun of(
            hosts: List<HostState>,
            needs: Map<String, NeedsList>,
        ): NeedsInbox {
            val rows = QuestionInbox.rows(hosts)
            val byQuestion = rows.associateByFirst { it.threadKey to it.item.id }
            val decisions = HashMap<String, NeedCard>()
            val hidden = HashSet<String>()
            val open = ArrayList<NeedCard>()
            val dismissed = ArrayList<NeedCard>()
            for (host in hosts) {
                for (need in needs[host.id]?.needs.orEmpty()) {
                    if (need.isRequest) continue
                    val card = NeedCard(host.id, host.name, need)
                    val row = need.questionId?.let { byQuestion[card.threadKey to it] }
                    when {
                        need.dismissed -> {
                            dismissed.add(card)
                            row?.let { hidden.add(it.id) }
                        }
                        row != null -> decisions[row.id] = card
                        else -> open.add(card)
                    }
                }
            }
            val oldestFirst = compareBy<NeedCard>({ it.need.since }, { it.id })
            return NeedsInbox(rows.filterNot { it.id in hidden }, decisions, open.sortedWith(oldestFirst), dismissed.sortedWith(oldestFirst))
        }
    }
}

/** What the phone says before and after Stop All and Resume, as the desktop's confirmation and status line do. */
object StopAllReport {
    private fun count(
        count: Int,
        one: String,
        many: String,
    ) = "$count ${if (count == 1) one else many}"

    private fun sanitizeFailure(raw: String, hosts: List<HostState>, pairedHostNames: Map<String, String>): Pair<Boolean, String> {
        val idx = raw.indexOf(':')
        if (idx > 0) {
            val head = raw.substring(0, idx).trim()
            val rest = raw.substring(idx + 1).trim()
            if (UUID_HOST_ID.matches(head)) {
                val knownHost = hosts.any { it.id == head || head in linkedHostIds(it) } || head in pairedHostNames
                if (knownHost) {
                    val label = hosts.ownerHostName(head, pairedName = pairedHostNames[head]) ?: "Another computer"
                    return false to "$label: $rest"
                }
                return true to "A thread: $rest"
            }
            cleanHostDisplayName(head)?.let { return false to "$it: $rest" }
        }
        return false to (displayPairingName(raw).ifEmpty { "Unknown error" })
    }

    private fun missed(failures: List<String>, hosts: List<HostState> = emptyList(), pairedHostNames: Map<String, String> = emptyMap()): String {
        if (failures.isEmpty()) return ""
        val (threadErrs, hostErrs) = failures.map { sanitizeFailure(it, hosts, pairedHostNames) }.partition { it.first }
        return buildString {
            if (hostErrs.isNotEmpty()) append(" ${count(hostErrs.size, "computer error", "computer errors")}: ${hostErrs.joinToString("; ") { it.second }}.")
            if (threadErrs.isNotEmpty()) append(" ${count(threadErrs.size, "thread error", "thread errors")}: ${threadErrs.joinToString("; ") { it.second }}.")
        }
    }

    private fun isDirect(hostId: String, directHostIds: Set<String>?): Boolean =
        directHostIds == null || hostId in directHostIds

    /** Peer host IDs linked to [host] via its replicated sidebar rows (empty when routed through a hub proxy). */
    fun linkedHostIds(host: HostState, directHostIds: Set<String>? = null): Set<String> =
        if (!isDirect(host.id, directHostIds)) emptySet()
        else host.snapshot?.sidebarThreads.orEmpty().mapTo(LinkedHashSet()) { it.host }.apply { remove(host.id) }

    /** Picker display label including linked computers when [host] forwards Stop All / Resume to them. */
    fun pickerLabel(
        host: HostState,
        allHosts: List<HostState>,
        pairedHostNames: Map<String, String> = emptyMap(),
        directHostIds: Set<String>? = null,
    ): String {
        val base = cleanHostDisplayName(host.name) ?: cleanHostDisplayName(pairedHostNames[host.id]) ?: "A computer"
        val linked = linkedHostIds(host, directHostIds).sorted()
        if (linked.isEmpty()) return base
        val names = linked.mapNotNull { allHosts.ownerHostName(it, pairedName = pairedHostNames[it]) }
        return if (names.size == linked.size && names.size <= 2) "$base (+ ${names.joinToString(", ")})" else "$base and linked computers"
    }

    /** Running turns and queued messages across [targets] and every host linked to them (deduplicated). */
    fun counts(
        targets: List<HostState>,
        allHosts: List<HostState>,
        directHostIds: Set<String>? = null,
    ): Pair<Int, Int> {
        val directTargets = targets.filter { isDirect(it.id, directHostIds) }
        val coveredIds = targets.flatMapTo(LinkedHashSet()) { linkedHostIds(it, directHostIds) + it.id }
        val known = allHosts.filter { it.id in coveredIds && it.snapshot != null }
        val knownIds = known.mapTo(HashSet()) { it.id }
        val runningKnown = known.sumOf { h -> h.snapshot?.threads.orEmpty().count { it.isRunning } }
        val runningLinked = directTargets.flatMap { it.snapshot?.sidebarThreads.orEmpty() }
            .filter { it.host !in knownIds }.distinctBy { ThreadKey(it.host, it.id) }.count { it.status.isBusy }
        val queued = known.sumOf { h -> h.snapshot?.queued.orEmpty().size }
        return (runningKnown + runningLinked) to queued
    }

    /** What Stop All will do, from what the phone holds of `host`: its running turns and queued messages. */
    fun confirmation(
        host: String,
        running: Int,
        queued: Int,
        includesLinked: Boolean = true,
    ): String =
        listOfNotNull(
            "Every running turn on ${if (includesLinked) "$host and the hosts linked to it" else host} stops, and its persistent threads stop ticking.",
            "${count(running, "turn is", "turns are")} running on $host now.",
            "${count(queued, "queued message stays", "queued messages stay")} queued.".takeIf { queued > 0 },
            "Resume stopped threads brings them back.",
        ).joinToString(" ")

    fun confirmation(
        hosts: List<HostState>,
        allHosts: List<HostState> = hosts,
        pairedHostNames: Map<String, String> = emptyMap(),
        directHostIds: Set<String>? = null,
    ): String {
        val (running, queued) = counts(hosts, allHosts, directHostIds)
        if (hosts.size == 1) {
            return confirmation(
                pickerLabel(hosts[0], allHosts, pairedHostNames, directHostIds),
                running,
                queued,
                includesLinked = isDirect(hosts[0].id, directHostIds),
            )
        }
        return listOfNotNull(
            "Every running turn on all ${hosts.size} computers stops, and their persistent threads stop ticking.",
            "${count(running, "turn is", "turns are")} running now.",
            "${count(queued, "queued message stays", "queued messages stay")} queued.".takeIf { queued > 0 },
            "Resume stopped threads brings them back.",
        ).joinToString(" ")
    }

    fun stopped(result: StoppedAll, hosts: List<HostState> = emptyList(), pairedHostNames: Map<String, String> = emptyMap()): String {
        val total = result.stopped + result.paused
        val suffix = missed(result.failures, hosts, pairedHostNames)
        if (total == 0) {
            return if (suffix.isEmpty()) "Nothing is running." else "Couldn't confirm Stop all.$suffix"
        }
        return "Stopped ${count(total, "thread", "threads")}. Resume stopped threads brings them back.$suffix"
    }

    fun stoppedAll(succeeded: Int, result: StoppedAll, hosts: List<HostState> = emptyList(), pairedHostNames: Map<String, String> = emptyMap()): String =
        if (succeeded == 0) "Could not stop threads: ${result.failures.joinToString("; ") { sanitizeFailure(it, hosts, pairedHostNames).second }}." else stopped(result, hosts, pairedHostNames)

    fun resumed(result: ResumedAll, hosts: List<HostState> = emptyList(), pairedHostNames: Map<String, String> = emptyMap()): String {
        val suffix = missed(result.failures, hosts, pairedHostNames)
        if (result.resumed == 0) {
            return if (suffix.isEmpty()) "Nothing was stopped by Stop all." else "Couldn't confirm Resume.$suffix"
        }
        return "Resumed ${count(result.resumed, "thread", "threads")}.$suffix"
    }

    fun resumedAll(succeeded: Int, result: ResumedAll, hosts: List<HostState> = emptyList(), pairedHostNames: Map<String, String> = emptyMap()): String =
        if (succeeded == 0) "Could not resume threads: ${result.failures.joinToString("; ") { sanitizeFailure(it, hosts, pairedHostNames).second }}." else resumed(result, hosts, pairedHostNames)
}

/** Shows "offline" only after a sustained outage, so brief gaps leave the page in place. */
data class ConnectionNotice(
    val available: Boolean = false,
    val unavailableSince: Long? = null,
    val recoveredAt: Long? = null,
) {
    fun update(
        available: Boolean,
        nowMillis: Long,
    ): ConnectionNotice =
        if (available) {
            copy(available = true, recoveredAt = recoveredAt ?: nowMillis)
        } else {
            val since =
                if (recoveredAt != null && nowMillis - recoveredAt >= 30_000) nowMillis else unavailableSince ?: nowMillis
            ConnectionNotice(available = false, unavailableSince = since, recoveredAt = null)
        }

    fun isVisible(nowMillis: Long): Boolean = !available && unavailableSince?.let { nowMillis - it >= 8_000 } == true
}

/** What the user is told about an action whose effect only the host can confirm. */
enum class ActionFeedback {
    Ready,
    Unsent,
    Pending,
    Unknown,
    Unconfirmed,
    ;

    val canSubmit: Boolean get() = this != Pending && this != Unknown

    fun title(
        ready: String,
        pending: String,
    ): String = if (this == Pending || this == Unknown) pending else ready

    companion object {
        fun of(error: Throwable): ActionFeedback = if (error is RelayError.NotConnected) Unsent else Unknown
    }
}

/** One submit at a time; a failure whose effect is unknown waits for the host's next snapshot. */
data class ActionSubmission(
    val feedback: ActionFeedback = ActionFeedback.Ready,
    val request: Int? = null,
    private val issued: Int = 0,
) {
    /** The submission to store and the request id to pass to `fail`, or null when one is in flight. */
    fun begin(): ActionSubmission? = if (feedback.canSubmit) copy(feedback = ActionFeedback.Pending, request = issued + 1, issued = issued + 1) else null

    fun fail(
        id: Int,
        error: Throwable,
    ): ActionSubmission = if (request == id) copy(feedback = ActionFeedback.of(error)) else this

    fun reconcile(effectConfirmed: Boolean): ActionSubmission =
        when {
            effectConfirmed -> copy(feedback = ActionFeedback.Ready, request = null)
            feedback == ActionFeedback.Unknown -> copy(feedback = ActionFeedback.Unconfirmed, request = null)
            else -> this
        }
}

/** One failed attempt to reach River Pilot. */
data class ConnectionFailure(
    val reason: String,
    val atMillis: Long,
)

/**
 * Whether an open thread shows the host's newest messages, and if not, what
 * the app is doing about it. The screen shows this at once, with no grace
 * period: a reader returning to the app must see that it is still fetching.
 */
sealed interface ThreadSyncStatus {
    /** No connection to River Pilot; `reason` is the last failure once an attempt has failed. */
    data class Reconnecting(val reason: String?) : ThreadSyncStatus

    /**
     * River Pilot is connected and this thread's desktop is not. `name` and `lastSeenMillis` are
     * null for a desktop the connection has not listed since the app started, as for a thread
     * another desktop's sidebar names.
     */
    data class HostAway(val name: String?, val lastSeenMillis: Long?) : ThreadSyncStatus

    /** Connected, and the thread list or this thread's messages are being fetched. */
    data object Checking : ThreadSyncStatus

    /** Connected and loaded: new messages arrive as they are written. */
    data object UpToDate : ThreadSyncStatus

    /** Fetching failed; the screen's own retry control says how to try again. */
    data class Failed(val reason: String) : ThreadSyncStatus

    /** The host's thread list is loaded and does not have this thread: nothing is on its way. */
    data object Gone : ThreadSyncStatus

    val isBusy: Boolean get() = this is Reconnecting || this is Checking

    companion object {
        fun of(
            connection: ConnectionState,
            host: HostState?,
            thread: String,
            transcript: TranscriptState,
        ): ThreadSyncStatus =
            when {
                connection is ConnectionState.Offline -> Reconnecting(connection.reason)
                connection != ConnectionState.Open -> Reconnecting(null)
                host == null -> HostAway(null, null)
                !host.online -> HostAway(host.name, host.lastSeen)
                host.error != null -> Failed(host.error)
                host.syncing || host.snapshot == null -> Checking
                // The store loads no messages for a thread the host does not list.
                host.thread(thread) == null -> Gone
                transcript.loading -> Checking
                transcript.error != null -> Failed(transcript.error)
                // The store starts the load in the task that publishes the snapshot, so this lasts no time.
                !transcript.loaded || transcript.generation != host.syncGeneration -> Checking
                else -> UpToDate
            }
    }
}

/**
 * Dragging up past the newest message asks for a refresh. `threshold` is how far the finger
 * must travel with nothing left to scroll. One gesture asks once, however the finger moves
 * after that.
 *
 * A move back down that the caller reports starts the distance again. Android's stretch at the
 * end of a list absorbs such a move without reporting it, so there two pulls in one gesture
 * add up; the reader pulled that far either way.
 */
class PullUpRefresh(
    private val threshold: Float,
) {
    private var pulled = 0f
    private var asked = false

    /**
     * `beyond` is the upward distance the list could not scroll in this step; negative when the
     * finger moved back down. True when to refresh.
     */
    fun dragged(beyond: Float): Boolean {
        if (beyond < 0f) pulled = 0f
        if (beyond <= 0f || asked) return false
        pulled += beyond
        if (pulled < threshold) return false
        asked = true
        return true
    }

    /** The list scrolled, so the finger is no longer past the end: the distance starts again. */
    fun scrolled() {
        pulled = 0f
    }

    /** The finger lifted: the next gesture may ask again. */
    fun released() {
        pulled = 0f
        asked = false
    }
}

/** What the app does with the socket and the hosts' data when it returns to the front. */
enum class SocketCheck {
    /** Open a new socket at once; the old one is not trusted. Every host is loaded again on it. */
    Replace,

    /** Probe the socket and reload every host, in case events were missed. */
    ProbeAndResync,

    /**
     * Probe the socket, which was opened a moment ago, and reload the hosts that have nothing on
     * its way: what is loading on it is left to finish.
     */
    ProbeAndSettle,
}

/**
 * Decides when the socket is replaced without being probed. In the background the system
 * may freeze the app or cut its socket with no close frame, so after `staleAfter` there the
 * socket is not trusted. One replacement covers what follows it for `keepReplaced`: coming back
 * again a moment later must not cut the connection just opened and the loads on it. Times are
 * milliseconds of a clock that counts while the device sleeps.
 */
class SocketFreshness(
    private val staleAfter: Long = 5_000,
    private val keepReplaced: Long = 30_000,
) {
    private var backgroundedAt: Long? = null
    private var replacedAt: Long? = null

    val inBackground: Boolean get() = backgroundedAt != null

    fun backgrounded(now: Long) {
        backgroundedAt = now
    }

    /** `Replace` is recorded here: on the way to the front the caller always replaces. */
    fun foregrounded(now: Long): SocketCheck {
        val stale = isStale(now)
        backgroundedAt = null
        if (!stale) return SocketCheck.ProbeAndResync
        if (isRecent(now)) return SocketCheck.ProbeAndSettle
        replacedAt = now
        return SocketCheck.Replace
    }

    private fun isStale(now: Long): Boolean = backgroundedAt?.let { now - it >= staleAfter } == true

    private fun isRecent(now: Long): Boolean = replacedAt?.let { now - it < keepReplaced } == true
}
