package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadKey
import android.app.Application
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertHeightIsAtLeast
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class ImportantThreadsUiTest : RiverPilotJourneyBase() {
    private fun rowMenu(tag: String) {
        compose
            .onNodeWithTag(tag)
            .performScrollTo()
            .performSemanticsAction(SemanticsActions.OnLongClick)
    }

    @Test
    fun markingImportantFromRowMenuPinsThreadAtTopEvenWhenWarpCollapsesAndPersists() {
        connect()
        val key = ThreadKey(host.id, host.runningThread)
        val warp = requireNotNull(model.store.host(host.id)?.thread(key.thread)?.warp)

        compose.onNodeWithTag("important-section").assertDoesNotExist()
        rowMenu("thread-${key.thread}")
        compose
            .onNodeWithTag("row-thread-important")
            .assertHeightIsAtLeast(48.dp)
            .assertTextContains("Mark as important")
            .performClick()

        assertTrue(model.isImportant(key))
        val importantHeader = compose.onNodeWithTag("important-section").assertIsDisplayed()
        val pinnedRow = compose.onNodeWithTag("important-thread-${key.thread}").assertIsDisplayed()
        val warpHeader = compose.onNodeWithTag("collapse-$warp").assertIsDisplayed()
        assertTrue(
            "Important section must appear above warps",
            importantHeader.getBoundsInRoot().top < warpHeader.getBoundsInRoot().top,
        )
        assertTrue(
            "Pinned thread row must appear above its warp",
            pinnedRow.getBoundsInRoot().top < warpHeader.getBoundsInRoot().top,
        )

        // Collapsing the thread's warp hides its warp row while keeping it pinned at the top.
        warpHeader.performClick()
        compose.onNodeWithTag("thread-${key.thread}").assertDoesNotExist()
        compose.onNodeWithTag("important-thread-${key.thread}").assertIsDisplayed()

        // Opening the pinned row shows the Important badge in the conversation heading.
        compose.onNodeWithTag("important-thread-${key.thread}").performClick()
        waitFor("thread-heading")
        val headingState =
            compose
                .onNodeWithTag("thread-heading")
                .fetchSemanticsNode()
                .config[SemanticsProperties.StateDescription]
        assertTrue(headingState.contains("Important"))

        // Marks persist across AppModel recreation.
        val recreated = AppModel(RuntimeEnvironment.getApplication() as Application)
        try {
            assertTrue(recreated.isImportant(key))
        } finally {
            runBlocking { recreated.close() }
        }
    }

    @Test
    fun togglingImportantWorksFromConversationMenuAndWhileOffline() {
        connect()
        val key = open(host.runningThread)

        compose.onNodeWithTag("thread-menu").performClick()
        compose
            .onNodeWithTag("menu-thread-important")
            .performScrollTo()
            .assertHeightIsAtLeast(48.dp)
            .assertTextContains("Mark as important")
            .performClick()
        assertTrue(model.isImportant(key))

        compose.onNodeWithTag("back").performClick()
        waitFor("important-thread-${key.thread}")

        // Phone-local marks can still be toggled while the computer is offline.
        host.publishOffline()
        settled { model.store.host(host.id)?.online != true }
        rowMenu("important-thread-${key.thread}")
        compose
            .onNodeWithTag("row-thread-important")
            .assertTextContains("Remove from important")
            .performClick()

        assertFalse(model.isImportant(key))
        compose.onNodeWithTag("important-section").assertDoesNotExist()
    }

    @Test
    fun movingImportantThreadToBacklogHidesItFromActiveImportantAndForgetClearsMarks() {
        connect()
        val key = ThreadKey(host.id, host.runningThread)
        compose.runOnIdle { model.toggleImportant(key) }
        waitFor("important-thread-${key.thread}")

        rowMenu("important-thread-${key.thread}")
        compose.onNodeWithText("Move to Backlog").performClick()
        compose.onNodeWithTag("placement-confirm-accept").performClick()
        val move = acted("set_placement")
        assertEquals(key.thread, text(move, "id"))
        assertEquals("backlog", text(move, "placement"))

        host.snapshotOverride = { _, base ->
            fun moveIn(field: String) =
                JsonArray(
                    base.getValue(field).jsonArray.map { entry ->
                        val row = entry.jsonObject
                        if (row.getValue("id").jsonPrimitive.content == key.thread) {
                            JsonObject(row + ("placement" to JsonPrimitive("backlog")))
                        } else row
                    }
                )
            JsonObject(
                base +
                    ("threads" to moveIn("threads")) +
                    ("sidebarThreads" to moveIn("sidebarThreads"))
            )
        }
        compose.runOnIdle { model.store.resync(host.id) }
        settled { model.store.host(host.id)?.thread(key.thread)?.placement == Placement.Backlog }

        compose.onNodeWithTag("important-section").assertDoesNotExist()
        assertTrue("Backlog move keeps the mark for restore", model.isImportant(key))

        // Switching to Backlog keeps the mark without showing an Active Important card.
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithText("Backlog").performScrollTo().performClick()
        compose.onNodeWithTag("important-section").assertDoesNotExist()
        compose.onNodeWithTag("thread-${key.thread}").assertIsDisplayed()

        // Unpairing clears that computer's phone-local important marks.
        compose.runOnIdle { model.forget(host.id) }
        assertFalse(model.isImportant(key))
        assertTrue(model.importantThreads.isEmpty())
    }

    @Test
    fun talkBackCustomActionTogglesImportant() {
        connect()
        val key = ThreadKey(host.id, host.runningThread)
        val row = compose.onNodeWithTag("thread-${key.thread}")

        val mark =
            row.fetchSemanticsNode().config[SemanticsActions.CustomActions].single {
                it.label == "Mark as important"
            }
        compose.runOnIdle { assertTrue(mark.action()) }
        waitFor("important-thread-${key.thread}")

        val unmark =
            compose
                .onNodeWithTag("important-thread-${key.thread}")
                .fetchSemanticsNode()
                .config[SemanticsActions.CustomActions]
                .single { it.label == "Remove from important" }
        compose.runOnIdle { assertTrue(unmark.action()) }
        compose.onNodeWithTag("important-section").assertDoesNotExist()
        assertFalse(model.isImportant(key))
    }
}
