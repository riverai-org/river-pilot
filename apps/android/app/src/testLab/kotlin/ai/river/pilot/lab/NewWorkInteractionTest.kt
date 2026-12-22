package ai.river.pilot.lab

import ai.river.pilot.lab.fixtures.reviewNotes
import androidx.activity.compose.setContent
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTextInput
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "en-rUS-w402dp-h874dp-xhdpi")
class NewWorkInteractionTest {
    @get:Rule val compose = createAndroidComposeRule<LabActivity>()

    private val scene = mutableStateOf("inbox")

    private fun start(id: String) {
        compose.runOnUiThread {
            scene.value = id
            compose.activity.setContent {
                SceneHost(SceneCatalog.byId.getValue(scene.value), Display())
            }
        }
    }

    private fun tag(name: String) = compose.onNodeWithTag(name, useUnmergedTree = true)

    @Test
    fun resolvingRequestsAdvancesReviewAndDismissalCanBeUndone() {
        start("inbox")
        tag("inbox-report-approval").performClick()
        tag("approve").performClick()
        tag("merge-need-merge").performClick()
        tag("pr-method-rebase").performClick()
        tag("pr-merge-confirm").performClick()
        tag("option-Step 48,000").performClick()
        tag("answer").performClick()
        tag("dismiss-need-budget").performClick()
        tag("inbox-empty").assertIsDisplayed()
        tag("restore-need-budget").assertDoesNotExist()
        tag("needs-dismissed").performClick()
        tag("restore-need-budget").performClick()
        tag("need-budget").performClick()
        tag("complete-need-budget").performClick()
        tag("inbox-empty").assertIsDisplayed()
    }

    @Test
    fun newMessageStagesAndRemovesEachAttachmentSourceWithoutSending() {
        start("new")
        tag("new-message-text").performTextInput("Keep this draft")
        for (source in listOf("attach-photos", "attach-files", "paste-image")) {
            tag("new-thread-attach").performClick()
            tag(source).assertIsDisplayed().performClick()
            val file = if (source == "attach-files") reviewNotes else samplePastedImage
            compose.onNodeWithContentDescription("Remove ${file.name}").performClick()
            tag("remove-attachment").assertDoesNotExist()
            tag("new-message-text").assertTextContains("Keep this draft")
        }
    }

    @Test
    fun choosingDestinationsAndModelsUpdatesOnlyTheCurrentDraft() {
        start("change-target")
        tag("confirm-computer-change").performClick()
        tag("confirm-computer-change").assertDoesNotExist()
        tag("new-thread-worktree").assertIsOff()

        compose.runOnIdle { scene.value = "browse-long" }
        compose.onNodeWithText("repo-79 · Git").performClick()
        tag("folder-path").assertTextContains("/projects/repo-79")
        tag("folder-confirm").performClick()
        compose.onNodeWithText("/projects/repo-79").assertIsDisplayed()

        compose.runOnIdle { scene.value = "new-model" }
        tag("model-sample-fast").performClick()
        tag("model-apply").performClick()
        compose.onNodeWithText("sample-fast", substring = true).assertIsDisplayed()

        compose.runOnIdle { scene.value = "offline-new" }
        tag("new-message-text").performTextInput("Check the logs.")
        tag("new-message-send").performClick()
        tag("new-message-list").performScrollToNode(hasText("Check the logs."))
        compose.onNodeWithText("Check the logs.").assertIsDisplayed()
        compose.runOnIdle { scene.value = "new" }
        compose.onNodeWithText("Check the logs.").assertDoesNotExist()
    }
}
