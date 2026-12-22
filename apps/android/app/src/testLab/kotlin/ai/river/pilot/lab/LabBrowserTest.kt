package ai.river.pilot.lab

import ai.river.pilot.PaletteChoice
import android.app.Application
import android.content.Intent
import androidx.activity.compose.setContent
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotSelected
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTextInput
import androidx.test.core.app.ActivityScenario
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "en-rUS-w402dp-h874dp-xhdpi")
class LabBrowserTest {
    @get:Rule val compose = createAndroidComposeRule<LabActivity>()

    private fun tag(name: String) = compose.onNodeWithTag(name)

    @Test
    fun sakuraSceneUsesItsDefaultUntilTheReviewerChangesPalette() {
        val scene = SceneCatalog.byId.getValue("sakura")
        var display by mutableStateOf(Display(palette = scene.initialPalette))
        compose.runOnUiThread { compose.activity.setContent { SceneHost(scene, display) } }
        tag("palette-Sakura").assertIsSelected()
        compose.runOnIdle { display = display.copy(palette = PaletteChoice.Default) }
        tag("palette-picker").performScrollToNode(hasTestTag("palette-Default"))
        tag("palette-Default").assertIsSelected()
        tag("palette-picker").performScrollToNode(hasTestTag("palette-Sakura"))
        tag("palette-Sakura").assertIsNotSelected()
    }

    @Test
    fun optionSurvivesAppearanceAndFullScreenButNotReset() {
        tag("lab-search").performTextInput("question")
        tag("open-question").performClick()
        val option = tag("option-Step 48,000")
        option.assertIsNotSelected().performClick()
        option.assertIsSelected()
        tag("lab-controls").performClick()
        compose.onNodeWithText("Dark").performClick()
        compose.onNodeWithText("150%").performClick()
        tag("lab-full").performClick()
        tag("lab-controls").assertDoesNotExist()
        option.assertIsSelected()
        compose.runOnUiThread { compose.activity.onBackPressedDispatcher.onBackPressed() }
        tag("lab-reset").performClick()
        option.assertIsNotSelected()
        compose.onNodeWithContentDescription("Scene catalog").performClick()
        tag("lab-search").assertTextContains("question")
    }

    @Test
    fun directLaunchIsUnpairedAndValidatesDisplayOptions() {
        val activity = compose.activity
        assertEquals(Application::class.java, activity.application.javaClass)
        assertEquals("ai.river.pilot.lab", activity.packageName)
        val intent =
            Intent(activity, LabActivity::class.java)
                .putExtra("scene", "offline-chat")
                .putExtra("mode", "Dark")
                .putExtra("font", -50)
                .putExtra("viewport", "unknown")
        assertEquals(Display(mode = Mode.Dark), Display.from(intent))
        ActivityScenario.launch<LabActivity>(intent).use {
            tag(SceneCatalog.byId.getValue("offline-chat").readyTag).assertIsDisplayed()
        }
        tag("lab-search").assertIsDisplayed()
    }

    @Test
    fun changingScenesDropsUnsentTextAndClosesTransientWindows() {
        var scene by mutableStateOf("chat")
        compose.runOnUiThread {
            compose.activity.setContent { SceneHost(SceneCatalog.byId.getValue(scene), Display()) }
        }
        tag("composer").performTextInput("unsent sample")
        compose.runOnIdle { scene = "merge-dialog" }
        val dialog = tag(SceneCatalog.byId.getValue("merge-dialog").readyTag)
        dialog.assertIsDisplayed()
        compose.runOnIdle { scene = "chat" }
        dialog.assertDoesNotExist()
        tag("composer").assertTextContains("")
    }

    @Test
    fun previewEntryPointMountsOnlyTheSelectedState() {
        var scene by mutableStateOf("threads")
        compose.runOnUiThread { compose.activity.setContent { PreviewScene(scene) } }
        for (id in listOf("threads", "chat", "question-choice", "offline-chat", "thread-row")) {
            compose.runOnIdle { scene = id }
            tag(SceneCatalog.byId.getValue(id).readyTag).assertIsDisplayed()
            tag("lab-controls").assertDoesNotExist()
        }
    }

    @Test
    fun productionPanesSplitAt840AndLargeTypeReflowsStackedPlans() {
        var display by mutableStateOf(Display(viewport = Viewport.BelowSplit))
        var id by mutableStateOf("chat")
        compose.runOnUiThread {
            compose.activity.setContent { SceneHost(SceneCatalog.byId.getValue(id), display) }
        }
        tag("split-divider").assertDoesNotExist()
        compose.runOnIdle { display = display.copy(viewport = Viewport.Split) }
        tag("split-divider").assertIsDisplayed()
        compose.runOnIdle {
            id = "docs"
            display = Display()
        }
        val cards =
            compose.onAllNodes(
                SemanticsMatcher("Plan cards") { node ->
                    node.config.getOrElse(SemanticsProperties.TestTag) { "" }.startsWith("plan-")
                }
            )
        fun firstCard() = cards.fetchSemanticsNodes().first().boundsInRoot
        val normal = firstCard()
        compose.runOnIdle { display = display.copy(font = 150) }
        val large = firstCard()
        assertTrue(large.width == normal.width && large.height > normal.height)
        assertTrue(large.bottom < cards.fetchSemanticsNodes()[1].boundsInRoot.top)
    }
}
