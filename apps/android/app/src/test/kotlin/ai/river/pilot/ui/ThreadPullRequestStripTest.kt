package ai.river.pilot.ui

import ai.river.pilot.kit.DashboardPR
import android.app.Application
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertContentDescriptionContains
import androidx.compose.ui.test.assertHasNoClickAction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotDisplayed
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class ThreadPullRequestStripTest {
    @get:Rule val compose = createComposeRule()

    @Test
    fun narrowStripShowsWholeBadgesAndStillAnnouncesEveryStatus() {
        val pr =
            DashboardPR(
                id = "pr",
                threadId = "t",
                threadTitle = "Build",
                title = "File picker",
                number = 147,
                url = "https://github.com/example/mobile/pull/147",
                state = "open",
                isDraft = true,
                checks = "passed",
                reviewDecision = "APPROVED",
                mergeQueue = "queued",
                autoMerge = false,
            )
        val width = mutableStateOf(400.dp)
        val linked = mutableStateOf(true)
        var opens = 0
        compose.setContent {
            RiverPilotTheme {
                Box(Modifier.width(width.value)) {
                    ThreadPullRequestStrip(pr, open = if (linked.value) ({ opens++ }) else null)
                }
            }
        }
        val strip = compose.onNodeWithTag("thread-pr")
        compose.onNodeWithText("Draft", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithText("Checks passed", useUnmergedTree = true).assertIsDisplayed()
        compose.runOnIdle { width.value = 215.dp }
        compose.onNodeWithText("Draft", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithText("Checks passed", useUnmergedTree = true).assertIsNotDisplayed()
        for (word in
            listOf("#147", "File picker", "Draft", "Checks passed", "Approved", "In merge queue")) {
            strip.assertContentDescriptionContains(word, substring = true)
        }
        strip.performClick()
        assertEquals(1, opens)
        compose.runOnIdle { linked.value = false }
        strip.assertHasNoClickAction()
    }
}
