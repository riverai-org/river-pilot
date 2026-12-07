package ai.river.pilot.kit

import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/** Reads the host's paged transcript and item bodies using the negotiated wire format. */
internal class TranscriptReader(
    private val relay: RelayTransport,
    private val work: CoroutineDispatcher,
) {
    /**
     * One page of `key`'s history before `before`, or its newest. A host that serves `turns` is
     * asked for rows: the conversation with each run of tool calls summed up, a few KiB where
     * `transcript_page` sends every call with its output. A host from before `turns` is asked for
     * `transcript_page`; that path goes when no supported host lacks the capability.
     *
     * Rows are written after the items they sum up, by a task of the host's that may be behind, and
     * a live event names an item by id and carries no seq, so it can only update an item the
     * transcript holds. Three reads of the items themselves make a page of rows safe to show:
     * - The newest page ends with the items from its newest row on, read with `items`: what the
     *   rows do not hold yet, and that row as it is now.
     * - A run that is not finished is read as its items, so the event that ends a call finds it. So
     *   is a reply still being written or a question still pending in a row: the row may be older
     *   than its end or its answer, which no later event repeats.
     * - When an event delivered an ended item that the page does not name, every run of the page is
     *   read. An event reaches the phone before a reply the host wrote after it, so the item is new
     *   or a finished run of the page counts it; its id tells which. A read that fails fails the
     *   page: a run left summed up while an event names one of its calls would show the call twice.
     */
    suspend fun page(
        key: ThreadKey,
        folded: Boolean,
        staged: List<Item>,
        before: Long?,
        held: Set<String>,
        bufferedEvents: () -> List<RuntimeEvent>,
    ): TranscriptPage {
        val args = buildJsonObject {
            put("threadId", key.thread)
            if (before != null) put("before", before)
        }
        if (!folded) {
            val result = relay.call(key.host, "transcript_page", args)
            return withContext(work) { result.decode<TranscriptPage>() }
        }
        // The newest page is small so a thread opens fast; the reader who asks for more waits for
        // more.
        val result =
            relay.call(
                key.host,
                "turns",
                if (before == null) args
                else JsonObject(args + ("limitBytes" to JsonPrimitive(REPLY_BYTES))),
            )
        val rows = withContext(work) { Turns.rows(result, key.thread) }
        var page = rows.page
        var tail = emptyList<Item>()
        if (before == null) {
            val from = rows.newest ?: 0
            tail = items(key, from, MAX_SEQ)
            page = page.copy(items = page.items.filter { (it.seq ?: Long.MAX_VALUE) < from })
        }
        // What a row holds as not ended may have ended since; the items just read are as they are
        // now.
        page =
            withRunsRead(key, page) {
                it.state == ItemState.Running || it.state == ItemState.Pending
            }
        page = page.copy(items = page.items + tail)
        val named = page.items.mapTo(HashSet()) { it.id }
        staged.mapTo(named) { it.id }
        named.addAll(held)
        val unplaced =
            bufferedEvents().any { event ->
                val item = event.item
                item != null &&
                    item.id !in named &&
                    item.state != ItemState.Running &&
                    item.state != ItemState.Pending
            }
        return if (unplaced) withRunsRead(key, page) { it.work != null } else page
    }

    /**
     * `page`, with each entry that `stale` picks replaced by the items it stands for as they are
     * now: a run of work by its items, any other entry by the item at its seq, or by nothing when
     * that item is gone.
     */
    private suspend fun withRunsRead(
        key: ThreadKey,
        page: TranscriptPage,
        stale: (Item) -> Boolean,
    ): TranscriptPage {
        val entries = page.items.filter { it.seq != null && stale(it) }
        if (entries.isEmpty()) return page
        val read =
            coroutineScope {
                    entries
                        .map { entry ->
                            async {
                                val seq = checkNotNull(entry.seq)
                                entry.id to items(key, seq, entry.work?.through ?: seq)
                            }
                        }
                        .awaitAll()
                }
                .toMap()
        return page.copy(items = page.items.flatMap { read[it.id] ?: listOf(it) })
    }

    /**
     * The items `run` stands for, without their tool output, oldest first. `run` is an item with
     * `work` set.
     */
    suspend fun workItems(key: ThreadKey, run: Item): List<Item> =
        items(
            key,
            checkNotNull(run.seq) { "run ${run.id} has no seq" },
            checkNotNull(run.work) { "item ${run.id} is not a run of work" }.through,
        )

    /**
     * The items of `key` from seq `first` through `through`, without their tool output, oldest
     * first.
     */
    private suspend fun items(key: ThreadKey, first: Long, through: Long): List<Item> {
        val items = ArrayList<Item>()
        var from = first
        repeat(WORK_PAGE_LIMIT) {
            val args = buildJsonObject {
                put("threadId", key.thread)
                put("from", from)
                put("through", through)
                put("limitBytes", REPLY_BYTES)
            }
            val result = relay.call(key.host, "items", args)
            val page = withContext(work) { Turns.headers(result, key.thread) }
            items.addAll(page.items)
            val next = page.next ?: return items
            if (next <= from) throw StoreError.InvalidTranscriptCursor(next, from)
            from = next
        }
        throw StoreError.WorkTooLong(first, through)
    }

    /** One chunk of an item's text or tool output, from `offset`. */
    suspend fun body(key: ThreadKey, item: String, part: BodyPart, offset: Long = 0): BodyChunk {
        val args = buildJsonObject {
            put("threadId", key.thread)
            put("itemId", item)
            put("part", part.wire)
            put("offset", offset)
            put("limitBytes", REPLY_BYTES)
        }
        val result = relay.call(key.host, "body", args)
        return withContext(work) { result.decode<BodyChunk>() }
    }

    /** A text read whole, or the first chunk of one that is longer than the reader's `limit`. */
    class ReadText(
        val text: String,
        /** The length of the whole text, when `text` is only its beginning. */
        val cutAt: Long?,
    )

    suspend fun wholeText(key: ThreadKey, item: String, limit: Long?): ReadText {
        var read = PartText()
        while (true) {
            val chunk = body(key, item, BodyPart.Text, read.next ?: 0)
            read = read.add(chunk)
            if (read.restarted) throw StoreError.BodyChanged(item)
            if (read.next == null) return ReadText(read.text, cutAt = null)
            if (limit != null && chunk.bytes > limit) return ReadText(read.text, chunk.bytes)
        }
    }

    companion object {
        /** Maximum item pages used to reconstruct one work range. */
        const val WORK_PAGE_LIMIT = 8
        /** The largest sequence number the wire format can represent exactly. */
        private const val MAX_SEQ = 9_007_199_254_740_991L
        private const val REPLY_BYTES = 60 * 1024
    }
}
