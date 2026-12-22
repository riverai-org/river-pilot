package ai.river.pilot.lab

import androidx.activity.compose.setContent
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.input.InputModeManager
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.ui.test.assertContentDescriptionContains
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performKeyInput
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.pressKey
import androidx.compose.ui.test.requestFocus
import androidx.compose.ui.unit.dp
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "en-rUS-w402dp-h874dp-notnight-xhdpi")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class DashboardSceneTest {
    @get:Rule val compose = createAndroidComposeRule<LabActivity>()
    private var reset by mutableIntStateOf(0)

    private fun show(id: String) {
        compose.runOnUiThread {
            compose.activity.setContent {
                SceneHost(SceneCatalog.byId.getValue(id), Display(), reset)
            }
        }
    }

    private fun tag(name: String) = compose.onNodeWithTag(name, useUnmergedTree = true)

    @Test
    @Config(qualifiers = "en-rUS-w320dp-h640dp-notnight-xhdpi")
    fun backCollapsesSearchAndReopeningRestoresTheQuery() {
        show("search-recent")
        tag("search-field").assertDoesNotExist()
        val button = tag("search-open").fetchSemanticsNode().boundsInRoot
        val settings = tag("settings").assertIsDisplayed().fetchSemanticsNode().boundsInRoot
        tag("search-open").performClick()
        tag("settings").assertDoesNotExist()
        val field = tag("search-field").assertIsFocused().fetchSemanticsNode().boundsInRoot
        assertEquals(button.center.y, field.center.y, 1f)
        assertEquals(button.right, field.right, 1f)
        assertEquals(settings.left, field.left, 1f)
        tag("search-field").performTextReplacement("loss")
        tag("search-results").assertIsDisplayed()
        compose.runOnUiThread { compose.activity.onBackPressedDispatcher.onBackPressed() }
        tag("search-field").assertDoesNotExist()
        tag("search-results").assertDoesNotExist()
        tag("search-open").performClick()
        tag("search-field").assertIsFocused().assertTextContains("loss")
    }

    @Test
    fun closeShrinksTheCapsuleTowardTheSearchButtonBeforeShowingThePicker() {
        show("search-recent")
        val origin = tag("search-open").fetchSemanticsNode().boundsInRoot
        val glyph = tag("search-glyph").fetchSemanticsNode()
        assertEquals(origin.center, glyph.boundsInRoot.center)
        tag("search-open").performClick()
        val field = tag("search-field").assertIsFocused().fetchSemanticsNode().boundsInRoot
        assertEquals(glyph.id, tag("search-glyph").fetchSemanticsNode().id)
        compose.mainClock.autoAdvance = false
        tag("search-close").performClick()
        compose.mainClock.advanceTimeBy(96)
        tag("search-field").assertDoesNotExist()
        tag("settings").assertDoesNotExist()
        val shrinking = tag("search-capsule").fetchSemanticsNode().boundsInRoot
        val moving = tag("search-glyph").fetchSemanticsNode()
        assertEquals(glyph.id, moving.id)
        assertEquals(shrinking.left, moving.boundsInRoot.left, 1f)
        assertTrue(shrinking.width < field.width && shrinking.width > origin.width)
        assertEquals(origin.right, shrinking.right, 1f)
        compose.mainClock.advanceTimeBy(200)
        compose.mainClock.autoAdvance = true
        tag("search-capsule").assertDoesNotExist()
        tag("settings").assertIsDisplayed()
        assertEquals(origin, tag("search-open").fetchSemanticsNode().boundsInRoot)
    }

    @Test
    fun failedRefreshOffersRetryInsteadOfAnEmptyPullRequestList() {
        show("pr-error")
        tag("prs-error").assertIsDisplayed()
        tag("prs-empty").assertDoesNotExist()
        compose.onNodeWithText("Retry").performClick()
        tag("prs-error").assertDoesNotExist()
        tag(SceneCatalog.byId.getValue("prs").readyTag).assertIsDisplayed()
    }

    @Test
    fun searchRetainsQueryOnReturnFromTheOwnerBlockedPlan() {
        show("search-empty")
        tag("search-empty").assertIsDisplayed()
        tag("search-field").performTextReplacement("restart")
        tag("search-document-plan-restart").performScrollTo().performClick()
        tag("plan-build").assertIsNotEnabled()
        tag("doc-back").performClick()
        tag("search-document-plan-restart").assertIsDisplayed()
        compose.runOnIdle { reset++ }
        tag("search-empty").assertIsDisplayed()
    }

    @Test
    fun documentCardsStackWithTheirPreviewsAndActionsInsideTheCard() {
        var font by mutableIntStateOf(100)
        compose.runOnUiThread {
            compose.activity.setContent {
                SceneHost(SceneCatalog.byId.getValue("docs"), Display(font = font))
            }
        }
        fun bounds(id: String) = tag(id).fetchSemanticsNode().boundsInRoot
        val plan = bounds("plan-plan-restart")
        val other = bounds("plan-plan-report")
        val preview = bounds("preview-plan-restart")
        assertTrue(plan.bottom < other.top && plan.left == other.left && plan.right == other.right)
        assertTrue(plan.left < preview.left && preview.right < plan.right)
        assertTrue(plan.top < preview.top && preview.bottom < plan.bottom)
        compose
            .onNodeWithText("Restart from a good checkpoint", useUnmergedTree = true)
            .assertIsDisplayed()
        tag("docs-briefs").performClick()
        val brief = bounds("brief-brief-restart")
        assertTrue(brief.bottom < bounds("brief-brief-report").top)
        assertTrue(brief.contains(bounds("brief-actions-studio|brief-restart").center))
        compose.runOnIdle { font = 200 }
        val enlarged = bounds("brief-brief-restart")
        assertTrue(enlarged.height > brief.height)
        assertTrue(enlarged.contains(bounds("brief-actions-studio|brief-restart").center))
    }

    @Test
    fun cachedBriefSummaryIsReadableBeforeTheFullPreviewArrives() {
        show("briefs-loading")
        val summary = "Two checkpoints are safe. One costs 40 minutes, the other 7 hours."
        compose.onNodeWithText(summary, useUnmergedTree = true).assertIsDisplayed()
        tag("brief-brief-restart").assertContentDescriptionContains(summary, substring = true)
    }

    @Test
    fun archiveChangesTheGridAndReaderCanSwitchFormats() {
        show("brief-menu")
        tag("brief-toggle-archive").performClick()
        tag("brief-brief-restart").assertDoesNotExist()
        tag("brief-filter-Archived").performClick()
        tag("brief-brief-restart").performClick()
        tag("brief-rich").assertIsDisplayed()
        compose.onNodeWithText("Markdown").performClick()
        tag("brief-text").assertIsDisplayed()
        tag("brief-rich").assertDoesNotExist()
        tag("doc-back").performClick()
        tag("brief-filter-Archived").assertIsSelected()
    }

    @Test
    fun startingBuildChangesOnlyTheCurrentSession() {
        show("build-confirm")
        tag("plan-build-confirm").performClick()
        tag("plan-build-caption").assertIsDisplayed()
        tag("plan-build").assertDoesNotExist()
        compose.runOnIdle { reset++ }
        tag("plan-build-cancel").performClick()
        tag("plan-build").assertIsEnabled()
    }

    @Test
    fun cancellingTheMergeSheetPreservesTheReaderAndUnderlyingList() {
        show("merge-commit")
        tag("pr-method-merge").assertIsSelected()
        tag("pr-merge-cancel").performClick()
        tag("pr-merge-result").assertDoesNotExist()
        tag("pr-merge").assertIsEnabled().performClick()
        tag("pr-method-squash").assertIsSelected()
        tag("pr-merge-cancel").performClick()
        tag("pr-detail-done").performClick()
        tag(dashboardReady("prs")).assertIsDisplayed()
    }

    @Test
    fun mergeChoiceAndOutcomeResetTogether() {
        show("merge-rebase")
        tag("pr-method-rebase").assertIsSelected()
        tag("pr-method-merge").performScrollTo().performClick()
        tag("pr-method-merge").assertIsSelected()
        tag("pr-merge-confirm").performClick()
        tag("pr-merge-result").assertIsDisplayed()
        tag("pr-detail-done").performClick()
        tag(dashboardReady("prs")).assertDoesNotExist()
        compose.runOnIdle { reset++ }
        tag("pr-method-rebase").assertIsSelected()
    }

    @Test
    fun keyboardPagingKeepsTheNextButtonFocused() {
        lateinit var mode: InputModeManager
        compose.runOnUiThread {
            compose.activity.setContent {
                mode = LocalInputModeManager.current
                SceneHost(SceneCatalog.byId.getValue("brief-markdown"), Display(), reset)
            }
        }
        compose.runOnIdle { mode.requestInputMode(InputMode.Keyboard) }
        val next = tag("brief-next").requestFocus().assertIsFocused()
        next.performKeyInput { pressKey(Key.Enter) }
        compose.onNodeWithText("2 of 3").assertIsDisplayed()
        next.assertIsFocused().performKeyInput { pressKey(Key.Enter) }
        compose.onNodeWithText("3 of 3").assertIsDisplayed()
    }

    @Test
    @Config(qualifiers = "en-rUS-w320dp-h420dp-notnight-xhdpi")
    fun briefAnswerStaysReachableAboveTheKeyboardAtDoubleSize() {
        compose.runOnUiThread {
            compose.activity.setContent {
                SceneHost(SceneCatalog.byId.getValue("brief-markdown"), Display(font = 200), reset)
            }
        }
        val answer = tag("answer-text-checkpoint").performScrollTo().performClick()
        compose.runOnUiThread {
            val view = compose.activity.window.decorView
            val height = (view.resources.displayMetrics.density * 220).toInt()
            ViewCompat.dispatchApplyWindowInsets(
                view,
                WindowInsetsCompat.Builder()
                    .setInsets(WindowInsetsCompat.Type.ime(), Insets.of(0, 0, 0, height))
                    .build(),
            )
        }
        answer.performScrollTo().assertIsDisplayed().performTextInput("Check the last step")
        answer.assertTextContains("Check the last step")
        val bounds = answer.getBoundsInRoot()
        assertTrue("$bounds", bounds.bottom <= 200.dp && bounds.bottom > bounds.top)
    }

    @Test
    fun pagingToAFailedCheckAndBackKeepsTheSelectedPullRequest() {
        show("pr-detail")
        tag("pr-next").performClick()
        tag("pr-next").performClick()
        compose.onNodeWithText("3 of 3").assertIsDisplayed()
        tag("pr-check-0").performClick()
        tag("pr-next").assertDoesNotExist()
        tag("pr-log-search").assertIsDisplayed()
        tag("pr-detail-done").performClick()
        compose.onNodeWithText("3 of 3").assertIsDisplayed()
        tag("pr-previous").performClick()
        compose.onNodeWithText("2 of 3").assertIsDisplayed()
    }

    @Test
    fun logStartsAtTheSecondMatchingLineAndRespondsToEdits() {
        show("check-search")
        tag("pr-log-match").assertTextEquals("2 of 2")
        tag("pr-log-search").performTextReplacement("unmatched")
        tag("pr-log-no-match").assertIsDisplayed()
        tag("pr-detail-done").performClick()
        tag("pr-check-0").assertIsEnabled()
    }
}
