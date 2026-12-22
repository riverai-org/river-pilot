package ai.river.pilot.ui

import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadKey
import android.app.Application
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class AndroidParityNavigationTest : RiverPilotJourneyBase() {
    private fun archive(placementEdits: Boolean) {
        connect(placementEdits = placementEdits)
        host.retiredTitle = "old" to "Archived project"
        compose.runOnIdle { model.store.resync(host.id) }
        settled { model.store.host(host.id)?.thread("old")?.placement == Placement.Retired }
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithText("Retired").performScrollTo().performClick()
        waitFor("thread-old")
        compose.onNodeWithText("Archived project").assertIsDisplayed()
    }

    @Test
    fun archiveKeepsOwnersSeparateAndPrefersFullRowsToStaleTitles() {
        connect()
        val mac = checkNotNull(model.store.host(host.id))
        val base = checkNotNull(mac.snapshot)
        val first =
            base.threads
                .first()
                .copy(id = "a", placement = Placement.Retired, lastUsedAt = "2026-12-03T20:10:00Z")
        val next = first.copy(id = "b", lastUsedAt = "2026-12-04T20:10:00Z")
        val active = first.copy(id = "active", placement = Placement.Active)
        val one =
            mac.copy(
                snapshot =
                    base.copy(
                        threads = listOf(first, active, next),
                        retiredTitles =
                            mapOf("a" to "duplicate", "active" to "stale", "z" to "Zulu"),
                    )
            )
        val two =
            mac.copy(
                id = "second",
                snapshot = base.copy(threads = emptyList(), retiredTitles = mapOf("a" to "Alpha")),
            )
        assertEquals(
            listOf(
                ThreadKey(host.id, "b"),
                ThreadKey(host.id, "a"),
                ThreadKey("second", "a"),
                ThreadKey(host.id, "z"),
            ),
            retiredIndex(listOf(one, two)).map { it.key },
        )
    }

    @Test
    fun titleOnlyRestoreTargetsTheOwnerAndRefreshesAfterTheReply() {
        archive(true)
        val before = host.snapshotReads
        host.retiredTitle = null
        compose.onNodeWithTag("restore-old").performClick()
        val action = acted("set_placement")
        assertEquals("old", text(action, "id"))
        assertEquals("active", text(action, "placement"))
        assertEquals(host.id, host.actionCalls.single { it.second == action }.first)
        settled { host.snapshotReads > before }
        waitFor("thread-old", present = false)
    }

    @Test
    fun archiveSearchIncludesTitleOnlyThreads() {
        archive(true)
        val field = compose.onNodeWithTag("archive-search")
        field.performTextInput("missing")
        waitFor("thread-old", present = false)
        compose.onNodeWithText("No matching threads").assertIsDisplayed()
        compose.onNodeWithText("No retired threads").assertDoesNotExist()
        field.performTextReplacement("PROJ")
        waitFor("thread-old")
        compose.onNodeWithTag("restore-old").assertIsDisplayed()
    }

    @Test
    fun legacyArchiveIsReadableWithoutPlacementSupport() {
        archive(false)
        compose.onNodeWithTag("restore-old").assertDoesNotExist()
        compose.onNodeWithTag("thread-old").performClick()
        settled { model.route == ThreadKey(host.id, "old") }
        compose.onNodeWithTag("thread-list").assertDoesNotExist()
    }

    @Test
    @Config(qualifiers = "w1000dp-h850dp")
    fun wideSidebarReplacesDetailAndKeepsEachDraft() {
        connect()
        compose.onNodeWithText("Select a thread").assertIsDisplayed()
        fun select(id: String) {
            compose.onNodeWithTag("thread-$id").performScrollTo().performClick()
            val key = ThreadKey(host.id, id)
            settled { model.route == key && model.messageDraft(key).ready }
            compose.onNodeWithTag("thread-list").assertIsDisplayed()
            compose.onNodeWithTag("composer").assertIsDisplayed()
        }
        select(host.waitingThread)
        compose.onNodeWithTag("composer").performTextInput("keep this draft")
        select(host.runningThread)
        select(host.waitingThread)
        compose.onNodeWithTag("composer").assertTextContains("keep this draft")
        compose.runOnIdle { model.back() }
        compose.onNodeWithText("Select a thread").assertIsDisplayed()
        assertNull(model.route)
    }
}
