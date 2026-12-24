package ai.river.pilot.ui

import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.ToolCall
import ai.river.pilot.kit.toJson
import android.app.Application
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class ChatWorkTest : RiverPilotJourneyBase() {
    private fun SemanticsNodeInteraction.layout(): TextLayoutResult {
        val results = mutableListOf<TextLayoutResult>()
        performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(results) }
        return results.single()
    }

    @Test
    @Config(qualifiers = "w320dp-h640dp")
    fun briefMarkdownKeepsWideNumericColumnsReachableAtLargeType() {
        val table =
            """
            | Checkpoint | Loss | To redo | Change |
            | --- | --- | --- | --- |
            | Step 48,000 | 2.31 | 40 minutes | **+13.2** |
            | Step 46,000 | 2.34 | 7 hours | −1.3 |
            """
                .trimIndent()
        compose.setContent { RiverPilotTheme(readingPercent = 180) { BriefBody(null, table) } }
        compose.onNodeWithText("Step 48,000").assertIsDisplayed()
        val last = compose.onNodeWithText("−1.3").performScrollTo().assertIsDisplayed()
        val first = compose.onNodeWithText("+13.2").assertIsDisplayed()
        assertEquals(first.getBoundsInRoot().right, last.getBoundsInRoot().right)
        assertTrue(!last.layout().hasVisualOverflow)
        compose.onNodeWithText("Step 46,000").performScrollTo().assertIsDisplayed()
    }

    @Test
    fun tableKeepsSignedNumbersAlignedAndFindMarksAfterStreaming() {
        connect()
        val key = open(host.runningThread)
        val report =
            """
            One **shard** caused it. Shard `0412` repeated.

            - Every other shard was read once.

            | Checkpoint | Loss | Change |
            | --- | --- | --- |
            | Step 48,000 | 2.31 | +13.2 |
            | Step 46,000 | 2.34 | 0.0 |
            """
                .trimIndent()
        host.publishItem(key.thread, "report", "assistant", report, 500)
        waitFor("assistant-report")
        val above = compose.onNodeWithText("+13.2").assertIsDisplayed()
        val below = compose.onNodeWithText("0.0").assertIsDisplayed()
        val style = above.layout().layoutInput.style
        assertTrue(style.fontSize >= 15.sp)
        assertEquals("tnum", style.fontFeatureSettings)
        val first = above.getBoundsInRoot()
        val second = below.getBoundsInRoot()
        assertEquals(first.right, second.right)
        assertTrue(second.top - first.bottom >= 12.dp)
        assertEquals(first.top, compose.onNodeWithText("Step 48,000").getBoundsInRoot().top)

        compose.onNodeWithTag("find-in-thread").performClick()
        val field = compose.onNodeWithTag("find-field")
        field.performTextInput("shard")
        waitFor("find-match")
        val paragraph = compose.onNodeWithText("One shard caused it. Shard 0412 repeated.")
        val bullet = compose.onNodeWithText("Every other shard was read once.")
        settled("all occurrences in the selected reply are visibly marked") {
            paragraph.marks() == listOf(4..8, 21..25) && bullet.marks() == listOf(12..16)
        }
        paragraph.assertIsDisplayed()
        bullet.assertIsDisplayed()
        compose.onNodeWithTag("find-count").assertTextContains("1 of 1")
        host.publishItem(key.thread, "report", "assistant", "$report\n| Shard | 3.45 | −1.3 |", 500)
        settled("new table cell is highlighted without losing earlier marks") {
            compose.onAllNodesWithText("Shard").fetchSemanticsNodes().isNotEmpty() &&
                compose.onNodeWithText("Shard").marks() == listOf(0..4) &&
                paragraph.marks().size == 2
        }
        compose.onNodeWithText("Shard").assertIsDisplayed()
        compose.onNodeWithTag("find-done").performClick()
        assertTrue(paragraph.marks().isEmpty())
    }

    private fun SemanticsNodeInteraction.marks() =
        fetchSemanticsNode()
            .config[SemanticsProperties.Text]
            .single()
            .spanStyles
            .filter { it.item.background != Color.Unspecified }
            .map { it.start until it.end }

    @Test
    fun commandStatusAndArgumentsSurviveOpeningDetailsWithoutReadingOutput() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "start", "user", "Check the run", 100)
        val reasoning = "Compare the loss first. " + "Then inspect the input. ".repeat(10)
        host.publishItem(key.thread, "trace", "reasoning", reasoning, 101)
        val command = "python tools/loss.py --from 48000 --to 48400"
        for ((index, code) in listOf(2, 0, null).withIndex()) {
            host.publishToolHeader(
                Item(
                    id = "cmd-$index",
                    seq = 102L + index,
                    threadId = key.thread,
                    kind = ItemKind.Tool,
                    state = ItemState.Complete,
                    text = "",
                    tool =
                        ToolCall(
                            "bash",
                            buildJsonObject {
                                put("command", "$command $index")
                                put("description", "Check loss")
                            },
                            outputBytes = 4096,
                            exitCode = code,
                        ),
                )
            )
        }
        host.publishItem(key.thread, "end", "assistant", "Done", 105)
        waitFor("assistant-end")
        val work = compose.onNodeWithTag("work-trace")
        work.performClick()
        work.performClick()
        assertEquals(listOf(HapticFeedbackType.ToggleOn, HapticFeedbackType.ToggleOff), haptics)
        work.performClick()
        val preview = compose.onNodeWithTag("inline-reasoning-trace")
        accessibleTarget(preview)
        compose.onNodeWithText(reasoning).assertDoesNotExist()
        preview.performClick()
        compose.onNodeWithText(reasoning).assertIsDisplayed()
        preview.performClick()
        compose.onNodeWithText(reasoning).assertDoesNotExist()
        val failed = compose.onNodeWithTag("inline-tool-cmd-0")
        failed.assertTextContains("Check loss").assertTextContains("exit 2")
        accessibleTarget(failed)
        failed.performClick()
        compose.onNodeWithText("$ $command 0").assertIsDisplayed()
        failed.performClick()
        compose.onNodeWithText("exit 0").assertIsDisplayed()
        accessibleTarget(work)
        assertEquals(
            "Open work details",
            work.fetchSemanticsNode().config[SemanticsActions.OnLongClick].label,
        )
        compose.onNodeWithContentDescription("Open work details").assertDoesNotExist()
        work.performSemanticsAction(SemanticsActions.OnLongClick)
        compose
            .onNodeWithTag("tool-disclosure-cmd-0")
            .performScrollTo()
            .assertTextContains("Exit 2")
            .assertTextContains("$command 0")
            .performClick()
        compose.onNodeWithTag("rest-output-cmd-0").performScrollTo().assertIsDisplayed()
        assertTrue(host.bodyReads.isEmpty())
    }

    @Test
    fun explorationGroupsOnlyNeighborsAndReadsNoOutputWhenOpened() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "prompt", "user", "Inspect the project", 100)
        val kinds =
            listOf(
                "read_file",
                "search",
                "read_file",
                "web_search",
                "bash",
                "read_file",
                "read_thread",
                "read_activity",
            )
        kinds.forEachIndexed { index, name ->
            host.publishToolHeader(
                Item(
                    id = "op$index",
                    seq = 101L + index,
                    threadId = key.thread,
                    kind = ItemKind.Tool,
                    state = ItemState.Complete,
                    text = "",
                    tool =
                        ToolCall(
                            name,
                            buildJsonObject {
                                when (name) {
                                    "read_file" -> put("path", "main.kt")
                                    "bash" -> put("command", "check")
                                    else -> put("query", "symbol")
                                }
                            },
                            outputBytes = 4000,
                        ),
                )
            )
        }
        host.publishItem(key.thread, "end", "assistant", "Done", 110)
        waitFor("assistant-end")
        val group = compose.onNodeWithTag("work-op0")
        group.performClick()
        val explore = compose.onNodeWithTag("explore-op0")
        accessibleTarget(explore.assertTextContains("Explored 1 file · 2 searches"))
        val first = compose.onNodeWithTag("inline-tool-op0")
        first.assertDoesNotExist()
        compose.onNodeWithTag("inline-tool-op4").assertIsDisplayed()
        compose.onNodeWithTag("inline-tool-op5").assertIsDisplayed()
        compose.onNodeWithTag("inline-tool-op6").assertExists()
        compose.onNodeWithTag("inline-tool-op7").assertExists()
        compose.onNodeWithTag("explore-op5").assertDoesNotExist()
        explore.performClick()
        first.assertIsDisplayed()
        compose.onNodeWithTag("inline-tool-op3").assertExists()
        first.performClick()
        compose.onNodeWithTag("rest-output-op0").assertIsDisplayed()
        explore.performClick()
        first.assertDoesNotExist()
        assertTrue(host.bodyReads.isEmpty())
        group.performClick()
        explore.assertDoesNotExist()
    }

    @Test
    fun silentRepliesLeaveOneExpandableGroupWithEveryStep() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "start", "user", "Build", 100)
        host.publishItem(key.thread, "progress", "assistant", "Working on it", 101)
        listOf(
                "reasoning",
                "assistant",
                "reasoning",
                "assistant",
                "reasoning",
                "reasoning",
                "assistant",
                "tool",
                "tool",
            )
            .forEachIndexed { index, kind ->
                host.publishItem(
                    key.thread,
                    "event$index",
                    kind,
                    if (kind == "assistant") "\u2063" else "Step $index",
                    102 + index,
                )
            }
        host.publishItem(key.thread, "done", "assistant", "Installed", 111)
        waitFor("assistant-done")
        compose.onNodeWithTag("assistant-progress").assertIsDisplayed()
        listOf(1, 3, 6).forEach { compose.onNodeWithTag("assistant-event$it").assertDoesNotExist() }
        listOf(2, 4, 7).forEach { compose.onNodeWithTag("work-event$it").assertDoesNotExist() }
        compose.onNodeWithTag("work-event0").performClick()
        listOf(0, 2, 4, 5).forEach {
            compose.onNodeWithTag("inline-reasoning-event$it").assertExists()
        }
        compose.onNodeWithText("Step 7").assertExists()
        compose.onNodeWithText("Step 8").assertExists()
    }

    @Test
    fun proposedEditsKeepTheActualResultVisibleAndTheTrailingClockLive() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "request", "user", "Edit", 100)
        val result = "Could not apply change"
        host.publishToolHeader(
            Item(
                id = "refused",
                seq = 101,
                threadId = key.thread,
                kind = ItemKind.Tool,
                text = "",
                state = ItemState.Complete,
                at = "2026-01-01T12:00:00Z",
                tool =
                    ToolCall(
                        "edit_file",
                        buildJsonObject {
                            put("path", "main.kt")
                            put("old_string", "a\nsame\nb")
                            put("new_string", "A\nsame\nB")
                        },
                        output = result,
                    ),
            )
        )
        waitFor("work-refused")
        compose.onNodeWithTag("work-refused").performClick()
        compose.onNodeWithText(result).assertIsDisplayed()
        compose.onNodeWithText("+2").assertExists()
        compose.onNodeWithText("−2").assertExists()
        val current = compose.onNodeWithTag("work-current-work-refused", useUnmergedTree = true)
        current.assertIsDisplayed()
        host.publishItem(key.thread, "result", "assistant", "Done", 102)
        waitFor("assistant-result")
        current.assertDoesNotExist()
        assertTrue(host.bodyReads.isEmpty())
    }

    @Test
    fun hostedExecutionNeverOffersLocalCancellationOrShellMetadata() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "request", "user", "Review", 100)
        host.publishToolHeader(
            Item(
                id = "remote",
                seq = 101,
                threadId = key.thread,
                kind = ItemKind.Tool,
                text = "",
                state = ItemState.Running,
                tool = ToolCall("code_execution", buildJsonObject { put("code", "sample()") }),
            )
        )
        waitFor("work-remote")
        val group = compose.onNodeWithTag("work-remote")
        group.performClick()
        compose.onNodeWithTag("cancel-tool-remote").assertDoesNotExist()
        compose.onNodeWithTag("inline-tool-remote").performClick()
        compose.onNodeWithText("sample()", substring = true).assertIsDisplayed()
        compose.onNodeWithTag("cancel-tool-remote").assertDoesNotExist()
        group.performSemanticsAction(SemanticsActions.OnLongClick)
        compose.onNodeWithTag("work-detail-remote").assertIsDisplayed()
        compose.onNodeWithTag("cancel-tool-remote").assertDoesNotExist()
    }

    @Test
    fun hostedSearchAndPageReadsDoNotOfferCancelInAnExploration() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "request", "user", "Read", 100)
        listOf("web_search", "open_page").forEachIndexed { index, name ->
            host.publishToolHeader(
                Item(
                    id = "web$index",
                    seq = 101L + index,
                    threadId = key.thread,
                    kind = ItemKind.Tool,
                    text = "",
                    state = ItemState.Running,
                    tool = ToolCall(name, buildJsonObject { put("query", "test") }),
                )
            )
        }
        waitFor("work-web0")
        compose.onNodeWithTag("work-web0").performClick()
        compose.onNodeWithTag("explore-web0").performClick()
        repeat(2) { index ->
            compose.onNodeWithTag("inline-tool-web$index").performClick()
            compose.onNodeWithTag("cancel-tool-web$index").assertDoesNotExist()
        }
    }

    @Test
    fun onlyTheComputerExecutedWebSearchCanBeCancelledInlineAndInHistory() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "prompt", "user", "Research", 200)
        val row = checkNotNull(model.store.host(key.host)?.thread(key.thread))
        val calls = listOf("local", "remote")
        calls.forEachIndexed { index, id ->
            host.publishToolHeader(
                Item(
                    id = id,
                    seq = 201L + index,
                    threadId = key.thread,
                    kind = ItemKind.Tool,
                    text = "",
                    state = ItemState.Running,
                    tool = ToolCall("web_search", buildJsonObject { put("query", "test") }),
                )
            )
        }
        waitFor("work-local")
        val group = compose.onNodeWithTag("work-local")
        group.performClick()
        compose.onNodeWithTag("explore-local").performClick()
        calls.forEach { compose.onNodeWithTag("inline-tool-$it").performClick() }
        val cancel = compose.onNodeWithTag("cancel-tool-local")
        cancel.assertDoesNotExist()
        host.publishThread(key.thread, row.copy(runningTools = listOf("local")).toJson().jsonObject)
        waitFor("cancel-tool-local")
        cancel.assertIsEnabled()
        compose.onNodeWithTag("cancel-tool-remote").assertDoesNotExist()
        host.publishThread(key.thread, row.copy(runningTools = emptyList()).toJson().jsonObject)
        waitFor("cancel-tool-local", present = false)
        group.performScrollTo().performClick()
        group.performSemanticsAction(SemanticsActions.OnLongClick)
        host.publishThread(key.thread, row.copy(runningTools = listOf("local")).toJson().jsonObject)
        waitFor("cancel-tool-local")
        compose.onNodeWithTag("work-detail-remote").assertExists()
        compose.onNodeWithTag("cancel-tool-remote").assertDoesNotExist()
        cancel.performScrollTo().performClick()
        val action = acted("cancel_tool")
        assertEquals(key.thread, text(action, "id"))
        assertEquals("local", text(action, "call"))
        assertTrue(host.acted("stop") == null)
    }

    @Test
    fun openingManyEditsPreviewsOnlyOneAndOffersCollapseAtTheBottom() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "prompt", "user", "Edit files", 100)
        repeat(12) { index ->
            host.publishToolHeader(
                Item(
                    id = "patch$index",
                    seq = 101L + index,
                    threadId = key.thread,
                    kind = ItemKind.Tool,
                    state = ItemState.Complete,
                    text = "",
                    tool =
                        ToolCall(
                            "edit_file",
                            buildJsonObject {
                                put("path", "$index.kt")
                                put("old_string", "old\n".repeat(50))
                                put("new_string", "new\n".repeat(50))
                            },
                            outputBytes = 2048,
                        ),
                )
            )
        }
        host.publishItem(key.thread, "done", "assistant", "Finished", 113)
        waitFor("assistant-done")
        val group = compose.onNodeWithTag("work-patch0")
        group.performClick()
        compose.onAllNodesWithTag("work-expand").assertCountEquals(1)
        compose.onNodeWithTag("work-expand").performScrollTo().performClick()
        compose.onNodeWithTag("work-full-diff").assertIsDisplayed()
        compose.onNodeWithContentDescription("Close code").performClick()
        compose.onNodeWithTag("collapse-work-patch0").performScrollTo().performClick()
        compose.onNodeWithTag("inline-work").assertDoesNotExist()
        assertTrue(host.bodyReads.isEmpty())
    }

    @Test
    fun runningHeaderWithNoOutputDoesNotClaimCompleteEditCounts() {
        val tool =
            ToolCall(
                "edit_file",
                buildJsonObject {
                    put("path", "partial.kt")
                    put("old_string", "before")
                    put("new_string", "x".repeat(1024))
                },
                fromHeader = true,
            )
        val step =
            Item(
                "partial",
                threadId = "thread",
                kind = ItemKind.Tool,
                state = ItemState.Running,
                text = "",
                tool = tool,
            )
        val expansion = WorkExpansion()
        compose.setContent {
            RiverPilotTheme {
                ToolDetailContent(
                    ai.river.pilot.kit.ThreadKey("host", "thread"),
                    step,
                    expansion,
                    initiallyExpanded = true,
                    readMore = { _, _, _ -> },
                )
                WorkPreviewDialog(expansion) {}
            }
        }
        compose.onNodeWithText("+1").assertDoesNotExist()
        compose.onNodeWithTag("work-expand").performClick()
        compose.onNodeWithTag("work-preview-details").assertIsDisplayed()
        compose.onNodeWithText("+1").assertDoesNotExist()
    }

    @Test
    fun aHeaderCutAtOneKiBIsMarkedAsAPreviewEvenWhenAnotherEditArrives() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "prompt", "user", "Check the patch", 210)
        fun edit(id: String, seq: Long) =
            Item(
                id = id,
                seq = seq,
                threadId = key.thread,
                kind = ItemKind.Tool,
                state = ItemState.Complete,
                text = "",
                tool =
                    ToolCall(
                        "edit_file",
                        buildJsonObject {
                            put("path", "$id.kt")
                            put("old_string", "before")
                            put("new_string", "x".repeat(1024))
                        },
                        outputBytes = 6,
                    ),
            )
        repeat(6) { host.publishToolHeader(edit("other$it", 211L + it)) }
        host.publishToolHeader(edit("earlier", 217))
        settled { model.store.transcript(key).items.any { it.id == "earlier" } }
        compose.onNodeWithTag("work-other0").performClick()
        compose.onNodeWithText("+1").assertDoesNotExist()
        compose.onNodeWithTag("work-expand").performClick()
        val preview = compose.onNodeWithTag("work-preview-details").assertIsDisplayed()
        host.publishToolHeader(edit("later", 218))
        settled { model.store.transcript(key).items.any { it.id == "later" } }
        compose.onNodeWithTag("work-full-diff").assertIsDisplayed()
        compose.onNodeWithText("earlier.kt").assertIsDisplayed()
        preview.performClick()
        compose.onNodeWithTag("work-details").assertIsDisplayed()
        compose.onNodeWithTag("work-detail-earlier").assertIsDisplayed()
        compose.onNodeWithTag("rest-output-earlier").assertExists()
        assertTrue(host.bodyReads.isEmpty())
    }

    @Test
    fun anOpenReadStaysOpenWhenItJoinsAnExplorationAndTheParentReopens() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "ask", "user", "Check files", 200)
        val read =
            Item(
                id = "first",
                seq = 201,
                threadId = key.thread,
                kind = ItemKind.Tool,
                state = ItemState.Complete,
                text = "",
                tool =
                    ToolCall(
                        "read_file",
                        buildJsonObject { put("path", "lib.kt") },
                        outputBytes = 8,
                    ),
            )
        host.publishToolHeader(read)
        waitFor("work-first")
        val group = compose.onNodeWithTag("work-first")
        group.performClick()
        compose.onNodeWithTag("inline-tool-first").performClick()
        val output = compose.onNodeWithTag("rest-output-first").assertIsDisplayed()
        host.publishToolHeader(read.copy(id = "second", seq = 202))
        waitFor("explore-first")
        output.assertIsDisplayed()
        group.performClick()
        output.assertDoesNotExist()
        group.performClick()
        output.assertIsDisplayed()
        assertTrue(host.bodyReads.isEmpty())
    }

    @Test fun loadedReadKeepsItsCursorWhenASecondReadArrives() = regroupRead(false)

    @Test fun pendingReadCompletesInsideTheNewExploration() = regroupRead(true)

    private fun regroupRead(pending: Boolean) {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "request", "user", "Inspect", 100)
        val read =
            Item(
                id = "read1",
                seq = 101,
                threadId = key.thread,
                kind = ItemKind.Tool,
                state = ItemState.Complete,
                text = "",
                tool =
                    ToolCall(
                        "read_file",
                        buildJsonObject { put("path", "test.kt") },
                        outputBytes = 6,
                    ),
            )
        host.publishToolHeader(read)
        waitFor("work-read1")
        compose.onNodeWithTag("work-read1").performClick()
        compose.onNodeWithTag("inline-tool-read1").performClick()
        val more = compose.onNodeWithTag("rest-output-read1")
        more.performClick()
        settled { host.bodyReads.size == 1 }
        if (!pending) {
            host.finishBody("abc", next = 3)
            waitFor("tool-output-read1")
        }
        host.publishToolHeader(read.copy(id = "read2", seq = 102))
        waitFor("explore-read1")
        if (pending) {
            more.assertIsNotEnabled()
            host.finishBody("abc", next = 3)
            waitFor("tool-output-read1")
        }
        compose.onNodeWithText("abc").assertExists()
        more.performScrollTo().performClick()
        settled { host.bodyReads.size == 2 }
        host.finishBody("def", next = null)
        waitFor("rest-output-read1", present = false)
        compose.onNodeWithText("abcdef").assertExists()
    }

    @Test
    fun inlineCancelTargetsOnlyTheCurrentToolAndNeverStopsTheTurn() {
        connect()
        val key = open(host.runningThread)
        val call =
            model.store.host(key.host)!!.snapshot!!.items.single {
                it.threadId == key.thread && it.isToolInFlight
            }
        compose.onNodeWithTag("work-${call.id}").performClick()
        compose.onNodeWithTag("inline-tool-${call.id}").performClick()
        compose.onNodeWithTag("cancel-tool-${call.id}").performScrollTo().performClick()
        assertEquals(call.id, text(acted("cancel_tool"), "call"))
        assertEquals(key.thread, text(acted("cancel_tool"), "id"))
        assertTrue(host.acted("stop") == null)
        compose.onNodeWithTag("work-details").assertDoesNotExist()
    }

    @Test
    fun aSingleThoughtOpensWithItsGroupAndShowsItsLiveState() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "start", "user", "Check it", 200)
        val thought =
            Item(
                id = "one",
                seq = 201,
                threadId = key.thread,
                kind = ItemKind.Reasoning,
                state = ItemState.Running,
                text = "Compare the results",
            )
        host.publishToolHeader(thought)
        waitFor("work-one")
        compose.onNodeWithTag("work-one").performClick()
        val step = compose.onNodeWithTag("inline-reasoning-one")
        step.assertTextContains("Thinking")
        compose.onNodeWithTag("thought-body-one").assertIsDisplayed()
        step.performClick()
        host.publishToolHeader(
            thought.copy(state = ItemState.Complete, text = "Compare the two results")
        )
        settled {
            model.store.transcript(key).items.any {
                it.id == "one" && it.state == ItemState.Complete
            }
        }
        step.assertTextContains("Thought")
        compose.onNodeWithTag("thought-body-one").assertDoesNotExist()
    }

    @Test
    fun questionTargetsStayAccessibleAndApprovalKeepsBothActionsDistinct() {
        connect()
        val key = open(host.waitingThread)
        val answer = compose.onNodeWithTag("answer")
        answer.assertIsNotEnabled()
        val option = compose.onNodeWithTag("option-Roots")
        accessibleTarget(option)
        option.performClick().assertIsSelected()
        accessibleTarget(answer.assertIsEnabled())
        host.publishApproval(key.thread)
        settled { model.store.host(key.host)?.snapshot?.items?.any { it.id == "another" } == true }
        compose.onNodeWithContentDescription("Next request").performClick()
        accessibleTarget(compose.onNodeWithTag("deny").assertTextContains("Deny"))
        accessibleTarget(compose.onNodeWithTag("approve").assertTextContains("Allow"))
        val foreground =
            compose.onNodeWithText("Allow", useUnmergedTree = true).layout().layoutInput.style.color
        assertTrue(
            (RiverPilotPalette.needsYou.luminance() + 0.05f) / (foreground.luminance() + 0.05f) >=
                4.5f
        )
        assertTrue(host.approvals.isEmpty() && host.answers.isEmpty())
    }
}
