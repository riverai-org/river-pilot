package ai.river.pilot.ui

import ai.river.pilot.kit.Action
import ai.river.pilot.kit.Attention
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.WarpSection
import android.app.Application
import androidx.compose.foundation.layout.Box
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeLeft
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
@Config(sdk = [35], application = Application::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class ThreadRowActionTest {
    @get:Rule val compose = createComposeRule()

    @Test
    fun runningMarkMovesUntilTheThreadIsIdle() {
        val mark = mutableStateOf(ThreadMark.Running)
        compose.mainClock.autoAdvance = false
        compose.setContent {
            RiverPilotTheme { Box(Modifier.testTag("mark")) { StateMark(mark.value) } }
        }
        fun frame() = compose.onNodeWithTag("mark").captureToImage().asAndroidBitmap()

        compose.mainClock.advanceTimeByFrame()
        val running = frame()
        compose.mainClock.advanceTimeBy(250)
        assertFalse("The running arc must move", running.sameAs(frame()))

        compose.runOnIdle { mark.value = ThreadMark.Quiet }
        compose.mainClock.advanceTimeByFrame()
        val idle = frame()
        compose.mainClock.advanceTimeBy(250)
        assertTrue("The idle ring must stay still", idle.sameAs(frame()))
    }

    @Test
    fun projectStatusCountsStayAtTheTrailingEdgeWithOrWithoutAnArrangeButton() {
        val working = RiverPilotThread("chief", "Chief of Staff", "", "", Placement.Active, 0, status = ThreadStatus.Running, unread = false)
        val row = ThreadRow("mac", "Mac", true, working, Attention.Running, null)
        val staff = WarpSection("staff", "mac", "staff", Placement.Active, "Staff", 1, listOf(row))
        val section = mutableStateOf(staff)
        val editable = mutableStateOf(false)
        compose.setContent { RiverPilotTheme { ProjectHeader(section.value, editable.value) {} } }
        val count = compose.onNodeWithContentDescription("1 Working", useUnmergedTree = true)
        val end = compose.onRoot().getBoundsInRoot().right.value
        assertEquals(16f, end - count.getBoundsInRoot().right.value, 1f)

        compose.runOnIdle {
            val waiting = row.copy(thread = working.copy(id = "review", status = ThreadStatus.Waiting), attention = Attention.Waiting)
            section.value = staff.copy(title = "Website Development", rows = listOf(waiting, row))
            editable.value = true
        }
        val menu = compose.onNodeWithContentDescription("Arrange warps", useUnmergedTree = true).getBoundsInRoot()
        assertEquals(8f, menu.left.value - count.getBoundsInRoot().right.value, 1f)
    }

    @Test
    fun swipeOnlyRevealsActionsAndMenuAndTalkBackUseTheSameCommands() {
        val running = RiverPilotThread("review", "Review", "", "", Placement.Active, 0, status = ThreadStatus.Running, unread = true)
        val row = mutableStateOf(ThreadRow("mac", "Mac", true, running, Attention.Running, null))
        val actions = mutableListOf<Action>()
        var opened = false
        compose.setContent {
            RiverPilotTheme {
                ThreadRowView(row.value, depth = 0, showHost = false, online = true,
                    onOpen = { opened = true }, onAction = { actions.add(it) })
            }
        }
        val target = compose.onNodeWithTag("thread-review")
        target.performTouchInput { swipeLeft() }
        compose.waitForIdle()
        assertTrue(actions.isEmpty())
        assertTrue(!opened)
        compose.onNodeWithTag("row-stop").assertIsDisplayed().performClick()
        assertEquals(listOf(Action.Stop("review")), actions)
        target.performSemanticsAction(SemanticsActions.OnLongClick)
        compose.onNodeWithText("Mark as read").performClick()
        assertEquals(Action.SetUnread("review", false), actions.last())

        compose.runOnIdle { row.value = row.value.copy(thread = running.copy(status = ThreadStatus.Idle, unread = false)) }
        val shortcuts = target.fetchSemanticsNode().config[SemanticsActions.CustomActions]
        assertEquals(listOf("Mark as unread"), shortcuts.map { it.label })
        compose.runOnIdle { assertTrue(shortcuts.single().action()) }
        assertEquals(Action.SetUnread("review", true), actions.last())
    }
}
