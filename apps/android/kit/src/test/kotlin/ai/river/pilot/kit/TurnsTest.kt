package ai.river.pilot.kit

import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Messages loaded by `turns`, with `items` and `body` for what a row leaves out. */
class TurnsTest {
    private val ship = ThreadKey(Fixtures.MAC, Fixtures.SHIP)

    private fun JsonObject.args(): JsonObject = getValue("args").jsonObject

    private fun JsonObject.long(name: String): Long? = this[name]?.jsonPrimitive?.content?.toLong()

    /** The fixture snapshot with its thread idle and, unless `calls`, without the call it holds in flight. */
    private fun idle(calls: Boolean = false): JsonObject {
        val snapshot = Fixtures.snapshotJson()
        val threads =
            snapshot.getValue("threads").jsonArray.map {
                val thread = it.jsonObject
                if (thread.getValue("id").jsonPrimitive.content == Fixtures.SHIP) JsonObject(thread + ("status" to JsonPrimitive("idle"))) else thread
            }
        val items = snapshot.getValue("items").jsonArray.filter { calls || it.jsonObject.getValue("threadId").jsonPrimitive.content != Fixtures.SHIP }
        return JsonObject(snapshot + ("threads" to JsonArray(threads)) + ("items" to JsonArray(items)))
    }

    private fun long(bytes: Int): String = "A reply. ".repeat(bytes / 9 + 1).take(bytes)

    /** A prompt, three calls and a reply of 3,000 bytes that the row cut to 1 KiB. */
    private fun cutReply(): FoldedHost =
        FoldedHost(
            snapshot = idle(),
            rows = {
                FoldedHost.turns(
                    null,
                    FoldedHost.row(
                        FoldedHost.said("u1", "user", 1, "Ship it"),
                        FoldedHost.work("t1", 2, 4),
                        FoldedHost.said("a1", "assistant", 5, long(1024), whole = 3000, rev = 1),
                    ),
                )
            },
            texts = hashMapOf("a1" to long(3000)),
        )

    private fun JsonObject.isFor(thread: String): Boolean = args()["threadId"]?.jsonPrimitive?.content == thread

    private fun toolEvent(
        id: String,
        state: String = "complete",
    ): JsonObject =
        FakeHost.event(
            buildJsonObject {
                put("kind", "item")
                put("threadId", Fixtures.SHIP)
                putJsonObject("item") {
                    put("id", id)
                    put("threadId", Fixtures.SHIP)
                    put("kind", "tool")
                    put("text", "")
                    put("state", state)
                }
            },
        )

    /** Holds the answers to the calls `held` picks until the test releases them. */
    private class Gate(
        val answer: (JsonObject) -> JsonElement?,
        val held: (JsonObject) -> Boolean,
    ) : (JsonObject) -> JsonElement? {
        val waiting = ArrayList<JsonObject>()

        override fun invoke(frame: JsonObject): JsonElement? {
            if (!held(frame)) return answer(frame)
            waiting.add(frame)
            return null
        }

        fun release(socket: ScriptedSocket) {
            val frames = waiting.toList()
            waiting.clear()
            for (frame in frames) answer(frame)?.let(socket::deliver)
        }
    }

    private fun open(harness: Harness, scope: kotlinx.coroutines.test.TestScope): TranscriptState {
        harness.connect(scope)
        harness.store.ensureTranscript(ship)
        scope.runCurrent()
        return harness.store.transcript(ship)
    }

    @Test
    fun aTurnsReplyIsThePageTheStoreKeeps() {
        val page = Turns.page(Fixtures.sync("turns-newest.json"), Fixtures.SHIP)
        assertEquals(listOf("call-2-63", "reply-2"), page.items.map { it.id })
        assertEquals(209L, page.before)
        val run = page.items[0]
        assertEquals(WorkSummary(through = 215, events = 7, unfinished = 0, lastTool = "bash"), run.work)
        assertEquals(ItemKind.Tool, run.kind)
        assertEquals(ItemState.Complete, run.state)
        assertEquals(209L, run.seq)
        assertTrue(!run.showsInConversation, "a run of work folds into a Working row")
        val reply = page.items[1]
        assertEquals(4200L, reply.textBytes)
        assertEquals(1024, reply.text.length)
        assertTrue(reply.shownText.endsWith("…"))
        assertEquals(true, reply.reply)
        assertFailsWith<StoreError.WrongThread> { Turns.page(Fixtures.sync("turns-newest.json"), Fixtures.REVIEW) }
    }

    @Test
    fun anItemsReplyIsCallsWithoutTheirOutput() {
        val headers = Turns.headers(Fixtures.sync("items-next.json"), Fixtures.SHIP)
        assertEquals(153L, headers.next)
        assertEquals(7, headers.items.size)
        val call = headers.items.first()
        assertEquals("call-2-0", call.id)
        assertEquals(146L, call.seq)
        assertEquals(4096L, call.tool?.outputBytes)
        assertNull(call.tool?.output)
        assertEquals("", call.text)
    }

    @Test
    fun runningEditIsRecognizedAsAHeaderEvenBeforeOutputExists() {
        val fields = buildJsonObject {
            put("id", "pending")
            put("seq", 2)
            put("state", "running")
            put("kind", "tool")
            putJsonObject("tool") {
                put("name", "edit_file")
                putJsonObject("arguments") {
                    put("path", "file.kt")
                    put("old_string", "old")
                    put("new_string", "x".repeat(1024))
                }
            }
        }
        val item = Turns.headers(FoldedHost.items(null, fields), Fixtures.SHIP).items.single()
        val tool = checkNotNull(item.tool)
        assertTrue(tool.fromHeader)
        assertNull(tool.outputBytes)
        assertNull(tool.output)
    }

    @Test
    fun aBodyReplyIsOneChunkOfAText() {
        val chunk = Fixtures.sync("body-next.json").decode<BodyChunk>()
        assertEquals("reply-2", chunk.itemId)
        assertEquals(4200L, chunk.bytes)
        assertEquals(0L, chunk.offset)
        assertEquals(2048L, chunk.next)
        assertNull(Fixtures.sync("body-last.json").decode<BodyChunk>().next)
    }

    @Test
    fun aRunOfWorkCoversTheCallsItCounts() {
        val run = Turns.page(FoldedHost.turns(null, FoldedHost.row(FoldedHost.work("t1", 4, 6))), Fixtures.SHIP).items.single()
        val stale = item("t2", ItemKind.Tool, ItemState.Running, seq = 6, thread = Fixtures.SHIP)
        val live = item("t9", ItemKind.Tool, ItemState.Running, thread = Fixtures.SHIP)
        val said = item("a1", seq = 5, thread = Fixtures.SHIP, text = "Progress")
        assertEquals(listOf("t1", "a1", "t9"), TranscriptReducer.merge(listOf(stale, live, said), listOf(run)).map { it.id })
        // The run's own id is its first call's: a live event for that call must not take the run's place.
        val first = item("t1", ItemKind.Tool, ItemState.Complete, thread = Fixtures.SHIP)
        assertEquals(run, TranscriptReducer.merge(listOf(run), listOf(first)).single())
        assertEquals(listOf(run), TranscriptReducer.apply(listOf(run), RuntimeEvent(kind = "item", threadId = Fixtures.SHIP, item = first)))
    }

    @Test
    fun reopeningFoldedWorkSkipsSilentMessagesWithoutDroppingEitherRange() {
        val row = FoldedHost.row(
            FoldedHost.work("first", 1, 3),
            FoldedHost.said("gap", "assistant", 4, "\u2063"),
            FoldedHost.work("second", 5, 7),
            FoldedHost.said("done", "assistant", 8, "Installed"),
        )
        val page = Turns.page(FoldedHost.turns(null, row), Fixtures.SHIP)
        val entries = TranscriptState(items = page.items).entries
        assertEquals(listOf("work-first", "done"), entries.map { it.id })
        val group = assertIs<TranscriptEntry.Work>(entries.first())
        assertEquals(listOf("first", "second"), group.itemIds)
        assertEquals(6, TurnReading.WorkActivity(page.items.filter { group.contains(it.id) }).eventCount)
    }

    @Test
    fun anItemsReplyLeavesOutWhatARowShowsNothingFor() {
        val file = Attachment("/files/report.pdf", "report.pdf", "application/pdf")
        val reply =
            buildJsonObject {
                put("threadId", Fixtures.SHIP)
                put(
                    "items",
                    JsonArray(
                        listOf(
                            FoldedHost.call("t1", 2),
                            // An item whose stored body the host could not read.
                            kotlinx.serialization.json.JsonNull,
                            FoldedHost.said("e1", "assistant", 3, ""),
                            FoldedHost.said("e2", "assistant", 4, "", state = "running"),
                            FoldedHost.call("t2", 5),
                            FoldedHost.said("silent", "assistant", 6, "\u2063"),
                            FoldedHost.said("cut", "assistant", 7, "\u200b", whole = 3000),
                            JsonObject(FoldedHost.said("file", "assistant", 8, "") + ("attachments" to listOf(file).toJson())),
                        ),
                    ),
                )
            }
        val items = Turns.headers(reply, Fixtures.SHIP).items
        assertEquals(listOf("t1", "e2", "t2", "cut", "file"), items.map { it.id })
        assertEquals(listOf(file), items.last().attachments)
    }

    @Test
    fun aTextReadInChunksStartsAgainWhenAChunkIsOfOtherBytes() {
        fun chunk(offset: Long, text: String, next: Long?, hash: String = "h") = BodyChunk("a1", 6, hash, offset, text, next)
        val whole = PartText().add(chunk(0, "abc", 3)).add(chunk(3, "def", null))
        assertEquals(PartText("abcdef", next = null, hash = "h"), whole)
        assertEquals(whole, whole.add(chunk(3, "def", null)), "nothing follows a whole text")
        val half = PartText().add(chunk(0, "abc", 3))
        assertEquals(PartText(restarted = true), half.add(chunk(3, "xyz", null, hash = "other")))
        assertEquals(PartText(restarted = true), half.add(chunk(0, "abc", 3)), "a chunk that does not follow the last")
        assertEquals(PartText(restarted = true), PartText().add(chunk(0, "abc", 0)), "a cursor that does not advance")
    }

    @Test
    fun aTextIsKeptAcrossARefreshOnlyForTheSameWriteOfIt() {
        val whole = item("a1", text = long(3000), thread = Fixtures.SHIP).copy(rev = 1)
        val cut = item("a1", text = long(1024), thread = Fixtures.SHIP).copy(rev = 1, textBytes = 3000)
        assertEquals(whole, TranscriptReducer.wholeText(whole, cut))
        // The same length and beginning, written again: the rest may differ.
        assertEquals(cut.copy(rev = 2), TranscriptReducer.wholeText(whole, cut.copy(rev = 2)))
        assertEquals(cut.copy(rev = null), TranscriptReducer.wholeText(whole.copy(rev = null), cut.copy(rev = null)))
        assertEquals(cut.copy(textBytes = 3001), TranscriptReducer.wholeText(whole, cut.copy(textBytes = 3001)))
    }

    @Test
    fun aHostThatServesTurnsIsAskedForRowsAndACutReplyIsReadWhole() =
        runTest {
            val host = cutReply()
            val harness = Harness(this, responder = host)
            val transcript = open(harness, this)

            assertTrue(harness.socket.calls("transcript_page").isEmpty())
            val asked = harness.socket.calls("turns").single { it.args()["threadId"]?.jsonPrimitive?.content == Fixtures.SHIP }.args()
            assertNull(asked["before"])
            assertNull(asked["limitBytes"], "the newest page is the host's small default")
            val tail = harness.socket.calls("items").single().args()
            assertEquals(1L, tail.long("from"), "the newest row is read as it is now, with what follows it")
            assertEquals(listOf("u1", "t1", "t1.3", "t1.4", "a1"), transcript.items.map { it.id })
            assertEquals(3, transcript.entries.size)
            assertIs<TranscriptEntry.Work>(transcript.entries[1])
            val reply = transcript.items.last()
            assertEquals(long(3000), reply.text)
            assertNull(reply.textBytes)
            assertEquals(1, harness.socket.calls("body").size)
            assertTrue(transcript.loaded)
        }

    @Test
    fun aLongTextIsReadChunkByChunk() =
        runTest {
            val host = cutReply().also { it.chunk = 1024 }
            val harness = Harness(this, responder = host)
            val transcript = open(harness, this)
            assertEquals(listOf<Long?>(0, 1024, 2048), harness.socket.calls("body").map { it.args().long("offset") })
            assertEquals(long(3000), transcript.items.last().text)
        }

    @Test
    fun aReplyWhoseRestCannotBeReadStaysCutUntilItIsTriedAgain() =
        runTest {
            val host = cutReply().also { it.failing = setOf("body") }
            val harness = Harness(this, responder = host)
            val cut = open(harness, this).items.last()
            assertEquals(3000L, cut.textBytes)
            assertEquals(long(1024) + "…", cut.shownText)
            assertEquals(setOf("a1"), harness.store.cutFailures.value)

            host.failing = emptySet()
            harness.store.readCutTexts(ship)
            runCurrent()
            assertEquals(long(3000), harness.store.transcript(ship).items.last().text)
            assertTrue(harness.store.cutFailures.value.isEmpty())
        }

    @Test
    fun aRefreshKeepsTheTextAlreadyReadWhole() =
        runTest {
            val harness = Harness(this, responder = cutReply())
            open(harness, this)
            harness.store.resync(Fixtures.MAC)
            runCurrent()
            assertEquals(2, harness.socket.calls("turns").count { it.args()["threadId"]?.jsonPrimitive?.content == Fixtures.SHIP })
            assertEquals(1, harness.socket.calls("body").size, "the row read again is the same text cut short")
            assertEquals(long(3000), harness.store.transcript(ship).items.last().text)
        }

    @Test
    fun aRunStillInFlightInAnOlderRowIsReadAsItsCallsSoALiveEventUpdatesOne() =
        runTest {
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = {
                        FoldedHost.turns(
                            null,
                            FoldedHost.row(FoldedHost.said("u2", "user", 7, "And this")),
                            FoldedHost.row(
                                FoldedHost.said("u1", "user", 1, "Ship it"),
                                FoldedHost.work("r1", 3, 4),
                                FoldedHost.said("a1", "assistant", 5, "On it"),
                                FoldedHost.work("t2", 6, 6, unfinished = 1),
                            ),
                        )
                    },
                    headers = { args ->
                        if (args.long("from") == 6L) FoldedHost.items(null, FoldedHost.call("t2", 6, state = "running")) else FoldedHost.items(null, FoldedHost.said("u2", "user", 7, "And this"))
                    },
                )
            val harness = Harness(this, responder = host)
            val transcript = open(harness, this)

            assertEquals(listOf<Long?>(7, 6), harness.socket.calls("items").map { it.args().long("from") }, "the newest row on, then the run in flight")
            assertEquals(listOf("u1", "r1", "a1", "t2", "u2"), transcript.items.map { it.id })
            assertTrue(transcript.items[1].work != null, "a finished run of an older row stays summed up")
            assertNull(transcript.items[3].work)
            assertEquals(ItemState.Running, transcript.items[3].state)

            // A live event carries no seq: it can only update an item the transcript holds.
            harness.socket.deliver(toolEvent("t2"))
            runCurrent()
            val after = harness.store.transcript(ship)
            assertEquals(listOf("u1", "r1", "a1", "t2", "u2"), after.items.map { it.id })
            assertEquals(ItemState.Complete, after.items[3].state)
            assertEquals(5, after.entries.size)
        }

    @Test
    fun aFinishedRunHidesTheCallAnOlderSnapshotStillHoldsInFlight() =
        runTest {
            // The snapshot holds `t2` at seq 6 in flight; the rows, read after it, count it in a finished run.
            val host =
                FoldedHost(
                    snapshot = idle(calls = true),
                    rows = {
                        FoldedHost.turns(
                            null,
                            FoldedHost.row(FoldedHost.said("a2", "assistant", 7, "Done")),
                            FoldedHost.row(FoldedHost.said("u1", "user", 1, "Ship it"), FoldedHost.work("r1", 2, 6)),
                        )
                    },
                )
            val harness = Harness(this, responder = host)
            val transcript = open(harness, this)
            assertEquals(listOf("u1", "r1", "a2"), transcript.items.map { it.id })
            assertTrue(transcript.entries.filterIsInstance<TranscriptEntry.Work>().none { it.running })
        }

    @Test
    fun loadEarlierAsksForTheRowsBeforeTheOldestHeld() =
        runTest {
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = { args ->
                        if (args["before"] == null) {
                            FoldedHost.turns(10, FoldedHost.row(FoldedHost.said("a9", "assistant", 10, "New")))
                        } else {
                            FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("u1", "user", 1, "Old")))
                        }
                    },
                )
            val harness = Harness(this, responder = host)
            assertEquals(10L, open(harness, this).before)
            harness.store.loadEarlier(ship)
            runCurrent()

            val earlier = harness.socket.calls("turns").last().args()
            assertEquals(10L, earlier.long("before"))
            assertEquals(60L * 1024, earlier.long("limitBytes"), "a reader who asks for more gets a full page")
            val transcript = harness.store.transcript(ship)
            assertEquals(listOf("u1", "a9"), transcript.items.map { it.id })
            assertNull(transcript.before)
        }

    @Test
    fun theItemsOfARunAreReadPageByPage() =
        runTest {
            val asked = ArrayList<JsonObject>()
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = {
                        FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("a9", "assistant", 10, "Done")), FoldedHost.row(FoldedHost.work("t1", 2, 4)))
                    },
                    headers = { args ->
                        asked.add(args)
                        when (args.long("from")) {
                            2L -> FoldedHost.items(4, FoldedHost.call("t1", 2, output = 10), FoldedHost.call("t1b", 3))
                            4L -> FoldedHost.items(null, FoldedHost.call("t1c", 4))
                            else -> FoldedHost.items(null, FoldedHost.said("a9", "assistant", 10, "Done"))
                        }
                    },
                )
            val harness = Harness(this, responder = host)
            val run = open(harness, this).items.first()
            assertEquals(listOf<Long?>(10), asked.map { it.long("from") }, "a finished run is read when it is opened")
            asked.clear()

            val calls = harness.store.workItems(ship, run)
            assertEquals(listOf("t1", "t1b", "t1c"), calls.map { it.id })
            assertEquals(10L, calls.first().tool?.outputBytes)
            assertEquals(listOf<Long?>(2, 4), asked.map { it.long("from") })
            assertTrue(asked.all { it.long("through") == 4L })

            host.texts["t1"] = "0123456789"
            assertEquals("0123456789", harness.store.body(ship, "t1", BodyPart.Output).text)
            assertEquals("output", harness.socket.calls("body").single().args()["part"]?.jsonPrimitive?.content)
        }

    @Test
    fun aHostFromBeforeTurnsIsStillAskedForTranscriptPages() =
        runTest {
            val harness = Harness(this)
            val transcript = open(harness, this)
            assertTrue(harness.socket.calls("turns").isEmpty())
            assertEquals(1, harness.socket.calls("transcript_page").size)
            assertEquals(listOf("u1", "r1", "t1", "a1", "t2"), transcript.items.map { it.id })
        }

    @Test
    fun aRefreshReadsAgainAReplyTheHostWroteAgain() =
        runTest {
            val host = cutReply()
            val harness = Harness(this, responder = host)
            open(harness, this)
            // The same length and beginning, another ending, and the host's count of its writes moved on.
            val rewritten = long(2990) + "REWRITTEN!"
            host.texts["a1"] = rewritten
            host.rows = {
                FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("a1", "assistant", 5, long(1024), whole = 3000, rev = 2)))
            }
            harness.store.resync(Fixtures.MAC)
            runCurrent()
            assertEquals(2, harness.socket.calls("body").size)
            assertEquals(rewritten, harness.store.transcript(ship).items.last().text)
        }

    @Test
    fun aTextIsCutBetweenCharactersNotInsideOne() =
        runTest {
            val text = "é".repeat(1500)
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = { FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("a1", "assistant", 5, "é".repeat(512), whole = 3000))) },
                    texts = hashMapOf("a1" to text),
                    chunk = 1001,
                )
            val harness = Harness(this, responder = host)
            assertEquals(text, open(harness, this).items.single().text)
            assertEquals(listOf<Long?>(0, 1000, 2000), harness.socket.calls("body").map { it.args().long("offset") })
        }

    @Test
    fun aVeryLongMessageIsReadOnlyWhenAskedFor() =
        runTest {
            val bytes = (ThreadStore.AUTO_TEXT_BYTES + 1).toInt()
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = { FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("u1", "user", 1, long(1024), whole = bytes))) },
                    texts = hashMapOf("u1" to long(bytes)),
                )
            val harness = Harness(this, responder = host)
            assertEquals(bytes.toLong(), open(harness, this).items.single().textBytes)
            assertTrue(harness.socket.calls("body").isEmpty())
            assertTrue(harness.store.cutFailures.value.isEmpty(), "it is cut by choice, not by a failure")

            harness.store.readCutTexts(ship, asked = "u1")
            runCurrent()
            assertEquals(long(bytes), harness.store.transcript(ship).items.single().text)
        }

    @Test
    fun aReadOfAReplyAsItWasDoesNotReplaceALaterWriteOfIt() =
        runTest {
            // The reply is being written: its row carries it empty, and the read of its text so far is held.
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = { FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("a1", "assistant", 5, "", state = "running", rev = 1))) },
                    texts = hashMapOf("a1" to "So f"),
                )
            var bodies = 0
            val gate = Gate(host) { it.getValue("call").jsonPrimitive.content == "body" && ++bodies == 1 }
            val harness = Harness(this, responder = gate)
            open(harness, this)
            assertEquals(1, gate.waiting.size)

            // It ends, and a refresh holds its final text cut short.
            host.rows = { FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("a1", "assistant", 5, long(1024), whole = 3000, rev = 2))) }
            harness.store.resync(Fixtures.MAC)
            runCurrent()
            assertEquals(3000L, harness.store.transcript(ship).items.single().textBytes)
            assertEquals(1, bodies, "the reply is still being read as it was")

            // The old read answers with what the reply held then; the final text is read after it.
            gate.release(harness.socket)
            host.texts["a1"] = long(3000)
            runCurrent()
            val reply = harness.store.transcript(ship).items.single()
            assertEquals(long(3000), reply.text)
            assertNull(reply.textBytes)
            assertEquals(2, bodies)
        }

    @Test
    fun aReplyTheRowsDoNotHoldYetIsReadFromTheItems() =
        runTest {
            // The host writes rows after the items they sum up: the turn's last call and its answer are not in a row yet.
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = { FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("u1", "user", 1, "Ship it"), FoldedHost.work("t1", 2, 3))) },
                    unfolded = arrayListOf(FoldedHost.call("t4", 4), FoldedHost.said("a1", "assistant", 5, "Shipped")),
                )
            val harness = Harness(this, responder = host)
            val transcript = open(harness, this)
            assertEquals(listOf("u1", "t1", "t1.3", "t4", "a1"), transcript.items.map { it.id })
            assertEquals("Shipped", (transcript.entries.last() as TranscriptEntry.Message).item.text)
            assertEquals(3, transcript.entries.size)

            // A refresh while the rows are still behind keeps the answer the phone already shows.
            harness.store.resync(Fixtures.MAC)
            runCurrent()
            assertEquals("a1", harness.store.transcript(ship).items.last().id)
        }

    @Test
    fun anEventWhileThePageLoadsUpdatesTheCallTheItemsName() =
        runTest {
            // `t1.4` ended while the rows were on their way; the items, read after them, hold it.
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = {
                        FoldedHost.turns(
                            null,
                            FoldedHost.row(FoldedHost.said("u1", "user", 1, "Ship it"), FoldedHost.work("t1", 2, 4, unfinished = 1), FoldedHost.said("a1", "assistant", 5, "Done")),
                        )
                    },
                )
            val gate = Gate(host) { it.getValue("call").jsonPrimitive.content == "turns" && it.isFor(Fixtures.SHIP) }
            val harness = Harness(this, responder = gate)
            open(harness, this)
            harness.socket.deliver(toolEvent("t1.4"))
            runCurrent()
            gate.release(harness.socket)
            runCurrent()

            val transcript = harness.store.transcript(ship)
            assertEquals(listOf("u1", "t1", "t1.3", "t1.4", "a1"), transcript.items.map { it.id }, "the call is in its place, once")
            assertEquals(ItemState.Complete, transcript.items[3].state, "the event is newer than the items read")
            assertEquals(3, transcript.entries.size)
            assertEquals(1, harness.socket.calls("items").size, "every event found its item")
        }

    @Test
    fun anEndedItemThePageDoesNotNameHasEveryRunReadSoItIsPlacedById() =
        runTest {
            // `x` ended while the rows were on their way. They count it in a run of an older row, finished by then.
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = {
                        FoldedHost.turns(
                            null,
                            FoldedHost.row(FoldedHost.said("a2", "assistant", 7, "Done")),
                            FoldedHost.row(FoldedHost.work("t1", 2, 3), FoldedHost.said("a1", "assistant", 4, "First"), FoldedHost.work("t5", 5, 6)),
                        )
                    },
                    headers = { args ->
                        when (args.long("from")) {
                            2L -> FoldedHost.items(null, FoldedHost.call("t1", 2), FoldedHost.call("x", 3))
                            5L -> FoldedHost.items(null, FoldedHost.call("t5", 5), FoldedHost.call("t6", 6))
                            else -> FoldedHost.items(null, FoldedHost.said("a2", "assistant", 7, "Done"))
                        }
                    },
                )
            val gate = Gate(host) { it.getValue("call").jsonPrimitive.content == "turns" && it.isFor(Fixtures.SHIP) }
            val harness = Harness(this, responder = gate)
            open(harness, this)
            harness.socket.deliver(toolEvent("x"))
            runCurrent()
            gate.release(harness.socket)
            runCurrent()

            val transcript = harness.store.transcript(ship)
            assertEquals(listOf("t1", "x", "a1", "t5", "t6", "a2"), transcript.items.map { it.id }, "the call is in its run, once, and not after the answer")
            assertEquals(4, transcript.entries.size)
            assertEquals(setOf<Long?>(7, 2, 5), harness.socket.calls("items").map { it.args().long("from") }.toSet())
            assertEquals(1, harness.socket.calls("turns").count { it.isFor(Fixtures.SHIP) })
        }

    @Test
    fun anEndedItemAnEarlierPageDoesNotNameIsPlacedTheSameWay() =
        runTest {
            // The same, for a page read by Load earlier: `x` ends while that page is on its way.
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = { args ->
                        if (args["before"] == null) {
                            FoldedHost.turns(10, FoldedHost.row(FoldedHost.said("a9", "assistant", 10, "New")))
                        } else {
                            FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("u1", "user", 1, "Old"), FoldedHost.work("t1", 2, 3)))
                        }
                    },
                    headers = { args ->
                        if (args.long("from") == 2L) {
                            FoldedHost.items(null, FoldedHost.call("t1", 2), FoldedHost.call("x", 3))
                        } else {
                            FoldedHost.items(null, FoldedHost.said("a9", "assistant", 10, "New"))
                        }
                    },
                )
            val gate = Gate(host) { it.getValue("call").jsonPrimitive.content == "turns" && it.args()["before"] != null }
            val harness = Harness(this, responder = gate)
            open(harness, this)
            harness.store.loadEarlier(ship)
            runCurrent()
            harness.socket.deliver(toolEvent("x"))
            runCurrent()
            gate.release(harness.socket)
            runCurrent()
            assertEquals(listOf("u1", "t1", "x", "a9"), harness.store.transcript(ship).items.map { it.id })
        }

    @Test
    fun aReplyTheHostWroteAgainBeforeItWasReadShowsWhatTheHostHolds() =
        runTest {
            // The row says 3,000 bytes; by the time the text is read the host holds 3,100.
            val host = cutReply()
            host.texts["a1"] = long(3100)
            val harness = Harness(this, responder = host)
            val reply = open(harness, this).items.last()
            assertEquals(long(3100), reply.text)
            assertNull(reply.textBytes, "the message is whole, not cut with no way to read it")
            assertTrue(harness.store.cutFailures.value.isEmpty())
        }

    @Test
    fun aReplyBeingWrittenThatIsAlreadyVeryLongIsNotReadWholeUnasked() =
        runTest {
            val bytes = (ThreadStore.AUTO_TEXT_BYTES + 1).toInt()
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = { FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("a1", "assistant", 5, "", state = "running"))) },
                    texts = hashMapOf("a1" to long(bytes)),
                )
            val harness = Harness(this, responder = host)
            val reply = open(harness, this).items.single()
            assertEquals(1, harness.socket.calls("body").size, "one chunk says how long it is")
            assertEquals(bytes.toLong(), reply.textBytes)
            assertEquals(long(60_000), reply.text)

            harness.store.readCutTexts(ship, asked = "a1")
            runCurrent()
            assertEquals(long(bytes), harness.store.transcript(ship).items.single().text)
        }

    @Test
    fun aQuestionARowStillHoldsPendingIsShownAsTheItemsHoldIt() =
        runTest {
            // The question was answered from the desktop; its row, in an older part of the page, was written before that.
            val host =
                FoldedHost(
                    snapshot = idle(),
                    rows = {
                        FoldedHost.turns(
                            null,
                            FoldedHost.row(FoldedHost.said("a9", "assistant", 10, "Thanks")),
                            FoldedHost.row(FoldedHost.said("q1", "question", 2, "Which?", state = "pending"), FoldedHost.said("a1", "assistant", 3, "So f", state = "running")),
                        )
                    },
                    headers = { args ->
                        when (args.long("from")) {
                            2L -> FoldedHost.items(null, FoldedHost.said("q1", "question", 2, "Which?", state = "resolved"))
                            3L -> FoldedHost.items(null, FoldedHost.said("a1", "assistant", 3, "So far so good"))
                            else -> FoldedHost.items(null, FoldedHost.said("a9", "assistant", 10, "Thanks"))
                        }
                    },
                )
            val harness = Harness(this, responder = host)
            val transcript = open(harness, this)
            assertEquals(listOf("q1", "a1", "a9"), transcript.items.map { it.id })
            assertEquals(ItemState.Resolved, transcript.items[0].state, "an answered question is not offered again")
            assertTrue(transcript.items.none { it.isPendingRequest })
            assertEquals(ItemState.Complete, transcript.items[1].state)
            assertEquals("So far so good", transcript.items[1].text)
            assertTrue(harness.socket.calls("items").all { it.args().long("from") != 2L || it.args().long("through") == 2L }, "one item is read, not a range")
        }

    private fun stopped(settled: JsonObject?): JsonObject =
        FakeHost.event(
            buildJsonObject {
                put("kind", "status")
                put("threadId", Fixtures.SHIP)
                put("status", "idle")
                if (settled != null) put("items", JsonArray(listOf(settled)))
            },
        )

    private fun writing(): Pair<FoldedHost, Gate> {
        val host =
            FoldedHost(
                snapshot = idle(),
                rows = { FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("a1", "assistant", 5, "", state = "running"))) },
                texts = hashMapOf("a1" to "So far"),
            )
        return host to Gate(host) { it.getValue("call").jsonPrimitive.content == "body" }
    }

    @Test
    fun aReplyStoppedWhileItsTextIsReadEndsWithTheTextTheStopCarries() =
        runTest {
            val (_, gate) = writing()
            val harness = Harness(this, responder = gate)
            assertEquals("", open(harness, this).items.single().text)
            assertEquals(1, gate.waiting.size, "the text so far is being read")

            // Stop: the status event carries the reply as it ended.
            val settled =
                buildJsonObject {
                    put("id", "a1")
                    put("threadId", Fixtures.SHIP)
                    put("kind", "assistant")
                    put("text", "So far, and stopped")
                    put("state", "complete")
                }
            harness.socket.deliver(stopped(settled))
            runCurrent()
            val ended = harness.store.transcript(ship).items.single()
            assertEquals("So far, and stopped", ended.text)
            assertEquals(ItemState.Complete, ended.state)

            gate.release(harness.socket)
            runCurrent()
            assertEquals("So far, and stopped", harness.store.transcript(ship).items.single().text, "the older read does not replace it")
        }

    @Test
    fun aReplyEndedByAStatusThatCarriesNoItemsStillGetsTheTextBeingRead() =
        runTest {
            val (_, gate) = writing()
            val harness = Harness(this, responder = gate)
            open(harness, this)
            harness.socket.deliver(stopped(settled = null))
            runCurrent()
            val ended = harness.store.transcript(ship).items.single()
            assertEquals(ItemState.Complete, ended.state)
            assertEquals("", ended.text)

            gate.release(harness.socket)
            runCurrent()
            assertEquals("So far", harness.store.transcript(ship).items.single().text, "the reply is not left blank")
        }

    @Test
    fun itemsThatCannotBeReadFailTheLoad() =
        runTest {
            val host =
                FoldedHost(
                    rows = { FoldedHost.turns(null, FoldedHost.row(FoldedHost.said("u1", "user", 1, "Ship it"), FoldedHost.work("t2", 6, 6, unfinished = 1))) },
                    failing = setOf("items"),
                )
            val harness = Harness(this, responder = host)
            val failed = open(harness, this)
            assertTrue(!failed.loaded)
            assertTrue(failed.error.orEmpty().contains("items"), "the thread says what failed: ${failed.error}")

            host.failing = emptySet()
            harness.store.ensureTranscript(ship)
            runCurrent()
            assertEquals(listOf("u1", "t2"), harness.store.transcript(ship).items.map { it.id })
        }
}
