package ai.river.pilot.ui

import ai.river.pilot.kit.Answer
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemRequest
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.Question
import ai.river.pilot.kit.QuestionDraft
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.TranscriptEntry
import ai.river.pilot.kit.TranscriptState
import android.app.Application
import androidx.activity.ComponentDialog
import androidx.compose.material3.Text
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.unit.Density
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowDialog

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class ReviewSheetTest {
    @get:Rule val compose = createComposeRule()

    @Test
    fun peekExpandsWithLatestMessageThenScrollsToEarlierContextBeforeOpening() {
        val transcript =
            TranscriptState(
                items =
                    List(24) {
                        Item(
                            "m$it",
                            it.toLong(),
                            "t",
                            ItemKind.Assistant,
                            "Update $it",
                            ItemState.Complete,
                        )
                    },
                loaded = true,
            )
        val navigation = mutableListOf<String>()
        compose.setContent {
            RiverPilotTheme {
                InboxPeekContent(
                    host = null,
                    key = ThreadKey("computer", "t"),
                    transcript = transcript,
                    onRetry = { error("Unexpected retry") },
                    onClose = { navigation.add("close") },
                    onOpen = { navigation.add("open") },
                )
            }
        }
        val list = compose.onNodeWithTag("peek-transcript")
        val top = list.getBoundsInRoot().top
        compose
            .onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.Expand))
            .performSemanticsAction(SemanticsActions.Expand)
        compose.waitForIdle()
        assertTrue(list.getBoundsInRoot().top < top)
        compose.onNodeWithText("Update 23").assertIsDisplayed()
        list.performScrollToIndex(23)
        compose.onNodeWithText("Update 0").assertIsDisplayed()
        assertTrue(navigation.isEmpty())
        compose.onNodeWithTag("peek-open-thread").assertIsDisplayed().performClick()
        assertEquals(listOf("close", "open"), navigation)
    }

    @Test
    fun upwardSwipesExpandWorkThenScrollItsStepsWithoutMovingTheHeader() {
        val steps =
            List(48) {
                Item("s$it", it.toLong(), "t", ItemKind.Reasoning, "Step $it", ItemState.Complete)
            }
        val rows = steps.map { WorkRow.Step(it) }
        val entry = TranscriptEntry.Work(steps.first().id, steps.map { it.id }, running = false)
        var anchor: String? = null
        compose.setContent {
            RiverPilotTheme {
                WorkSheetContent(
                    steps,
                    rows,
                    entry,
                    running = false,
                    onDismiss = { error("Unexpected dismissal") },
                    retry = { error("Unexpected retry") },
                    savedAnchor = null,
                    onAnchor = { anchor = it },
                ) {
                    Text(it.text)
                }
            }
        }
        val list = compose.onNodeWithTag("work-details")
        val top = list.getBoundsInRoot().top
        list.performTouchInput { swipeUp() }
        compose.waitForIdle()
        val expanded = list.getBoundsInRoot().top
        assertTrue(expanded < top)
        val before = anchor
        list.performTouchInput { swipeUp() }
        compose.waitForIdle()
        assertEquals(expanded, list.getBoundsInRoot().top)
        assertTrue(anchor != null && anchor != before)
        compose.onNodeWithContentDescription("Close work details").assertIsDisplayed()
    }

    @Test
    @Config(qualifiers = "w320dp-h420dp")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun largeQuestionScrollsThroughAnswersAndLocksWhileSubmitting() {
        val question =
            Question("q", "Which options? ".repeat(16), listOf("First", "Second"), multiple = true)
        val item =
            Item(
                id = "item",
                threadId = "t",
                kind = ItemKind.Question,
                text = "",
                state = ItemState.Pending,
                request = ItemRequest("request", true, listOf(question)),
            )
        val draft = mutableStateOf(QuestionDraft())
        var submissions = 0
        compose.setContent {
            CompositionLocalProvider(
                LocalDensity provides Density(LocalDensity.current.density, 2f)
            ) {
                RiverPilotTheme {
                    QuestionContent(
                        item,
                        draft.value,
                        online = true,
                        allowSkip = true,
                        placement = QuestionPlacement.Docked,
                        dictatingAnswer = false,
                        onChange = { id, change ->
                            val answer = change(draft.value.answers[id] ?: Answer())
                            draft.value = draft.value.copy(answers = mapOf(id to answer))
                        },
                        onAnswer = {
                            submissions++
                            draft.value = draft.value.copy(sending = true)
                        },
                        onDismiss = { error("Unexpected dismissal") },
                        onExplain = { _, _ -> error("Unexpected explanation") },
                        explanation = {},
                        history = {},
                        initiallyReading = true,
                    )
                }
            }
        }
        fun inSheet(tag: String) =
            compose.onNode(hasTestTag(tag) and hasAnyAncestor(hasTestTag("expanded-question")))
        inSheet("option-First").performScrollTo().assertIsDisplayed().performClick().assertIsOn()
        inSheet("option-Second").performScrollTo().assertIsDisplayed().performClick().assertIsOn()
        inSheet("answer-text-q").performScrollTo().assertIsDisplayed().performTextInput("Details")
        val answer = inSheet("answer")
        answer.performScrollTo().assertIsDisplayed().performClick().assertIsNotEnabled()
        val close = compose.onNodeWithTag("close-question-sheet")
        close.assertIsNotEnabled()
        compose.runOnIdle {
            (ShadowDialog.getLatestDialog() as ComponentDialog)
                .onBackPressedDispatcher
                .onBackPressed()
        }
        compose.onNodeWithTag("expanded-question").assertIsDisplayed()
        assertEquals(1, submissions)
        compose.runOnIdle { draft.value = draft.value.copy(sending = false, error = "failed") }
        inSheet("answer-text-q").performScrollTo().assertTextContains("Details")
        close.assertIsEnabled().performClick()
        compose.onNodeWithTag("expanded-question").assertDoesNotExist()
        compose.onNodeWithTag("option-First").assertIsOn()
        compose.onNodeWithTag("option-Second").assertIsOn()
    }
}
