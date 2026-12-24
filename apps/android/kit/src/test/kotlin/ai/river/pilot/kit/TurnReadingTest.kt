package ai.river.pilot.kit

import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** How a turn reads: its conclusion, what answers what, and the line for a run of work. */
class TurnReadingTest {
    @Test
    fun commandDurationsUseOnlyValidHostTimes() {
        val start = "2026-01-15T12:00:00Z"
        fun time(end: String?) = TurnReading.commandDuration(start, end)
        assertNull(time(null))
        assertNull(time("invalid"))
        assertNull(time("2026-01-15T11:59:59Z"))
        assertEquals("0ms", time(start))
        assertEquals("420ms", time("2026-01-15T12:00:00.420Z"))
        assertEquals("3.2s", time("2026-01-15T12:00:03.180Z"))
        assertEquals("2m 5s", time("2026-01-15T12:02:05Z"))
    }

    @Test
    fun liveWorkKeepsTickingAfterTheFirstMinute() {
        val activity = TurnReading.WorkActivity(listOf(item("trace", ItemKind.Reasoning).copy(at = "1970-01-01T00:00:00Z")))
        assertEquals("1s so far", activity.summaryLabel(true, 0).substringBefore(" ·"))
        assertEquals("13m 02s so far", activity.summaryLabel(true, 782000).substringBefore(" ·"))
        assertEquals("1h 01m 03s so far", activity.summaryLabel(true, 3663000).substringBefore(" ·"))
    }

    private fun prompt(id: String) = item(id, ItemKind.User)

    private fun said(
        id: String,
        answers: String? = null,
        display: String? = null,
    ) = item(id, ItemKind.Assistant, text = id, display = display).copy(answers = answers)

    private fun tool(
        id: String,
        state: ItemState = ItemState.Complete,
        at: String? = null,
        doneAt: String? = null,
        name: String = "bash",
    ) = item(id, ItemKind.Tool, state).copy(at = at, doneAt = doneAt, tool = ToolCall(name, buildJsonObject { put("command", "ls") }))

    private fun entries(vararg items: Item) = TranscriptEntry.blocks(items.toList())

    @Test
    fun theLastReplyAfterATurnsWorkConcludesIt() {
        val turn = listOf(prompt("u1"), said("note"), tool("t1"), said("mid"), said("done"), prompt("u2"), said("chat"))
        assertEquals(setOf("done"), TurnReading.conclusions(turn, unfinished = false), "a turn that did no work has no conclusion")
    }

    @Test
    fun aTurnThatHasNotEndedHasNoConclusionYet() {
        val turn = listOf(prompt("u1"), tool("t1"), said("so far"))
        assertTrue(TurnReading.conclusions(turn, unfinished = true).isEmpty())
        assertEquals(setOf("so far"), TurnReading.conclusions(turn, unfinished = false))
        // Work after the last reply leaves the turn without a conclusion until the agent says more.
        assertTrue(TurnReading.conclusions(listOf(prompt("u1"), said("so far"), tool("t1")), unfinished = false).isEmpty())
        assertTrue(ThreadStatus.Waiting.turnUnfinished, "a thread that waits on an answer has not concluded")
        assertTrue(ThreadStatus.Running.turnUnfinished && ThreadStatus.Delegating.turnUnfinished)
        assertTrue(!ThreadStatus.Idle.turnUnfinished && !ThreadStatus.Failed.turnUnfinished)
    }

    @Test
    fun whatTheConversationFoldsButIsNotWorkLeavesTheConclusionAlone() {
        val notice = item("n1", ItemKind.User).copy(notice = true)
        val peer = item("p1", ItemKind.Peer, from = "other")
        val settled = item("q1", ItemKind.Question, ItemState.Resolved)
        // After the reply: each of these joins a "Working" row, and the reply still concludes.
        for (after in listOf(notice, peer, settled)) {
            assertEquals(setOf("done"), TurnReading.conclusions(listOf(prompt("u1"), tool("t1"), said("done"), after), unfinished = false), after.id)
        }
        // Before it: prose the host marks as background is folded too, and is not work.
        val background = said("b1", display = "background")
        assertTrue(TurnReading.conclusions(listOf(prompt("u1"), background, said("chat")), unfinished = false).isEmpty())
        assertEquals(setOf("done"), TurnReading.conclusions(listOf(prompt("u1"), tool("t1"), notice, said("done")), unfinished = false))
    }

    @Test
    fun aRunTheHostSummedUpIsWorkWhenItNamesAToolCall() {
        val summed = Turns.page(FoldedHost.turns(null, FoldedHost.row(FoldedHost.work("t1", 2, 13))), Fixtures.SHIP).items.single()
        assertEquals(setOf("done"), TurnReading.conclusions(listOf(prompt("u1"), summed, said("done")), unfinished = false))
        // The host sums up a notice or a message from another thread after the reply the same way, with no tool call to name.
        val noCall = summed.copy(id = "n1", work = summed.work?.copy(lastTool = null))
        assertEquals(setOf("done"), TurnReading.conclusions(listOf(prompt("u1"), summed, said("done"), noCall), unfinished = false))
        assertTrue(TurnReading.conclusions(listOf(prompt("u1"), noCall, said("chat")), unfinished = false).isEmpty())
    }

    @Test
    fun anAnswerIsPairedWithTheMessageItAnswers() {
        // "u2" was typed while the thread worked. Only work lies between it and its answer.
        val near = entries(prompt("u1"), tool("t1"), prompt("u2"), tool("t2"), said("a2", answers = "u2"))
        val link = TurnReading.answerLinks(near).answers.getValue("a2")
        assertEquals("u2", link.question?.id)
        assertTrue(link.adjacent, "nothing to quote: the question is right above")
        assertEquals("a2", TurnReading.answerLinks(near).questions.getValue("u2").answer.id)

        // A progress note between them: the card quotes the question.
        val apart = entries(prompt("u2"), said("note"), said("a2", answers = "u2"))
        assertTrue(!TurnReading.answerLinks(apart).answers.getValue("a2").adjacent)
    }

    @Test
    fun anAnswerWhoseQuestionIsNotLoadedHasNoQuestion() {
        val links = TurnReading.answerLinks(entries(said("a2", answers = "u-earlier")))
        val link = links.answers.getValue("a2")
        assertNull(link.question)
        assertTrue(!link.adjacent)
        assertTrue(links.questions.isEmpty())
    }

    @Test
    fun aMessageThatAnswersNothingIsNotACard() {
        val links = TurnReading.answerLinks(entries(prompt("u1"), said("a1")))
        assertTrue(links.answers.isEmpty() && links.questions.isEmpty())
    }

    @Test
    fun aRowAsTurnsCarriesItKeepsWhatItAnswers() {
        val reply = buildJsonObject {
            put("id", "a2")
            put("kind", "assistant")
            put("seq", 9)
            put("text", "It is going well.")
            put("state", "complete")
            put("notification", true)
            put("answers", "u2")
        }
        val page = Turns.page(FoldedHost.turns(null, FoldedHost.row(reply)), Fixtures.SHIP)
        assertEquals("u2", page.items.single().answers)
    }

    @Test
    fun aFinishedRunSaysHowLongItTookAndWhatItsCallsDid() {
        val run =
            listOf(
                tool("t1", at = "2026-11-20T10:00:00Z", doneAt = "2026-11-20T10:00:30Z"),
                tool("t2", at = "2026-11-20T10:01:00Z", doneAt = "2026-11-20T10:04:12Z"),
            )
        assertEquals("Worked for 4m12s · ran 2 commands", TurnReading.WorkActivity(run).label(running = false, nowMillis = 0))
        assertEquals("Worked · ran 1 command", TurnReading.WorkActivity(listOf(tool("t1"))).label(running = false, nowMillis = 0))
        val quick = tool("quick", at = "2026-11-20T10:00:00Z", doneAt = "2026-11-20T10:00:00.400Z")
        assertEquals("Worked for 1s · ran 1 command", TurnReading.WorkActivity(listOf(quick)).label(false, 0))
    }

    @Test
    fun aRunTheHostSummedUpCountsTheStepsTheHostCounted() {
        val summed = Turns.page(FoldedHost.turns(null, FoldedHost.row(FoldedHost.work("t1", 2, 13))), Fixtures.SHIP).items.single()
        assertEquals("Worked · 12 steps", TurnReading.WorkActivity(listOf(summed)).label(running = false, nowMillis = 0))
    }

    @Test
    fun aRunReadCallByCallLastsAsLongAsTheSameRunSummedUp() {
        // The host ends a run at its last item's end, or its beginning when it has none.
        val run =
            listOf(
                tool("t1", at = "2026-11-20T10:00:00Z", doneAt = "2026-11-20T10:00:30Z"),
                item("p1", ItemKind.Peer, from = "other").copy(at = "2026-11-20T10:02:00Z"),
            )
        assertEquals("Worked for 2m · ran 1 command", TurnReading.WorkActivity(run).label(running = false, nowMillis = 0))
    }

    @Test
    fun aLaterCopyOfAnAnswerThatOmitsWhatItAnswersKeepsIt() {
        val merged = TranscriptReducer.mergeItem(said("a2", answers = "u2"), said("a2"))
        assertEquals("u2", merged.answers)
    }

    @Test
    fun aRunningRunSaysHowLongSoFarAndWhatItLastCalled() {
        val run =
            listOf(
                tool("t1", at = "2026-11-20T10:00:00Z", doneAt = "2026-11-20T10:00:30Z", name = "read"),
                tool("t2", ItemState.Running, at = "2026-11-20T10:01:00Z", name = "bash"),
            )
        val now = java.time.Instant.parse("2026-11-20T10:03:00Z").toEpochMilli()
        val activity = TurnReading.WorkActivity(run)
        assertEquals(2, activity.eventCount)
        assertEquals("3m", activity.elapsed(now))
        assertEquals("ls", activity.current)
        assertEquals("3m so far · ran 1 command · used 1 tool", activity.label(running = true, nowMillis = now))
    }

    @Test
    fun fileCountsAreDistinctAndFoldedRunsKeepTheirStepCount() {
        val file = tool("read").copy(tool = ToolCall("read_file", buildJsonObject { put("path", "/repo/build.kt") }))
        val edits = ToolCall("edit_file", RiverPilotJson.parseToJsonElement("""{"edits":[{"path":"a"},{"path":"b"},{"path":"a"}]}"""))
        val summed = Turns.page(FoldedHost.turns(null, FoldedHost.row(FoldedHost.work("fold", 2, 13))), Fixtures.SHIP).items.single()
        val run = listOf(file, file.copy(id = "again"), tool("edit").copy(tool = edits), summed)
        val activity = TurnReading.WorkActivity(run)
        assertEquals(15, activity.eventCount)
        assertEquals("Worked · read 1 file · edited 2 files · 12 steps", activity.label(false, 0))
        assertEquals("Edited 2 files", edits.title(active = false))
        assertEquals("Reading build.kt", file.tool!!.title(active = true))
        val encoded = ToolCall("search", kotlinx.serialization.json.JsonPrimitive("""{"query":"two roots"}"""))
        assertEquals("Searching two roots", encoded.title(active = true))
        assertEquals(mapOf("query" to "two roots"), encoded.fields())
    }

    @Test
    fun durationsReadAsTheDesktopWritesThem() {
        assertEquals("", TurnReading.formatDuration(999))
        assertEquals("37s", TurnReading.formatDuration(37_000))
        assertEquals("4m", TurnReading.formatDuration(240_000))
        assertEquals("4m12s", TurnReading.formatDuration(252_000))
        assertEquals("2h5m", TurnReading.formatDuration(7_500_000))
        assertEquals("3d4h", TurnReading.formatDuration(273_600_000))
    }
}
