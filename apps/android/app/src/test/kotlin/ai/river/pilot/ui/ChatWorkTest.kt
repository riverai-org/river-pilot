package ai.river.pilot.ui

import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.ToolCall
import android.app.Application
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.getBoundsInRoot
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
        failed.assertTextContains("$command 0").assertTextContains("Exit 2")
        assertTrue(
            !compose.onNodeWithText("$command 0", useUnmergedTree = true).layout().hasVisualOverflow
        )
        compose.onNodeWithText("Exit 0").assertIsDisplayed()
        val details = compose.onNodeWithTag("work-sheet-work-trace")
        accessibleTarget(details)
        details.assertTextContains("Details").performClick()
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
