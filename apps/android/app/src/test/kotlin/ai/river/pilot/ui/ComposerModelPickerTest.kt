package ai.river.pilot.ui

import ai.river.pilot.PaletteChoice
import ai.river.pilot.kit.ActionFeedback
import android.app.Application
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.width
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertContentDescriptionEquals
import androidx.compose.ui.test.assertHasClickAction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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
        fun label(model: String, effort: String?, window: Long?) =
            composerModelLabel(model, effort, window, "Model").full
        assertEquals("Model", label("", null, null))
        assertEquals("Model", label("   ", "", 0L))
        assertEquals("gpt-6-astra", label("gpt-6-astra", "", null))
        assertEquals("gpt-6-astra · medium", label("openai/gpt-6-astra", "medium", null))
        assertEquals(
            "claude-opus-5 · xhigh · 1M",
            label("anthropic/claude-opus-5", "xhigh", 1_000_000L),
        )
        assertEquals("Model · high · 200K", label("", "high", 200_000L))
        assertEquals("provider/", label("provider/", null, -100L))
    }

    @Test
    fun emptyComposerKeepsBothRowsAndModelSelectorAcrossFocusChanges() {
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
                        attacher = Attacher { attachClicks += 1 },
                        canAttach = true,
                        modelLabel = ComposerModelLabel("claude-opus-5", "xhigh"),
                        canChooseModel = true,
                        onChooseModel = { modelClicks += 1 },
                    )
                }
            }
        }

        val idle = compose.onNodeWithTag("composer").assertIsDisplayed().getBoundsInRoot()
        val selector = compose.onNodeWithTag("composer-model").assertIsDisplayed().getBoundsInRoot()
        assertTrue(idle.bottom <= selector.top)
        assertTrue(idle.bottom <= compose.onNodeWithTag("send").getBoundsInRoot().top)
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
        compose.onNodeWithTag("attach-photos").assertIsDisplayed()
        compose.onNodeWithTag("attach-files").assertIsDisplayed()
        assertEquals(0, attachClicks)
        compose.onNodeWithTag("attach-photos").performClick()
        compose.onNodeWithTag("attach-files").assertDoesNotExist()
        compose.onNodeWithTag("composer-model").performClick()
        assertEquals(1, attachClicks)
        assertEquals(1, modelClicks)

        assertEquals(selector, model)
        compose.onNodeWithTag("clear-focus").performClick()
        compose.waitForIdle()
        assertEquals(idle, compose.onNodeWithTag("composer").getBoundsInRoot())
        assertEquals(selector, compose.onNodeWithTag("composer-model").getBoundsInRoot())
    }

    @Test
    fun twoRowComposerPlacesTextAboveControlsAndOpensModelPicker() {
        var modelClicks = 0
        var attachClicks = 0
        var stopClicks = 0
        var sendClicks = 0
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
                    attacher = Attacher { attachClicks += 1 },
                    canAttach = true,
                    modelLabel = ComposerModelLabel("claude-opus-5", "xhigh"),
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
        compose.onNodeWithTag("attach-files").performClick()
        compose.onNodeWithTag("composer-model").performClick()
        compose.onNodeWithTag("stop").performClick()
        compose.onNodeWithTag("send").performClick()
        assertEquals(1, attachClicks)
        assertEquals(1, modelClicks)
        assertEquals(1, stopClicks)
        assertEquals(1, sendClicks)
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
                    attacher = if (writtenAnswer.value) null else Attacher {},
                    canAttach = online.value,
                    modelLabel = ComposerModelLabel("gpt-6-astra"),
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
            ComposerModelLabel(
                "extremely-long-enterprise-model-identifier-for-truncation-check-2026-12",
                "medium",
                "1M",
            )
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
                        attacher = Attacher {},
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
        compose.onNodeWithTag("composer-model").assertTextEquals(longLabel.full)
        val effort = mutableListOf<TextLayoutResult>()
        compose
            .onNodeWithText("medium", useUnmergedTree = true)
            .assertIsDisplayed()
            .performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(effort) }
        val result = effort.single()
        assertEquals(1, result.lineCount)
        assertFalse("Effort must not ellipsize", result.isLineEllipsized(0))
        assertEquals("medium".length, result.getLineEnd(0, visibleEnd = true))
        assertTrue(result.getLineRight(0) <= result.size.width)
        compose.onNodeWithText(longLabel.model, useUnmergedTree = true).performSemanticsAction(
            SemanticsActions.GetTextLayoutResult
        ) {
            it(layouts)
        }
        val layout = layouts.single()
        assertEquals("Model label stays on one line", 1, layout.lineCount)
        assertTrue("Long model label ellipsizes cleanly", layout.isLineEllipsized(0))
    }

    @Test
    fun composerContrastHoldsAcrossLightAndDarkPalettes() {
        fun contrast(ink: Color, ground: Color): Float {
            val a = ink.luminance()
            val b = ground.luminance()
            return (maxOf(a, b) + .05f) / (minOf(a, b) + .05f)
        }
        compose.setContent {
            for (palette in PaletteChoice.entries) {
                for (dark in listOf(false, true)) {
                    RiverPilotTheme(dark = dark, palette = palette) {
                        val scheme = MaterialTheme.colorScheme
                        val card = ConversationColors.card
                        val control = ConversationColors.control
                        val mode = "$palette dark=$dark"
                        assertTrue("$mode message", contrast(scheme.onSurface, card) >= 4.5f)
                        assertTrue("$mode hint", contrast(scheme.onSurfaceVariant, card) >= 4.5f)
                        assertTrue(
                            "$mode effort",
                            contrast(scheme.onSurfaceVariant, control) >= 4.5f,
                        )
                        assertTrue("$mode outline", contrast(RiverPilotPalette.subtle, card) >= 3f)
                        assertTrue("$mode stop", contrast(RiverPilotPalette.error, control) >= 3f)
                        assertTrue(
                            "$mode send",
                            contrast(scheme.onPrimary, ConversationColors.send) >= 3f,
                        )
                    }
                }
            }
        }
        compose.waitForIdle()
    }

    @Test
    fun steeringHintFitsOneLineAndStillAnnouncesTheQueueGesture() {
        val width = mutableStateOf(320.dp)
        compose.setContent {
            RiverPilotTheme {
                Box(Modifier.width(width.value).height(80.dp)) {
                    ConversationComposer(
                        text = "",
                        onChange = {},
                        writtenAnswer = false,
                        editable = true,
                        canSend = false,
                        onSend = {},
                        stop = ActionFeedback.Ready,
                        canStop = true,
                        onStop = {},
                        attacher = Attacher {},
                        onQueueAfterTurn = {},
                    )
                }
            }
        }
        val full = "Steer or hold Send to queue…"
        val field = compose.onNodeWithTag("composer").assertContentDescriptionEquals(full)
        compose.onNodeWithText("Steer…", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithTag("stop").assertContentDescriptionEquals("Stop")
        compose.onNodeWithTag("send").assertContentDescriptionEquals("Send")
        val bounds = field.getBoundsInRoot()
        assertTrue(bounds.bottom - bounds.top <= RiverPilotMetrics.touchTarget + 1.dp)
        compose.runOnIdle { width.value = 400.dp }
        compose.onNodeWithText(full, useUnmergedTree = true).assertIsDisplayed()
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
                        attacher = Attacher {},
                        canAttach = true,
                        modelLabel = ComposerModelLabel("claude-opus-5"),
                        canChooseModel = true,
                        onChooseModel = {},
                        modelPickerOpen = true,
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
    fun shortViewportRecoversBothRowsWithoutTyping() {
        val height = mutableStateOf(180.dp)
        val selections = mutableListOf<AttachmentSource>()
        compose.setContent {
            RiverPilotTheme(dark = true) {
                Box(Modifier.width(360.dp).height(height.value)) {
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
                        attacher = Attacher { selections.add(it) },
                        canAttach = true,
                        modelLabel = ComposerModelLabel("claude-opus-5"),
                        canChooseModel = true,
                        onChooseModel = {},
                    )
                }
            }
        }
        val selector = compose.onNodeWithTag("composer-model")
        val initial = selector.assertIsDisplayed().getBoundsInRoot()
        compose.runOnIdle { height.value = 80.dp }
        selector.assertDoesNotExist()
        val field = compose.onNodeWithTag("composer").getBoundsInRoot()
        assertTrue(field.left >= compose.onNodeWithTag("attach").getBoundsInRoot().right)
        assertTrue(field.right <= compose.onNodeWithTag("send").getBoundsInRoot().left)
        compose.onNodeWithTag("attach").performClick()
        compose.onNodeWithTag("attach-photos").assertIsDisplayed()
        compose.onNodeWithTag("attach-files").assertIsDisplayed().performClick()
        compose.runOnIdle { height.value = 180.dp }
        assertEquals(initial, selector.assertIsDisplayed().getBoundsInRoot())
        compose.onNodeWithTag("attach").performClick()
        compose.onNodeWithTag("attach-photos").performClick()
        assertEquals(listOf(AttachmentSource.Files, AttachmentSource.Photos), selections)
    }
}
