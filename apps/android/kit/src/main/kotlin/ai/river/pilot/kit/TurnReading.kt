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
    class WorkActivity(items: List<Item>) {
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
        private val outcomes: List<String>

        init {
            val read = mutableSetOf<String>()
            val edited = mutableSetOf<String>()
            var commands = 0
            var searches = 0
            var otherTools = 0
            var folded = 0
            for (item in items) {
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
                val steps = if (isEmpty()) items.sumOf { it.work?.events ?: 1 } else folded
                if (steps > 0) add(if (steps == 1) "1 step" else "$steps steps")
            }
        }

        fun label(running: Boolean, nowMillis: Long): String {
            val lead = if (running) {
                val last = maxOf(end ?: nowMillis, nowMillis)
                start?.let { formatDuration(last - it) }?.takeIf { it.isNotEmpty() }?.let { "$it so far" }
            } else {
                duration?.let { "Worked for $it" } ?: "Worked"
            }
            return (listOfNotNull(lead) + outcomes).joinToString(" · ")
        }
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

    private fun millis(at: String?): Long? =
        try {
            at?.let { Instant.parse(it).toEpochMilli() }
        } catch (unparsed: DateTimeParseException) {
            null
        }
}
