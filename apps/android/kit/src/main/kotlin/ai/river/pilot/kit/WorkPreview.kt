package ai.river.pilot.kit

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** A preview of the arguments, not a claim that an edit succeeded or a count of changed lines. */
data class WorkPreview(val label: String, val lines: List<Line>, val clipped: Boolean) {
    data class Line(val text: String, val change: Change = Change.Context)

    enum class Change {
        Context,
        Removed,
        Added,
    }
}

private const val PREVIEW_CHARS = 2048
private const val PREVIEW_LINES = 24
private const val PREVIEW_FIELDS = 4

/** Bound work even for a write_file with megabytes of content or thousands of edits. */
fun ToolCall.workPreviews(): List<WorkPreview> {
    val args = namedArguments()
    fun Map<String, JsonElement>.string(key: String) =
        (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.content
    val path = args.string("path").orEmpty()
    val edits = args["edits"] as? JsonArray
    if (name == "edit_file") {
        val changes =
            if (edits.isNullOrEmpty()) sequenceOf(args)
            else edits.asSequence().take(PREVIEW_FIELDS).filterIsInstance<JsonObject>()
        return changes
            .mapNotNull { edit ->
                val old = edit.string("old_string") ?: return@mapNotNull null
                val new = edit.string("new_string") ?: return@mapNotNull null
                editPreview(
                    edit.string("path") ?: path,
                    old,
                    new,
                    (edits?.size ?: 0) > PREVIEW_FIELDS,
                )
            }
            .toList()
    }
    if (name == "write_file") {
        val content = args.string("content") ?: return emptyList()
        return listOf(editPreview(path, "", content, false))
    }
    return args
        .asSequence()
        .take(PREVIEW_FIELDS)
        .mapNotNull { (key, value) ->
            val text =
                when (value) {
                    is JsonPrimitive -> value.content
                    is JsonArray ->
                        value.asSequence().take(32).filterIsInstance<JsonPrimitive>().joinToString(
                            " "
                        ) {
                            // Keep one overflow character so codePreview can mark truncation.
                            it.content.take(PREVIEW_CHARS + 1)
                        }
                    else -> return@mapNotNull null
                }
            codePreview(
                key,
                text,
                args.size > PREVIEW_FIELDS || (value is JsonArray && value.size > 32),
            )
        }
        .toList()
}

private fun String.previewLines(): List<String> =
    if (isEmpty()) emptyList()
    else take(PREVIEW_CHARS).lineSequence().take(PREVIEW_LINES + 1).toList()

private fun codePreview(label: String, content: String, more: Boolean = false): WorkPreview {
    val lines = content.previewLines()
    return WorkPreview(
        label,
        lines.take(PREVIEW_LINES).map { WorkPreview.Line(it) },
        more || content.length > PREVIEW_CHARS || lines.size > PREVIEW_LINES,
    )
}

private fun editPreview(path: String, old: String, new: String, more: Boolean): WorkPreview {
    val newlineChanged = old.isNotEmpty() && new.isNotEmpty() && old.endsWith('\n') != new.endsWith('\n')
    fun lines(value: String): List<String> {
        // Keep one overflow line even after stripping a final newline. When only one side
        // ends in a newline, distinguish the unterminated line in the bounded comparison.
        val lines = value.take(PREVIEW_CHARS).lineSequence().take(PREVIEW_LINES + 2).toMutableList()
        if (lines.last().isEmpty()) lines.removeAt(lines.lastIndex)
        else if (newlineChanged && value.length <= PREVIEW_CHARS && lines.size <= PREVIEW_LINES) {
            lines[lines.lastIndex] += "  ⟨no newline⟩"
        }
        return lines
    }
    val left = lines(old)
    val right = lines(new)
    val cut =
        old.length > PREVIEW_CHARS ||
            new.length > PREVIEW_CHARS ||
            left.size > PREVIEW_LINES ||
            right.size > PREVIEW_LINES
    val before = left.take(PREVIEW_LINES)
    val after = right.take(PREVIEW_LINES)
    var head = 0
    val overlap = minOf(before.size, after.size)
    while (head < overlap && before[head] == after[head]) head++
    var tail = 0
    while (
        !cut &&
            tail < overlap - head &&
            before[before.lastIndex - tail] == after[after.lastIndex - tail]
    ) tail++
    val lines = buildList {
        for (i in maxOf(0, head - 2) until head) add(WorkPreview.Line(before[i]))
        val a = before.size - tail
        val b = after.size - tail
        // Match unchanged lines inside the replacement, not just its ends. Both dimensions
        // are capped by PREVIEW_LINES; skip the table for a pure insertion or deletion.
        var i = head
        var j = head
        if (i < a && j < b) {
            val common = Array(a + 1) { IntArray(b + 1) }
            for (x in a - 1 downTo head) for (y in b - 1 downTo head) {
                common[x][y] = if (before[x] == after[y]) 1 + common[x + 1][y + 1]
                    else maxOf(common[x + 1][y], common[x][y + 1])
            }
            while (i < a && j < b) {
                when {
                    before[i] == after[j] -> {
                        add(WorkPreview.Line(before[i++]))
                        j++
                    }
                    common[i + 1][j] >= common[i][j + 1] -> add(WorkPreview.Line(before[i++], WorkPreview.Change.Removed))
                    else -> add(WorkPreview.Line(after[j++], WorkPreview.Change.Added))
                }
            }
        }
        while (i < a) add(WorkPreview.Line(before[i++], WorkPreview.Change.Removed))
        while (j < b) add(WorkPreview.Line(after[j++], WorkPreview.Change.Added))
        for (i in after.size - tail until minOf(after.size, after.size - tail + 2)) add(
            WorkPreview.Line(after[i])
        )
    }
    return WorkPreview(path, lines, cut || more)
}
