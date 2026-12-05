package ai.river.pilot.kit

import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Rule
import org.junit.rules.TemporaryFolder
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class RecordedReplyTest {
    @get:Rule val temporary = TemporaryFolder()
    private val thread = ThreadKey(Fixtures.MAC, Fixtures.SHIP)
    private val questions = """
        [{"id":"choice","question":"Which caches may go?","multiple":true,
          "answer":{"selected":["Nightly snapshots"],"text":"After verification"}},
         {"id":"extra","question":"Anything else?","answer":{"skipped":true}}]
    """
    private val typed = RiverPilotJson.parseToJsonElement(
        """{"type":"answer","question":"q","via":"needs_you","questions":$questions}""",
    )
    private val request = RiverPilotJson.parseToJsonElement("""{"id":"q","question":true,"questions":$questions}""")
    private val header = RiverPilotJson.parseToJsonElement(
        """{"id":"answer-q","seq":9,"kind":"user","state":"complete","answerTo":"q","text":"Answers to your questions (ID q): internal framing"}""",
    ).jsonObject

    private fun item(fields: JsonObject) = JsonObject(fields + ("threadId" to JsonPrimitive(thread.thread))).decode<Item>()

    @Test
    fun typedTurnAndOlderPageAnswersSurviveColdStorageWithoutShowingTransportText() {
        val row = JsonObject(header + ("message" to typed))
        val answer = Turns.page(FoldedHost.turns(null, FoldedHost.row(row)), thread.thread).items.single()
        val event = item(row)
        val legacy = item(JsonObject(header + ("request" to request)))
        val sparse = item(header)
        val expected = listOf("Nightly snapshots · After verification", "Skipped")
        for (reply in listOf(answer, event, legacy, TranscriptReducer.mergeItem(answer, sparse), TranscriptReducer.mergeItem(legacy, sparse))) {
            assertTrue(reply.isQuestionReply)
            assertEquals(expected, reply.recordedQuestions.mapNotNull { it.answer?.label })
            assertEquals(expected.joinToString(" · "), reply.shownText)
        }
        val queued = RiverPilotJson.decodeFromString<QueuedMessage>(
            """{"id":"answer-q","threadId":"t","state":"queued","prompt":"agent framing","answerTo":"q","message":$typed}""",
        )
        assertTrue(queued.isQuestionReply)
        assertEquals(answer.recordedQuestions, queued.message?.questions)
        assertTrue(sparse.isQuestionReply)
        assertTrue(sparse.shownText.isEmpty())
        val unrecognized = item(JsonObject(header + ("message" to RiverPilotJson.parseToJsonElement("""{"type":"some_future_input"}"""))))
        assertFalse(unrecognized.isQuestionReply)
        assertEquals(unrecognized.text, unrecognized.shownText)

        val storage = PhoneStorage(temporary.newFolder(), "wss://fixture")
        storage.saveConversation(thread, TranscriptState().withItems(listOf(answer)))
        val cached = storage.readCache().transcripts.getValue(thread).entries.single() as TranscriptEntry.Message
        assertEquals(answer.recordedQuestions, cached.item.recordedQuestions)
        assertEquals(answer.shownText, cached.item.shownText)
    }

    @Test
    fun expandingACompactAnswerReadsItsFullRecordOnceAndKeepsItAcrossRefreshAndCache() = runTest {
        // 1024-byte headers stop before splitting the next four-byte UTF-8 character.
        val prefix = "q".repeat(1021)
        val question = prefix + "😀 and the rest of the prompt"
        val selection = "s".repeat(1024)
        fun row(prompt: String, choice: String): JsonObject = JsonObject(header + ("message" to RiverPilotJson.parseToJsonElement(
            """{"type":"answer","question":"q","questions":[{"id":"one","question":"$prompt","answer":{"selected":["$choice"]}}]}""",
        )))
        val compact = row(prefix, selection)
        val full = row(question, selection + " chosen").let { JsonObject(it + ("threadId" to JsonPrimitive(thread.thread))) }
        val folded = FoldedHost(rows = { FoldedHost.turns(null, FoldedHost.row(compact)) })
        val directory = temporary.newFolder()
        val harness = Harness(this, storageDirectory = directory, responder = { frame ->
            if (frame.getValue("call").jsonPrimitive.content == "transcript_page") {
                val args = frame.getValue("args").jsonObject
                assertEquals(thread.thread, args.getValue("threadId").jsonPrimitive.content)
                assertEquals(10L, args.getValue("before").jsonPrimitive.content.toLong())
                FakeHost.result(frame, JsonObject(mapOf("threadId" to JsonPrimitive(thread.thread), "items" to JsonArray(listOf(full)))))
            } else folded(frame)
        })
        harness.connect(this)
        harness.store.ensureTranscript(thread)
        runCurrent()
        fun record() = harness.store.transcript(thread).items.single { it.id == "answer-q" }
        val preview = record()
        assertTrue(preview.recordedPreview)
        assertTrue(harness.socket.calls("transcript_page").isEmpty())
        assertTrue(harness.socket.calls("body").isEmpty())
        val received = harness.store.readRecordedAnswer(thread, preview)
        assertEquals(question, received.recordedQuestions.single().question)
        assertEquals(selection + " chosen", received.shownText)
        assertFalse(record().recordedPreview)
        harness.store.resync(thread.host)
        runCurrent()
        assertEquals(received.recordedQuestions, record().recordedQuestions)
        assertFalse(record().recordedPreview)
        assertEquals(received.recordedQuestions, harness.store.readRecordedAnswer(thread, preview).recordedQuestions)
        assertEquals(1, harness.socket.calls("transcript_page").size)

        val storage = PhoneStorage(directory, "wss://fixture")
        storage.saveConversation(thread, harness.store.transcript(thread))
        val cached = storage.readCache().transcripts.getValue(thread).items.single { it.id == preview.id }
        assertFalse(cached.recordedPreview)
        assertEquals(received.recordedQuestions, cached.recordedQuestions)
    }

    @Test
    fun hydratingEitherCopyOfAClippedAnswerKeepsOneConversationRow() {
        val prefix = "a".repeat(1021)
        val clipped = Answer(selected = listOf("s".repeat(1024)), text = prefix)
        val full = Answer(selected = listOf(clipped.selected.single() + " option"), text = prefix + "😀 more")
        fun questions(answer: Answer) = listOf(Question("choice", "Which build?", answer = answer))
        fun card(answer: Answer, preview: Boolean) = Item(
            id = "q", seq = 7, threadId = thread.thread, kind = ItemKind.Question, text = "", state = ItemState.Resolved,
            request = ItemRequest("q", true, questions(answer)), recordedPreview = preview,
        )
        fun reply(answer: Answer, preview: Boolean) = item(header).copy(
            message = ItemMessage("answer", "q", questions(answer)), recordedPreview = preview,
        )
        val records = listOf(card(clipped, true), reply(clipped, true))
        fun rows(vararg incoming: Item) = TranscriptEntry.blocks(TranscriptReducer.merge(records, incoming.toList())).map { it.id }
        assertEquals(listOf("q"), rows(card(full, false)))
        assertEquals(listOf("q"), rows(reply(full, false)))
        assertEquals(listOf("q", "answer-q"), rows(card(full, false), reply(full.copy(text = prefix + "😀 different"), false)))
        // Appending ASCII here would have fit in the 1 KiB header, so this isn't the same answer.
        assertEquals(listOf("q", "answer-q"), rows(card(full.copy(text = prefix + "abcd"), false)))
    }

    @Test
    fun onlyAVisibleQuestionWhichShowsTheRepliesReplacesTheAnswerBubble() {
        val reply = item(JsonObject(header + ("message" to typed)))
        val card = RiverPilotJson.decodeFromString<Item>(
            """{"id":"q","seq":7,"threadId":"${thread.thread}","kind":"question","state":"resolved","text":"Questions","request":$request}""",
        )
        fun ids(vararg items: Item) = TranscriptEntry.blocks(items.toList()).map { it.id }
        assertEquals(listOf(reply.id), ids(reply))
        assertEquals(listOf(card.id), ids(card, reply))
        val fullRequest = requireNotNull(card.request)
        val incomplete = card.copy(request = fullRequest.copy(questions = fullRequest.questions.orEmpty().take(1)))
        assertEquals(listOf(card.id, reply.id), ids(incomplete, reply))
        assertEquals(listOf(card.id, reply.id), ids(card.copy(state = ItemState.Pending), reply))
        val other = card.copy(id = "another")
        assertEquals(listOf(other.id, reply.id), ids(other, reply))
        assertEquals(listOf(card.id), ids(card, reply.copy(message = null, answerTo = null)))
    }
}
