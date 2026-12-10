package ai.river.pilot.ui

import ai.river.pilot.kit.ActionFeedback
import android.app.Application
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertHasClickAction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w400dp-h800dp")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class ComposerModelPickerTest {
    @get:Rule val compose = createComposeRule()

    private fun assertAccessibleTarget(tag: String) {
        val bounds = compose.onNodeWithTag(tag).getBoundsInRoot()
        assertTrue(
            "$tag width was ${bounds.right - bounds.left}",
            bounds.right - bounds.left >= RiverPilotMetrics.touchTarget - 0.5.dp,
        )
        assertTrue(
            "$tag height was ${bounds.bottom - bounds.top}",
            bounds.bottom - bounds.top >= RiverPilotMetrics.touchTarget - 0.5.dp,
        )
    }

    @Test
    fun composerModelLabelFormatsSlugEffortAndWindow() {
        assertEquals("Model", composerModelLabel("", null, null, "Model"))
        assertEquals("Model", composerModelLabel("   ", "", 0L, "Model"))
        assertEquals("gpt-6-astra", composerModelLabel("gpt-6-astra", "", null, "Model"))
        assertEquals(
            "gpt-6-astra · medium",
            composerModelLabel("openai/gpt-6-astra", "medium", null, "Model"),
        )
        assertEquals(
            "claude-opus-5 · xhigh · 1M",
            composerModelLabel("anthropic/claude-opus-5", "xhigh", 1_000_000L, "Model"),
        )
        assertEquals("Model · high · 200K", composerModelLabel("", "high", 200_000L, "Model"))
        assertEquals("provider/", composerModelLabel("provider/", null, -100L, "Model"))
    }

    @Test
    fun composerStartsSingleRowAndAnimatesToTwoRowsOnFocus() {
        var modelClicks = 0
        var attachClicks = 0
        compose.setContent {
            RiverPilotTheme(dark = true) {
                val focus = LocalFocusManager.current
                Column {
                    TextButton(
                        onClick = { focus.clearFocus() },
                        modifier = Modifier.testTag("clear-focus"),
                    ) {
                        Text("Blur")
                    }
                    ConversationComposer(
                        text = "",
                        onChange = {},
                        writtenAnswer = false,
                        editable = true,
                        canSend = false,
                        onSend = {},
                        stop = null,
                        canStop = false,
                        onStop = {},
                        onAttach = { attachClicks += 1 },
                        canAttach = true,
                        modelLabel = "claude-opus-5 · xhigh",
                        canChooseModel = true,
                        onChooseModel = { modelClicks += 1 },
                    )
                }
            }
        }

        // Unfocused with empty text: compact single-row pill with no model chip.
        compose.onNodeWithTag("composer-model").assertDoesNotExist()
        val collapsedComposer =
            compose.onNodeWithTag("composer").assertIsDisplayed().getBoundsInRoot()
        val collapsedAttach = compose.onNodeWithTag("attach").assertIsDisplayed().getBoundsInRoot()
        val collapsedSend = compose.onNodeWithTag("send").assertIsDisplayed().getBoundsInRoot()
        assertEquals(collapsedAttach.top.value, collapsedComposer.top.value, 1f)
        assertEquals(collapsedSend.top.value, collapsedComposer.top.value, 1f)
        assertTrue(
            "Text sits beside attach when collapsed",
            collapsedComposer.left >= collapsedAttach.right - 1.dp,
        )
        assertTrue(
            "Text stays clear of send when collapsed",
            collapsedComposer.right <= collapsedSend.left + 1.dp,
        )

        // Focusing expands into two rows and reveals the model selector pill.
        compose.onNodeWithTag("composer").performClick()
        compose.waitForIdle()
        val expandedComposer = compose.onNodeWithTag("composer").getBoundsInRoot()
        val expandedAttach = compose.onNodeWithTag("attach").getBoundsInRoot()
        val model =
            compose
                .onNodeWithTag("composer-model")
                .assertIsDisplayed()
                .assertIsEnabled()
                .assertHasClickAction()
                .assertTextEquals("claude-opus-5 · xhigh")
                .getBoundsInRoot()
        val expandedSend = compose.onNodeWithTag("send").getBoundsInRoot()

        assertTrue(
            "Attach sits below text when focused",
            expandedAttach.top >= expandedComposer.bottom - 1.dp,
        )
        assertTrue(
            "Model pill sits below text when focused",
            model.top >= expandedComposer.bottom - 1.dp,
        )
        assertTrue(
            "Send sits below text when focused",
            expandedSend.top >= expandedComposer.bottom - 1.dp,
        )
        assertTrue("Model pill sits beside attach", model.left >= expandedAttach.right - 1.dp)
        assertTrue("Model pill stays clear of Send", model.right <= expandedSend.left + 1.dp)

        compose.onNodeWithTag("attach").performClick()
        compose.onNodeWithTag("composer-model").performClick()
        assertEquals(1, attachClicks)
        assertEquals(1, modelClicks)

        // Clearing focus while empty collapses cleanly back to a single row.
        compose.onNodeWithTag("clear-focus").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("composer-model").assertDoesNotExist()
        val recollapsedComposer = compose.onNodeWithTag("composer").getBoundsInRoot()
        val recollapsedAttach = compose.onNodeWithTag("attach").getBoundsInRoot()
        assertEquals(recollapsedAttach.top.value, recollapsedComposer.top.value, 1f)
    }

    @Test
    fun twoRowComposerPlacesTextAboveControlsAndOpensModelPicker() {
        var modelClicks = 0
        var attachClicks = 0
        var stopClicks = 0
        var sendClicks = 0
        var afterTurnClicks = 0
        compose.setContent {
            RiverPilotTheme(dark = true) {
                ConversationComposer(
                    text = "Check the diff",
                    onChange = {},
                    writtenAnswer = false,
                    editable = true,
                    canSend = true,
                    onSend = { sendClicks += 1 },
                    stop = ActionFeedback.Ready,
                    canStop = true,
                    onStop = { stopClicks += 1 },
                    onAttach = { attachClicks += 1 },
                    canAttach = true,
                    onSendAfterTurn = { afterTurnClicks += 1 },
                    modelLabel = "claude-opus-5 · xhigh",
                    canChooseModel = true,
                    onChooseModel = { modelClicks += 1 },
                )
            }
        }

        val composer = compose.onNodeWithTag("composer").assertIsDisplayed().getBoundsInRoot()
        val attach =
            compose.onNodeWithTag("attach").assertIsDisplayed().assertIsEnabled().getBoundsInRoot()
        val model =
            compose
                .onNodeWithTag("composer-model")
                .assertIsDisplayed()
                .assertIsEnabled()
                .assertHasClickAction()
                .assertTextEquals("claude-opus-5 · xhigh")
                .getBoundsInRoot()
        val stop =
            compose.onNodeWithTag("stop").assertIsDisplayed().assertIsEnabled().getBoundsInRoot()
        val send =
            compose.onNodeWithTag("send").assertIsDisplayed().assertIsEnabled().getBoundsInRoot()

        assertTrue("Attach sits below the text field", attach.top >= composer.bottom - 1.dp)
        assertTrue("Model pill sits below the text field", model.top >= composer.bottom - 1.dp)
        assertTrue("Stop sits below the text field", stop.top >= composer.bottom - 1.dp)
        assertTrue("Send sits below the text field", send.top >= composer.bottom - 1.dp)

        assertTrue("Model pill sits beside attach", model.left >= attach.right - 1.dp)
        assertTrue("Model pill stays clear of Stop", model.right <= stop.left + 1.dp)
        assertTrue("Stop stays clear of Send", stop.right <= send.left + 1.dp)

        assertAccessibleTarget("attach")
        assertAccessibleTarget("composer-model")
        assertAccessibleTarget("stop")
        assertAccessibleTarget("send")

        compose.onNodeWithTag("attach").performClick()
        compose.onNodeWithTag("composer-model").performClick()
        compose.onNodeWithTag("stop").performClick()
        compose.onNodeWithTag("send").performClick()
        assertEquals(1, attachClicks)
        assertEquals(1, modelClicks)
        assertEquals(1, stopClicks)
        assertEquals(1, sendClicks)

        compose.onNodeWithTag("send").performTouchInput { longClick() }
        compose.onNodeWithTag("send-menu-after-turn").assertIsDisplayed().performClick()
        assertEquals(1, afterTurnClicks)
    }

    @Test
    fun modelPillDisablesWhenOfflineAndHidesForWrittenAnswers() {
        val online = mutableStateOf(false)
        val writtenAnswer = mutableStateOf(false)
        var modelClicks = 0
        compose.setContent {
            RiverPilotTheme(dark = false) {
                ConversationComposer(
                    text = "Draft",
                    onChange = {},
                    writtenAnswer = writtenAnswer.value,
                    editable = true,
                    canSend = false,
                    onSend = {},
                    stop = null,
                    canStop = false,
                    onStop = {},
                    onAttach = if (writtenAnswer.value) null else ({}),
                    canAttach = online.value,
                    modelLabel = "gpt-6-astra",
                    canChooseModel = online.value,
                    onChooseModel = { modelClicks += 1 },
                )
            }
        }

        compose
            .onNodeWithTag("composer-model")
            .assertIsDisplayed()
            .assertIsNotEnabled()
            .assertTextEquals("gpt-6-astra")
        compose.onNodeWithTag("attach").assertIsDisplayed().assertIsNotEnabled()
        compose.onNodeWithTag("composer-model").performClick()
        assertEquals(0, modelClicks)

        compose.runOnIdle { online.value = true }
        compose.onNodeWithTag("composer-model").assertIsEnabled().performClick()
        assertEquals(1, modelClicks)

        compose.runOnIdle { writtenAnswer.value = true }
        compose.onNodeWithTag("composer-model").assertDoesNotExist()
        compose.onNodeWithTag("attach").assertDoesNotExist()
    }

    @Test
    @Config(qualifiers = "w320dp-h640dp")
    fun longModelNameEllipsizesWithoutCrowdingStopOrSend() {
        val longLabel =
            "extremely-long-enterprise-model-identifier-for-truncation-check-2026-12 · xhigh · 1M"
        compose.setContent {
            RiverPilotTheme(dark = true) {
                Box(Modifier.width(320.dp)) {
                    ConversationComposer(
                        text = "Ready",
                        onChange = {},
                        writtenAnswer = false,
                        editable = true,
                        canSend = true,
                        onSend = {},
                        stop = ActionFeedback.Pending,
                        canStop = true,
                        onStop = {},
                        onAttach = {},
                        canAttach = true,
                        modelLabel = longLabel,
                        canChooseModel = true,
                        onChooseModel = {},
                    )
                }
            }
        }

        val attach = compose.onNodeWithTag("attach").assertIsDisplayed().getBoundsInRoot()
        val model = compose.onNodeWithTag("composer-model").assertIsDisplayed().getBoundsInRoot()
        val stop =
            compose.onNodeWithTag("stop").assertIsDisplayed().assertIsNotEnabled().getBoundsInRoot()
        val send =
            compose.onNodeWithTag("send").assertIsDisplayed().assertIsEnabled().getBoundsInRoot()

        assertTrue("Model pill starts after attach", model.left >= attach.right - 1.dp)
        assertTrue("Model pill never overlaps Stop", model.right <= stop.left + 1.dp)
        assertTrue("Stop never overlaps Send", stop.right <= send.left + 1.dp)
        assertTrue("Send stays inside the narrow viewport", send.right <= 320.dp)
        assertAccessibleTarget("attach")
        assertAccessibleTarget("composer-model")
        assertAccessibleTarget("stop")
        assertAccessibleTarget("send")

        val layouts = mutableListOf<TextLayoutResult>()
        compose.onNodeWithText(longLabel, useUnmergedTree = true).performSemanticsAction(
            SemanticsActions.GetTextLayoutResult
        ) {
            it(layouts)
        }
        val layout = layouts.single()
        assertEquals("Model label stays on one line", 1, layout.lineCount)
        assertTrue("Long model label ellipsizes cleanly", layout.isLineEllipsized(0))
    }

    @Test
    fun constrainedHeightFallsBackToCompactLayoutWithoutClippingControls() {
        compose.setContent {
            RiverPilotTheme(dark = true) {
                Box(Modifier.width(360.dp).height(80.dp)) {
                    ConversationComposer(
                        text = "Draft",
                        onChange = {},
                        writtenAnswer = false,
                        editable = true,
                        canSend = true,
                        onSend = {},
                        stop = ActionFeedback.Ready,
                        canStop = true,
                        onStop = {},
                        onAttach = {},
                        canAttach = true,
                        modelLabel = "claude-opus-5",
                        canChooseModel = true,
                        onChooseModel = {},
                        keepExpanded = true,
                    )
                }
            }
        }

        compose.onNodeWithTag("composer-model").assertDoesNotExist()
        val composer = compose.onNodeWithTag("composer").assertIsDisplayed().getBoundsInRoot()
        val attach = compose.onNodeWithTag("attach").assertIsDisplayed().getBoundsInRoot()
        val stop = compose.onNodeWithTag("stop").assertIsDisplayed().getBoundsInRoot()
        val send = compose.onNodeWithTag("send").assertIsDisplayed().getBoundsInRoot()

        for ((name, bounds) in
            listOf("composer" to composer, "attach" to attach, "stop" to stop, "send" to send)) {
            assertTrue("$name top was ${bounds.top}", bounds.top >= 0.dp)
            assertTrue("$name bottom was ${bounds.bottom}", bounds.bottom <= 80.dp)
        }
        assertTrue(
            "Text stays beside attach in compact fallback",
            composer.left >= attach.right - 1.dp,
        )
        assertTrue(
            "Text stays clear of Stop in compact fallback",
            composer.right <= stop.left + 1.dp,
        )
        assertTrue("Stop stays clear of Send in compact fallback", stop.right <= send.left + 1.dp)
    }

    @Test
    fun shortViewportAnimatesSmoothlyThroughIntermediateFramesOnExpandAndCollapse() {
        val keepExpanded = mutableStateOf(false)
        compose.mainClock.autoAdvance = false
        compose.setContent {
            RiverPilotTheme(dark = true) {
                Box(Modifier.width(360.dp).height(180.dp)) {
                    ConversationComposer(
                        text = "",
                        onChange = {},
                        writtenAnswer = false,
                        editable = true,
                        canSend = false,
                        onSend = {},
                        stop = null,
                        canStop = false,
                        onStop = {},
                        onAttach = {},
                        canAttach = true,
                        modelLabel = "claude-opus-5",
                        canChooseModel = true,
                        onChooseModel = {},
                        keepExpanded = keepExpanded.value,
                    )
                }
            }
        }
        compose.mainClock.advanceTimeByFrame()
        val collapsedTop = compose.onNodeWithTag("attach").getBoundsInRoot().top.value

        keepExpanded.value = true
        val expandSamples = mutableListOf<Float>()
        repeat(15) {
            compose.mainClock.advanceTimeBy(32L)
            expandSamples.add(compose.onNodeWithTag("attach").getBoundsInRoot().top.value)
        }
        val expandedTop = expandSamples.last()
        assertTrue(
            "Attach moves down on expand ($collapsedTop -> $expandedTop)",
            expandedTop > collapsedTop + 40f,
        )
        assertTrue(
            "Expansion animates through intermediate frames: $expandSamples",
            expandSamples.any { it > collapsedTop + 4f && it < expandedTop - 4f },
        )

        keepExpanded.value = false
        val collapseSamples = mutableListOf<Float>()
        repeat(15) {
            compose.mainClock.advanceTimeBy(32L)
            collapseSamples.add(compose.onNodeWithTag("attach").getBoundsInRoot().top.value)
        }
        val recollapsedTop = collapseSamples.last()
        assertEquals(collapsedTop, recollapsedTop, 1f)
        assertTrue(
            "Collapse animates through intermediate frames: $collapseSamples",
            collapseSamples.any { it > collapsedTop + 4f && it < expandedTop - 4f },
        )
    }
}
