package ai.river.pilot.kit

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonPrimitive

/** One chunk of an item's text or tool output, as `body` returns it. */
@Serializable
data class BodyChunk(
    val itemId: String,
    /** The length of the whole part. */
    val bytes: Long,
    /** The SHA-256 of the whole part: chunks with one hash were cut from the same bytes. */
    val hash: String,
    val offset: Long,
    val text: String,
    /** The offset of the chunk that follows, when more remains. */
    val next: Long? = null,
)

enum class BodyPart(val wire: String) {
    Text("text"),
    Output("output"),
}

/**
 * A text or tool output read chunk by chunk. `add` appends the chunk that starts where the last
 * one ended. A chunk cut from other bytes than the ones before it, or one that does not follow
 * them, starts the text again: what was read is no longer what the host holds.
 */
data class PartText(
    val text: String = "",
    /** The offset of the chunk to read next; none once the whole part is read. */
    val next: Long? = 0,
    val hash: String? = null,
    /** The last chunk did not continue the ones before it, and the text starts again. */
    val restarted: Boolean = false,
) {
    fun add(chunk: BodyChunk): PartText {
        val expected = next ?: return this
        val follows = chunk.offset == expected && (hash == null || chunk.hash == hash)
        val advances = chunk.next == null || chunk.next > chunk.offset
        if (!follows || !advances) return PartText(restarted = true)
        return PartText(text + chunk.text, chunk.next, chunk.hash)
    }
}

/** A `turns` reply as a transcript page, and the seq its newest row starts at; none for a reply without rows. */
data class Rows(
    val page: TranscriptPage,
    val newest: Long?,
)

/** The items of a seq range without their tool output, as `items` returns them. */
data class ItemHeaders(
    val items: List<Item>,
    /** The `from` of the page that follows, when the reply was cut short. */
    val next: Long?,
)

/**
 * Reads the replies of `turns` and `items` as the transcript items the store keeps. A `turns` row
 * holds the conversation as a reader sees it: each prompt, reply, question, approval, error and
 * alert as its item, with every string cut to 1 KiB, and each run of tool calls and reasoning
 * between them as one `work` entry.
 */
object Turns {
    private const val HEADER_BYTES = 1024

    @Serializable
    private data class Reply(
        val entries: List<Entry>,
        val before: Long? = null,
    )

    @Serializable
    private data class Entry(
        val tbl: String? = null,
        val row: Row? = null,
    )

    @Serializable
    private data class Row(
        @SerialName("thread_id") val threadId: String,
        val seq: Long,
        val body: Body,
    )

    @Serializable
    private data class Body(
        val entries: List<JsonObject>,
    )

    @Serializable
    private data class Work(
        val id: String,
        val seq: Long,
        val through: Long,
        val events: Int,
        val startAt: String? = null,
        val endAt: String? = null,
        val unfinished: Int = 0,
        val lastTool: String? = null,
    )

    @Serializable
    private data class Headers(
        val threadId: String,
        /** `null` stands for an item whose stored body the host could not read. */
        val items: List<JsonElement>,
        val next: Long? = null,
    )

    /**
     * A `turns` reply for `thread` as a transcript page. A `work` entry becomes one item of kind
     * `tool` that carries the entry as `Item.work`, so it folds into a "Working" row as the calls
     * it stands for would. An entry of a kind this build does not know is left out.
     */
    fun page(
        reply: JsonElement,
        thread: String,
    ): TranscriptPage = rows(reply, thread).page

    /** `page`, with the seq the newest of its rows starts at. */
    fun rows(
        reply: JsonElement,
        thread: String,
    ): Rows {
        val decoded = reply.decode<Reply>()
        val items = ArrayList<Item>()
        var newest: Long? = null
        for (entry in decoded.entries) {
            val row = entry.row ?: continue
            if (entry.tbl != null && entry.tbl != "turns") continue
            if (row.threadId != thread) throw StoreError.WrongThread(row.threadId, thread)
            newest = maxOf(newest ?: row.seq, row.seq)
            for (fields in row.body.entries) item(fields, thread)?.let(items::add)
        }
        return Rows(TranscriptPage(threadId = thread, items = items, before = decoded.before), newest)
    }

    /** An `items` reply for `thread`. */
    fun headers(
        reply: JsonElement,
        thread: String,
    ): ItemHeaders {
        val decoded = reply.decode<Headers>()
        if (decoded.threadId != thread) throw StoreError.WrongThread(decoded.threadId, thread)
        return ItemHeaders(decoded.items.mapNotNull { (it as? JsonObject)?.let { fields -> item(fields, thread) } }.filterNot(::isEmpty), decoded.next)
    }

    /**
     * A reply that ended with no text or files. A row counts it and shows nothing for it, without ending
     * the run of work around it, so a run's range can hold one; as a message it would be a blank
     * row that splits the run. One still being written is kept: its text follows.
     */
    private fun isEmpty(item: Item): Boolean =
        item.kind == ItemKind.Assistant && item.state != ItemState.Running && item.attachments.isNullOrEmpty() && item.text.isBlank()

    private fun item(
        fields: JsonObject,
        thread: String,
    ): Item? {
        if (fields["kind"]?.jsonPrimitive?.content == "work") {
            val work = JsonObject(fields).decode<Work>()
            return Item(
                id = work.id,
                seq = work.seq,
                threadId = thread,
                kind = ItemKind.Tool,
                text = "",
                state = if (work.unfinished > 0) ItemState.Running else ItemState.Complete,
                at = work.startAt,
                doneAt = work.endAt,
                work = WorkSummary(work.through, work.events, work.unfinished, work.lastTool),
            )
        }
        // A header leaves out the text of a call that has output, and neither reply carries the thread.
        val whole =
            LinkedHashMap<String, JsonElement>(fields.size + 2).apply {
                putAll(fields)
                put("threadId", JsonPrimitive(thread))
                if ("text" !in this) put("text", JsonPrimitive(""))
            }
        val item =
            try {
                JsonObject(whole).decode<Item>()
            } catch (unknown: SerializationException) {
                return null
            }
        // What the host says in a prompt's place, such as that a turn was interrupted: a row counts it as work.
        val notice = item.kind == ItemKind.User && (fields["message"] as? JsonObject)?.get("type") == JsonPrimitive("notice")
        if (notice) return item.copy(notice = true)
        // turns::entry clips each string at 1024 UTF-8 bytes, stopping before a split code point.
        // A string ending within three bytes of that cap can be a preview even without textBytes.
        if ((item.isQuestionReply || item.showsRecordedAnswers) && item.recordedQuestions.any { question ->
                question.question.nearHeaderLimit() || question.answer?.let { answer ->
                    answer.text.nearHeaderLimit() || answer.selected.any { it.nearHeaderLimit() }
                } == true
            }
        ) return item.copy(recordedPreview = true)
        return item
    }

    private fun String.nearHeaderLimit() =
        length in HEADER_BYTES / 4..HEADER_BYTES && utf8ByteLength() in HEADER_BYTES - 3..HEADER_BYTES

    /** The host keeps as many complete UTF-8 code points as fit in a header. */
    private fun matchesHeader(preview: String, full: String): Boolean {
        if (preview == full) return true
        if (!full.startsWith(preview) || !preview.nearHeaderLimit()) return false
        val throughNext = full.offsetByCodePoints(preview.length, 1)
        return full.substring(0, throughNext).utf8ByteLength() > HEADER_BYTES
    }

    internal fun matchesAnswerPreview(preview: Answer, full: Answer): Boolean =
        preview.skipped == full.skipped && matchesHeader(preview.text, full.text) &&
            preview.selected.size == full.selected.size &&
            preview.selected.indices.all { matchesHeader(preview.selected[it], full.selected[it]) }
}
