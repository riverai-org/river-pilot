package ai.river.pilot.ui

import ai.river.pilot.kit.Attention
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.WarpSection
import android.app.Application
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.Density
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
class ThreadSidebarLayoutTest {
    @get:Rule val compose = createComposeRule()
    private val thread =
        RiverPilotThread(
            "review",
            "Review build",
            "",
            "",
            Placement.Active,
            0,
            lastUsedAt = "2024-03-07T12:00:00Z",
            status = ThreadStatus.Idle,
            unread = false,
        )
    private val row = ThreadRow("mac", "Studio Mac", true, thread, Attention.Idle, null)

    private fun layout(text: String): TextLayoutResult {
        val results = mutableListOf<TextLayoutResult>()
        compose.onNodeWithText(text, useUnmergedTree = true).performSemanticsAction(
            SemanticsActions.GetTextLayoutResult
        ) {
            it(results)
        }
        return results.single()
    }

    @Test
    fun quietProjectUsesTheAvailableWidthAndAWorkingCountFitsAtLargeType() {
        val title = "Android chat and startup review"
        val section =
            mutableStateOf(
                WarpSection("project", "mac", "warp", Placement.Active, title, 3, listOf(row))
            )
        val scale = mutableFloatStateOf(1f)
        compose.setContent {
            CompositionLocalProvider(
                LocalDensity provides Density(LocalDensity.current.density, scale.floatValue)
            ) {
                RiverPilotTheme {
                    Box(Modifier.width(360.dp)) {
                        ProjectHeader(section.value, canArrange = true, arrange = {})
                    }
                }
            }
        }
        val quietTitle = layout(title)
        assertEquals(1, quietTitle.lineCount)
        assertFalse(
            "The whole project name fits at the default text size",
            quietTitle.isLineEllipsized(0),
        )

        compose.runOnIdle {
            val running =
                row.copy(
                    thread = thread.copy(status = ThreadStatus.Running),
                    attention = Attention.Running,
                )
            section.value = section.value.copy(rows = listOf(running))
            scale.floatValue = 1.8f
        }
        val largeTitle = layout(title)
        assertTrue("The title wraps at the user's text size", largeTitle.lineCount > 1)
        assertFalse(
            "The wrapped project name is readable",
            largeTitle.isLineEllipsized(largeTitle.lineCount - 1),
        )
        compose.onNodeWithText("1", useUnmergedTree = true).assertIsDisplayed()
    }

    @Test
    fun timestampMovesFromTheTrailingEdgeToTheDetailAtLargeType() {
        val scale = mutableFloatStateOf(1f)
        compose.setContent {
            CompositionLocalProvider(
                LocalDensity provides Density(LocalDensity.current.density, scale.floatValue)
            ) {
                RiverPilotTheme {
                    ThreadRowView(
                        row,
                        depth = 0,
                        showHost = true,
                        online = true,
                        onOpen = {},
                        onAction = {},
                    )
                }
            }
        }
        val button = compose.onNodeWithTag("thread-review")
        val bounds = button.fetchSemanticsNode().boundsInRoot
        val texts = button.fetchSemanticsNode().config[SemanticsProperties.Text].map { it.text }
        val time = texts.single { it != thread.title && it != row.hostName }
        val stamp =
            compose.onNodeWithText(time, useUnmergedTree = true).fetchSemanticsNode().boundsInRoot
        val title =
            compose
                .onNodeWithText(thread.title, useUnmergedTree = true)
                .fetchSemanticsNode()
                .boundsInRoot
        assertEquals(
            "Title inset in dp",
            42f,
            (title.left - bounds.left) / compose.density.density,
            1f,
        )
        assertEquals(
            "Time inset in dp",
            16f,
            (bounds.right - stamp.right) / compose.density.density,
            1f,
        )

        compose.runOnIdle { scale.floatValue = 1.8f }
        val detail = compose.onNodeWithText("${row.hostName} · $time", useUnmergedTree = true)
        detail.assertIsDisplayed()
        val largeTitle =
            compose
                .onNodeWithText(thread.title, useUnmergedTree = true)
                .fetchSemanticsNode()
                .boundsInRoot
        assertTrue(
            "The title and metadata occupy separate lines",
            detail.fetchSemanticsNode().boundsInRoot.top >= largeTitle.bottom,
        )
    }
}
