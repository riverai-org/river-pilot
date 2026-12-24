package ai.river.pilot.kit

import java.time.Instant
import java.time.format.DateTimeParseException

/** A `notify_user` message that answers what the user typed while the thread worked. */
data class AnswerLink(
    val answer: Item,
    /** The message it answers, when the transcript holds it. */
    val question: Item?,
    /** Only folded work lies between them, so the answer needs no quote of the question. */
    val adjacent: Boolean,
)

data class AnswerLinks(
    /** By the answer's id. */
    val answers: Map<String, AnswerLink>,
    /** By the question's id: the first answer to it. */
    val questions: Map<String, AnswerLink>,
)

/** What a finished turn took, for the footer line under its last reply (matching iOS TurnTotals). */
data class TurnTotals(
    val startedAt: String?,
    val endedAt: String?,
    val tools: Int,
) {
    val durationMillis: Long?
        get() {
            val start = startedAt?.let { runCatching { Instant.parse(it).toEpochMilli() }.getOrNull() } ?: return null
            val end = endedAt?.let { runCatching { Instant.parse(it).toEpochMilli() }.getOrNull() } ?: return null
            return (end - start).takeIf { it >= 0 }
        }

    /** "19 min. · 2 tool calls"; null when neither duration nor tools are known. */
    val label: String?
        get() {
            val parts =
                listOfNotNull(
                    durationMillis?.let { TurnReading.formatWorkLength(it) },
                    tools.takeIf { it > 0 }?.let { if (it == 1) "1 tool call" else "$it tool calls" },
                )
            return parts.takeIf { it.isNotEmpty() }?.joinToString(" · ")
        }
}

/**
 * How a turn reads in the conversation, as the desktop draws it: which reply concludes a turn's
 * work (`src/transcriptView.ts`), which message answers which (`src/answers.ts`), and one line
 * for a run of work (`src/WorkBlock.tsx`).
 */
object TurnReading {
    /**
     * The reply that concludes each turn that did work: the turn's last message from the agent
     * after its last tool call or reasoning. A turn that has not ended has none yet: `unfinished`
     * is a thread that runs, waits on an answer or waits on other threads.
     *
     * It reads the items and not the conversation's rows, because a "Working" row also folds what
     * is not work: a notice, a message from another thread, a settled question.
     */
    fun conclusions(
        items: List<Item>,
        unfinished: Boolean,
    ): Set<String> {
        val conclusions = HashSet<String>()
        var worked = false
        var last: String? = null

        fun finish() {
            val id = last
            if (worked && id != null) conclusions.add(id)
            worked = false
            last = null
        }
        for (item in items) {
            when {
                item.kind == ItemKind.User && item.notice != true -> finish()
                // A run the host summed up names its last tool call. Without one it may hold only
                // what is not work, such as a notice after the reply, so it decides nothing.
                item.work != null && item.work.lastTool == null -> Unit
                item.kind == ItemKind.Tool || item.kind == ItemKind.Reasoning -> {
                    worked = true
                    last = null
                }
                item.isUpdate -> last = item.id
            }
        }
        if (!unfinished) finish()
        return conclusions
    }

    /** Pairs each answer the conversation shows with the message it answers. */
    fun answerLinks(entries: List<TranscriptEntry>): AnswerLinks {
        val position = HashMap<String, Int>()
        entries.forEachIndexed { index, entry ->
            if (entry is TranscriptEntry.Message && entry.item.kind == ItemKind.User) position[entry.item.id] = index
        }
        val answers = LinkedHashMap<String, AnswerLink>()
        val questions = LinkedHashMap<String, AnswerLink>()
        entries.forEachIndexed { index, entry ->
            val item = (entry as? TranscriptEntry.Message)?.item ?: return@forEachIndexed
            val asked = item.answers ?: return@forEachIndexed
            if (item.kind != ItemKind.Assistant) return@forEachIndexed
            val at = position[asked]
            val question = at?.let { (entries[it] as TranscriptEntry.Message).item }
            val adjacent = at != null && at < index && entries.subList(at + 1, index).all { it is TranscriptEntry.Work }
            val link = AnswerLink(item, question, adjacent)
            answers[item.id] = link
            if (question != null) questions.putIfAbsent(question.id, link)
        }
        return AnswerLinks(answers, questions)
    }

    /** The clock changes each second. Parse the run's calls and times only when its items change. */
    class WorkActivity(val items: List<Item>) {
        private val start = items.mapNotNull { millis(it.at) }.minOrNull()
        private val end = items.mapNotNull { millis(it.doneAt ?: it.at) }.maxOrNull()
        val duration: String? = if (start == null || end == null) null else formatDuration((end - start).coerceAtLeast(1000))
        val current = items.lastOrNull { it.isToolInFlight || (it.work?.unfinished ?: 0) > 0 }
            ?.let { item ->
                item.tool?.title(active = true) ?: item.work?.lastTool?.let { name ->
                    val kind = ToolKind.from(name)
                    if (kind == ToolKind.Other) name else kind.activity
                }
            } ?: "Thinking"
        val eventCount: Int
        private val outcomes: List<String>

        init {
            val read = mutableSetOf<String>()
            val edited = mutableSetOf<String>()
            var commands = 0
            var searches = 0
            var otherTools = 0
            var folded = 0
            var events = 0
            for (item in items) {
                events += item.work?.events ?: 1
                if (item.work != null) {
                    folded += item.work.events
                    continue
                }
                if (item.kind != ItemKind.Tool) continue
                val tool = item.tool
                val kind = tool?.let { ToolKind.from(it.name) }
                when (kind) {
                    ToolKind.Command -> commands++
                    ToolKind.Read, ToolKind.Edit -> {
                        val files = tool.namedArguments().paths()
                        if (files.isEmpty()) otherTools++
                        else if (kind == ToolKind.Read) read += files
                        else edited += files
                    }
                    ToolKind.Search, ToolKind.Web -> searches++
                    else -> otherTools++
                }
            }
            eventCount = events
            outcomes = buildList {
                fun part(count: Int, verb: String, noun: String, plural: String = noun + "s") {
                    if (count > 0) add("$verb $count " + if (count == 1) noun else plural)
                }
                part(read.size, "read", "file")
                part(edited.size, "edited", "file")
                part(commands, "ran", "command")
                part(searches, "ran", "search", "searches")
                part(otherTools, "used", "tool")
                // The compact host row carries an event count, without the kinds of those steps.
                val steps = if (isEmpty()) eventCount else folded
                if (steps > 0) add(if (steps == 1) "1 step" else "$steps steps")
            }
        }

        fun elapsed(nowMillis: Long): String? =
            start?.let { formatDuration(maxOf(end ?: nowMillis, nowMillis) - it) }?.takeIf { it.isNotEmpty() }

        fun label(running: Boolean, nowMillis: Long): String {
            val lead = if (running) {
                elapsed(nowMillis)?.let { "$it so far" }
            } else {
                duration?.let { "Worked for $it" } ?: "Worked"
            }
            return (listOfNotNull(lead) + outcomes).joinToString(" · ")
        }

        /** Completed runs use the largest unit; live work shows an advancing clock. */
        fun summaryLabel(running: Boolean, nowMillis: Long): String {
            val lead =
                if (running) {
                    start?.let {
                        val seconds = ((nowMillis - it + 500) / 1000).coerceAtLeast(1)
                        val minutes = seconds / 60
                        val clock = buildString {
                            if (minutes >= 60) append("${minutes / 60}h ")
                            if (minutes > 0) append("${(minutes % 60).toString().padStart(if (minutes >= 60) 2 else 1, '0')}m ")
                            append("${(seconds % 60).toString().padStart(if (minutes > 0) 2 else 1, '0')}s")
                        }
                        "$clock so far"
                    } ?: "Starting…"
                } else {
                    if (start != null && end != null) "Worked ${formatWorkLength((end - start).coerceAtLeast(1000))}"
                    else "Worked"
                }
            return (listOf(lead) + outcomes).joinToString(" · ")
        }
    }

    /** Totals for each finished turn that ran tools, keyed by the turn's last entry ID. */
    fun turnTotals(
        entries: List<TranscriptEntry>,
        workActivities: Map<String, WorkActivity>,
        running: Boolean,
    ): Map<String, TurnTotals> {
        val footers = HashMap<String, TurnTotals>()
        var open = false
        var start: String? = null
        var end: String? = null
        var tools = 0
        var summarized = false
        var last: String? = null
        var lastIsReply = false

        fun close() {
            val id = last
            if (open && (tools > 0 || summarized) && lastIsReply && id != null) {
                footers[id] = TurnTotals(start, end, if (summarized) 0 else tools)
            }
        }

        for (entry in entries) {
            when (entry) {
                is TranscriptEntry.Message -> {
                    val item = entry.item
                    if (item.kind == ItemKind.User && item.from == null && item.notice != true) {
                        close()
                        open = true
                        start = item.at
                        end = null
                        tools = 0
                        summarized = false
                        last = null
                        lastIsReply = false
                    } else {
                        end = item.doneAt ?: item.at ?: end
                        last = entry.id
                        lastIsReply = item.kind == ItemKind.Assistant && item.state == ItemState.Complete
                    }
                }
                is TranscriptEntry.Work -> {
                    val items = workActivities[entry.id]?.items.orEmpty()
                    for (item in items) {
                        // Compact history mixes tool calls and reasoning in one event count.
                        if (item.work != null) summarized = true
                        else if (item.kind == ItemKind.Tool) tools++
                        end = item.doneAt ?: item.at ?: end
                    }
                    last = entry.id
                    lastIsReply = false
                }
            }
        }
        if (!running) close()
        return footers
    }

    /** Largest-unit duration matching iOS WorkSummary.length: "40 sec.", "11 min.", "2 hr.". */
    fun formatWorkLength(milliseconds: Long): String {
        val seconds = (milliseconds.coerceAtLeast(1000) + 500) / 1000
        if (seconds < 60) return "$seconds sec."
        val minutes = (seconds + 30) / 60
        if (minutes < 60) return "$minutes min."
        val hours = (minutes + 30) / 60
        return "$hours hr."
    }

    /** A duration as the desktop writes it: "37s", "4m12s", "2h5m", "3d4h"; nothing under a second. */
    fun formatDuration(milliseconds: Long): String {
        val seconds = milliseconds / 1000
        if (seconds < 1) return ""
        if (seconds < 60) return "${seconds}s"
        val minutes = seconds / 60
        if (minutes < 60) return "${minutes}m" + if (seconds % 60 != 0L) "${seconds % 60}s" else ""
        val hours = minutes / 60
        if (hours < 24) return "${hours}h" + if (minutes % 60 != 0L) "${minutes % 60}m" else ""
        return "${hours / 24}d" + if (hours % 24 != 0L) "${hours % 24}h" else ""
    }

    /** Elapsed shell time from host timestamps, never from time spent viewing a card. */
    fun commandDuration(at: String?, doneAt: String?): String? {
        val start = millis(at) ?: return null
        val ms = (millis(doneAt) ?: return null) - start
        return when {
            ms < 0 -> null
            ms < 1000 -> "${ms}ms"
            ms < 60000 -> {
                val tenths = (ms + 50) / 100
                "${tenths / 10}.${tenths % 10}s"
            }
            else -> "${ms / 60000}m ${ms / 1000 % 60}s"
        }
    }

    private fun millis(at: String?): Long? =
        try {
            at?.let { Instant.parse(it).toEpochMilli() }
        } catch (unparsed: DateTimeParseException) {
            null
        }
}
