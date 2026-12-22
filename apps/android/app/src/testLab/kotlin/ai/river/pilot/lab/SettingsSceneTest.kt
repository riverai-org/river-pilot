package ai.river.pilot.lab

import androidx.activity.compose.setContent
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "en-rUS-w402dp-h874dp-notnight-xhdpi")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class SettingsSceneTest {
    @get:Rule val compose = createAndroidComposeRule<LabActivity>()

    @Test
    fun pairedAndLinkedComputersOpenDistinctDetails() {
        compose.runOnUiThread {
            compose.activity.setContent {
                SceneHost(SceneCatalog.byId.getValue("computers"), Display())
            }
        }
        compose.onNodeWithText("Usage").assertDoesNotExist()
        compose.onNodeWithTag("settings-computer-studio").performClick()
        compose.onNodeWithText("Credits remaining").assertIsDisplayed()
        compose.onNodeWithText("GitHub").performClick()
        compose.onNodeWithText("Path: /bin/gh").assertIsDisplayed()
        compose.onNodeWithTag("forget-computer-studio").performScrollTo().performClick()
        compose.onNodeWithText("Keep").performClick()
        compose.onNodeWithTag("settings-back").performClick()
        compose.onNodeWithTag("settings-computer-mini").performClick()
        compose.onNodeWithText("Usage").assertDoesNotExist()
        compose.onNodeWithText("GitHub").assertDoesNotExist()
        compose.onNodeWithText("Forget computer…").assertDoesNotExist()
        compose.onNodeWithTag("connect-directly-mini").assertIsDisplayed()
    }
}
