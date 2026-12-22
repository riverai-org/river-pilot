package ai.river.pilot.ui

import ai.river.pilot.AppTab
import android.app.Application
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.snapshots.Snapshot
import androidx.compose.ui.MotionDurationScale
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertContentDescriptionEquals
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.hasStateDescription
import androidx.compose.ui.test.isSelected
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.LayoutDirection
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
@Config(sdk = [35], application = Application::class, qualifiers = "w400dp-h800dp-xhdpi")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class FloatingDockAnimationTest {
    private val scale = object : MotionDurationScale { override var scaleFactor = 1f }
    @get:Rule val compose = createComposeRule(scale)
    private val selected = mutableStateOf(AppTab.Search)
    private val count = mutableIntStateOf(2)
    private val taps = mutableListOf<AppTab>()
    private fun tab(entry: AppTab) = compose.onNodeWithTag("tab-${entry.name}")
    private fun pixels(entry: AppTab) = tab(entry).captureToImage().asAndroidBitmap()

    private fun show(dark: Boolean = false, largeRtl: Boolean = false) {
        compose.setContent {
            CompositionLocalProvider(LocalLayoutDirection provides if (largeRtl) LayoutDirection.Rtl else LayoutDirection.Ltr) {
                RiverPilotTheme(dark = dark, readingPercent = if (largeRtl) 180 else 100) {
                    FloatingDock(
                        tab = selected.value,
                        waitingCount = count.intValue,
                        onTab = { taps += it; selected.value = it },
                        onNewMessage = {},
                        unreadBriefs = count.intValue,
                    )
                }
            }
        }
        compose.mainClock.autoAdvance = false
    }

    private fun tap(entry: AppTab) {
        tab(entry).performClick()
        assertEquals(entry, selected.value)
        Snapshot.sendApplyNotifications()
        compose.mainClock.advanceTimeByFrame()
        compose.onAllNodes(isSelected()).assertCountEquals(1)
        tab(entry).assertIsSelected()
    }

    @Test
    fun farJumpLeavesSkippedTabsAloneAndReversesFromTheVisibleFrame() {
        show()
        val start = AppTab.entries.associateWith(::pixels)
        val bounds = AppTab.entries.map { tab(it).fetchSemanticsNode().boundsInRoot }
        val plus = compose.onNodeWithTag("new-message").fetchSemanticsNode().boundsInRoot
        val dot = compose.onNodeWithTag("docs-unread", useUnmergedTree = true)
        val badge = dot.fetchSemanticsNode().boundsInRoot
        compose.mainClock.advanceTimeBy(350)
        assertTrue(start.getValue(AppTab.Search).sameAs(pixels(AppTab.Search)))
        tap(AppTab.Threads)
        assertFalse(start.getValue(AppTab.Threads).sameAs(pixels(AppTab.Threads)))
        compose.mainClock.advanceTimeBy(80)
        val mid = pixels(AppTab.Search)
        assertFalse(start.getValue(AppTab.Search).sameAs(mid))
        for (skipped in listOf(AppTab.Docs, AppTab.PullRequests)) {
            assertTrue(start.getValue(skipped).sameAs(pixels(skipped)))
        }
        assertEquals(bounds, AppTab.entries.map { tab(it).fetchSemanticsNode().boundsInRoot })
        assertEquals(plus, compose.onNodeWithTag("new-message").fetchSemanticsNode().boundsInRoot)
        assertEquals(badge, dot.fetchSemanticsNode().boundsInRoot)
        tap(AppTab.Search)
        assertFalse(start.getValue(AppTab.Search).sameAs(pixels(AppTab.Search)))
        compose.mainClock.advanceTimeBy(350)
        for (entry in AppTab.entries) assertTrue(start.getValue(entry).sameAs(pixels(entry)))
    }

    @Test
    fun documentInkMovesInwardWhileTheHighlightGrowsOutward() {
        show()
        val paper = AppTab.Docs
        val idle = pixels(paper)
        fun android.graphics.Bitmap.sample(x: Int, y: Int) = getPixel(width / 2 + x, height / 2 + y)
        // At xhdpi both points lie in the paper, away from the outline and text cutouts.
        tap(paper)
        compose.mainClock.advanceTimeBy(48)
        val ink = pixels(paper)
        assertTrue(android.graphics.Color.red(ink.sample(-7, 12)) < android.graphics.Color.red(ink.sample(-4, -3)) / 2)
        // Sample at 80 ms, before the 200 ms ease-out reaches either outer edge.
        compose.mainClock.advanceTimeBy(32)
        val growing = pixels(paper)
        // The selection reaches the inner ring before the outer one on both axes.
        for ((x, y) in listOf(1 to 0, 0 to 1)) {
            assertFalse(growing.sample(27 * x, 27 * y) == idle.sample(27 * x, 27 * y))
            assertEquals(idle.sample(40 * x, 40 * y), growing.sample(40 * x, 40 * y))
        }
        compose.mainClock.advanceTimeBy(144)
        val full = pixels(paper)
        compose.mainClock.advanceTimeBy(96)
        assertTrue(full.sameAs(pixels(paper)))
        assertEquals(full.sample(-7, 12), full.sample(-4, -3))
        assertFalse(idle.sample(40, 0) == full.sample(40, 0))
        assertFalse(idle.sample(0, 40) == full.sample(0, 40))
    }

    @Test
    fun bothPullRequestNodesAndTheSearchLensFillInsteadOfJustChangingStrokeWeight() {
        selected.value = AppTab.Threads
        show()
        // Interior points of the two nodes and the lens in the vectors' 24-unit grid.
        fun android.graphics.Bitmap.interior(unit: Int): Int {
            val offset = (unit - 12) * 42 / 24
            return android.graphics.Color.red(getPixel(width / 2 + offset, height / 2 + offset))
        }
        for ((entry, centers) in listOf(AppTab.PullRequests to listOf(6, 18), AppTab.Search to listOf(11))) {
            val idle = pixels(entry)
            tap(entry)
            compose.mainClock.advanceTimeBy(32)
            val opening = pixels(entry)
            compose.mainClock.advanceTimeBy(300)
            val selectedIcon = pixels(entry)
            for (center in centers) {
                assertTrue(idle.interior(center) > 2 * selectedIcon.interior(center))
                assertTrue(opening.interior(center) > 2 * selectedIcon.interior(center))
            }
        }
    }

    @Test
    fun adjacentSelectionSettlesOnceAndKeepsNamesAndCounts() {
        selected.value = AppTab.Threads
        show(dark = true)
        val idle = pixels(AppTab.Docs)
        tap(AppTab.Docs)
        compose.mainClock.advanceTimeBy(80)
        val moving = pixels(AppTab.Docs)
        assertFalse(idle.sameAs(moving))
        compose.mainClock.advanceTimeBy(300)
        val settled = pixels(AppTab.Docs)
        assertFalse(moving.sameAs(settled))
        tap(AppTab.Docs)
        compose.runOnUiThread { count.intValue = 3 }
        Snapshot.sendApplyNotifications()
        compose.mainClock.advanceTimeBy(80)
        assertEquals(listOf(AppTab.Docs, AppTab.Docs), taps)
        assertTrue(settled.sameAs(pixels(AppTab.Docs)))
        tab(AppTab.Threads).assertContentDescriptionEquals("Threads").assert(hasStateDescription("3 waiting"))
        tab(AppTab.Docs).assertContentDescriptionEquals("Documents").assert(hasStateDescription("3 unread briefs"))
    }

    @Test
    fun disabledMotionSettlesInTheSelectionFrame() {
        scale.scaleFactor = 0f
        show(largeRtl = true)
        val idle = pixels(AppTab.Docs)
        tap(AppTab.Docs)
        val first = pixels(AppTab.Docs)
        assertFalse(idle.sameAs(first))
        compose.mainClock.advanceTimeBy(350)
        assertTrue(first.sameAs(pixels(AppTab.Docs)))
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class FloatingDockJourneyTest : RiverPilotJourneyBase() {
    @Test
    fun tabsRespondOnTheNextFrameDuringASlowRefresh() {
        connect()
        host.holdSnapshots = true
        compose.runOnIdle { model.store.resync(host.id) }
        settled { model.store.host(host.id)?.syncing == true }
        compose.mainClock.autoAdvance = false
        try {
            for (entry in listOf(AppTab.Search, AppTab.Threads, AppTab.Docs)) {
                val tab = compose.onNodeWithTag("tab-${entry.name}")
                val before = tab.captureToImage().asAndroidBitmap()
                tab.performClick()
                assertEquals(entry, model.selectedTab)
                Snapshot.sendApplyNotifications()
                compose.mainClock.advanceTimeByFrame()
                tab.assertIsSelected()
                assertFalse(before.sameAs(tab.captureToImage().asAndroidBitmap()))
                assertTrue(model.store.host(host.id)?.syncing == true)
            }
        } finally {
            compose.mainClock.autoAdvance = true
            host.releaseSnapshots()
        }
    }
}
