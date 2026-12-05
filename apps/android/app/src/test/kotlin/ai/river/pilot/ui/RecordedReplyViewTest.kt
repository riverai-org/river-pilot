package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.Item
import android.app.Application
import androidx.compose.runtime.remember
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], application = Application::class, qualifiers = "w320dp")
class RecordedReplyViewTest {
    @get:Rule val compose = createComposeRule()

    @Test
    fun historicalReplyShowsTheChoiceAndExpandsItsQuestion() {
        val prompt = "Which of the available caches can be removed after verification, keeping in mind that other people may still use this machine this week?"
        val item = RiverPilotJson.decodeFromString<Item>(
            """{"id":"answer-q","threadId":"t","kind":"user","state":"complete","answerTo":"q",
                "text":"private transport framing","message":{"type":"answer","question":"q",
                "questions":[{"id":"q","question":"$prompt","answer":{"selected":["Nightly snapshots"]}}]}}""",
        )
        compose.setContent {
            val model = remember {
                AppModel(RuntimeEnvironment.getApplication())
            }
            RiverPilotTheme { MessageView(item, "m", model.store, model.drafts, fromTitle = null, onOpenThread = {}) }
        }
        compose.onNodeWithText("Nightly snapshots", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithText(item.text, substring = true).assertDoesNotExist()
        val question = compose.onNodeWithText(prompt, useUnmergedTree = true)
        fun height() = question.getBoundsInRoot().let { it.bottom - it.top }
        val previewHeight = height()
        compose.onNodeWithText("Reply to question").performClick()
        assertTrue(height() > previewHeight)
    }
}
