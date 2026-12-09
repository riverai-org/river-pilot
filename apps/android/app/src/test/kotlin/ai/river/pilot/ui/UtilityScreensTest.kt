package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.kit.*
import android.app.Application
import androidx.activity.ComponentDialog
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.*
import androidx.compose.ui.test.isRoot
import androidx.compose.ui.test.onLast
import androidx.compose.ui.test.junit4.v2.createComposeRule
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowDialog
import org.robolectric.shadows.ShadowLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w360dp-h640dp")
class UtilityScreensTest {
    @get:Rule val compose = createComposeRule()
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    private lateinit var relay: RelayClient
    private val frames = Channel<String>(Channel.UNLIMITED)
    private val opens = AtomicInteger()

    private fun model(): AppModel {
        val url = "wss://127.0.0.1/client"
        relay =
            RelayClient(
                url,
                {
                    opens.incrementAndGet()
                    object : WebSocketConnection {
                        override suspend fun send(text: String) = Unit

                        override suspend fun receive() = frames.receive()

                        override suspend fun ping() = Unit

                        override fun close() = Unit
                    }
                },
                Dispatchers.Default.limitedParallelism(1),
                RelayTiming(firstBackoff = 60_000, maxBackoff = 60_000),
            )
        return AppModel(app, relay)
    }

    @After
    fun close() {
        if (::relay.isInitialized) runBlocking { relay.close() }
    }

    private fun settled(check: () -> Boolean) =
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            check()
        }

    private fun back() =
        compose.runOnIdle {
            (ShadowDialog.getLatestDialog() as ComponentDialog)
                .onBackPressedDispatcher
                .onBackPressed()
        }

    @Test
    fun offlineWithoutASelectedComputerHasNoLastSeenAndIndependentRetrySettingsAndBack() {
        val model = model()
        var dismissed = 0
        var settings = 0
        compose.setContent {
            RiverPilotTheme { OfflineSheet(model, "unknown", { dismissed++ }, { settings++ }) }
        }
        compose.onNodeWithText("Not connected").assertExists()
        compose.onNodeWithText("Last seen", substring = true).assertDoesNotExist()
        compose.onNodeWithText("Settings").performClick()
        assertEquals(1, settings)
        assertEquals(0, dismissed)
        back()
        compose.waitForIdle()
        assertEquals(1, dismissed)
        compose.onNodeWithText("Try again").performScrollTo().performClick()
        settled { opens.get() == 1 }
        assertEquals(2, dismissed)
    }

    private fun sections(placement: Placement) =
        listOf("Planning", "Design systems and accessibility", "Release").mapIndexed { i, name ->
            val thread =
                RiverPilotThread(
                    "thread-$i",
                    name,
                    "",
                    "",
                    placement,
                    i,
                    status = ThreadStatus.Idle,
                    unread = false,
                )
            WarpSection(
                "w$i",
                "studio",
                "w$i",
                placement,
                name,
                i,
                listOf(ThreadRow("studio", "Studio Mac", true, thread, Attention.Idle, name)),
            )
        }

    @Test
    fun doneWaitsForEachRenameAndRetriesOnlyTheRefusedName() {
        val changes = mutableListOf<Action>()
        val decisions = Channel<Boolean>(Channel.UNLIMITED)
        val online = mutableStateOf(false)
        var closed = false
        var refreshed = 0
        val rows = mutableStateOf(sections(Placement.Active))
        val generation = mutableStateOf(1)
        compose.setContent {
            RiverPilotTheme {
                ArrangeWarpsForm(
                    Placement.Active,
                    rows.value,
                    online.value,
                    act = {
                        changes.add(it)
                        decisions.receive()
                    },
                    refresh = { refreshed++ },
                    onClose = { closed = true },
                    snapshotGeneration = generation.value,
                )
            }
        }
        val first = compose.onNodeWithTag("warp-name-w0")
        val second = compose.onNodeWithTag("warp-name-w1")
        first.performTextReplacement("  Plans  ")
        second.performTextReplacement("Design")
        val done = compose.onNodeWithText("Done")
        done.assertIsNotEnabled()
        assertTrue(changes.isEmpty())
        compose.runOnIdle { online.value = true }
        done.performClick()
        assertEquals(listOf(Action.UpdateWarp("w0", "Plans")), changes)
        compose.onNodeWithText("Saving…").assertIsNotEnabled()
        back()
        assertFalse(closed)
        compose.runOnIdle { decisions.trySend(true).getOrThrow() }
        compose.waitForIdle()
        assertEquals(Action.UpdateWarp("w1", "Design"), changes.last())
        compose.runOnIdle { decisions.trySend(false).getOrThrow() }
        first.assertTextContains("Plans")
        second.assertTextContains("Design")
        compose.onNodeWithText("Change not saved.", substring = true).assertExists()
        assertFalse(closed)
        assertEquals(1, refreshed)
        fun publishTitle(title: String) =
            compose.runOnIdle {
                rows.value =
                    rows.value.map { if (it.warpId == "w0") it.copy(title = title) else it }
            }
        // A fresh snapshot can already include another client's revert to the old title.
        compose.runOnIdle { generation.value++ }
        first.assertTextContains("Planning")
        second.assertTextContains("Design")
        publishTitle("Shared plans")
        first.assertTextContains("Shared plans")
        // IME Done saves the edited warp in place without closing the sheet; toolbar Done closes it.
        second.performClick().performImeAction()
        compose.runOnIdle { decisions.trySend(true).getOrThrow() }
        compose.waitForIdle()
        assertFalse(closed)
        compose.onNodeWithText("Done").performClick()
        compose.waitForIdle()
        assertTrue(closed)
        assertEquals(
            listOf(
                Action.UpdateWarp("w0", "Plans"),
                Action.UpdateWarp("w1", "Design"),
                Action.UpdateWarp("w1", "Design"),
            ),
            changes,
        )
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Config(qualifiers = "w320dp-h568dp")
    fun longIdleWarpWrapsAndItsDragTargetUsesTheVisibleRowBounds() {
        val rows =
            sections(Placement.Active).mapIndexed { i, row ->
                if (i == 1)
                    row.copy(
                        title =
                            "Design systems and accessibility for every screen and supported input method"
                    )
                else row
            }
        val moves = mutableListOf<Action>()
        compose.setContent {
            val density = androidx.compose.ui.platform.LocalDensity.current.density
            CompositionLocalProvider(
                androidx.compose.ui.platform.LocalDensity provides
                    androidx.compose.ui.unit.Density(density, 1.5f)
            ) {
                RiverPilotTheme {
                    ArrangeWarpsForm(
                        Placement.Active,
                        rows,
                        true,
                        {
                            moves.add(it)
                            false
                        },
                        {},
                        {},
                    )
                }
            }
        }
        val label = compose.onNodeWithTag("warp-name-w1")
        fun lines(): Int {
            val layouts = mutableListOf<androidx.compose.ui.text.TextLayoutResult>()
            label.performSemanticsAction(SemanticsActions.GetTextLayoutResult) {
                assertTrue(it(layouts))
            }
            return layouts.single().lineCount
        }
        assertTrue(lines() > 1)
        val handle = compose.onNodeWithContentDescription("Reorder Planning")
        val middle = compose.onNodeWithContentDescription("Reorder ${rows[1].title}")
        val dy =
            middle.fetchSemanticsNode().boundsInRoot.center.y -
                handle.fetchSemanticsNode().boundsInRoot.center.y
        handle.performTouchInput { swipe(center, center + Offset(0f, dy)) }
        compose.waitForIdle()
        assertEquals(listOf(Action.MoveWarp("w0", Placement.Active, "thread-2")), moves)
        label.performClick()
        assertEquals(1, lines())
        label.assertTextContains(rows[1].title)
        compose.onNodeWithTag("warp-name-w0").performClick()
        assertTrue(lines() > 1)
    }

    @Test
    fun backlogDragAndAccessibleMovesUseTheSameHostOrderAndAnchor() {
        val sections = mutableStateOf(sections(Placement.Backlog))
        val gate = Channel<Boolean>(Channel.UNLIMITED)
        val changes = mutableListOf<Action>()
        compose.setContent {
            RiverPilotTheme {
                ArrangeWarpsForm(
                    Placement.Backlog,
                    sections.value,
                    true,
                    act = {
                        changes.add(it)
                        gate.receive()
                    },
                    refresh = {
                        sections.value =
                            listOf(sections.value[0], sections.value[2], sections.value[1])
                    },
                    onClose = {},
                )
            }
        }
        compose.onNodeWithText("Backlog warps").assertExists()
        val planning = compose.onNodeWithContentDescription("Reorder Planning")
        val release = compose.onNodeWithContentDescription("Reorder Release")
        val rowDistance =
            (release.fetchSemanticsNode().boundsInRoot.center.y -
                planning.fetchSemanticsNode().boundsInRoot.center.y) / 2
        planning.performTouchInput { swipe(center, center + Offset(0f, rowDistance * 1.22f)) }
        compose.waitForIdle()
        assertEquals(listOf(Action.MoveWarp("w0", Placement.Backlog, "thread-2")), changes)
        compose.onNodeWithText("Saving…").assertIsNotEnabled()
        compose.runOnIdle { gate.trySend(false).getOrThrow() }
        compose.onNodeWithText("Change not saved.", substring = true).assertExists()
        val shortcut = release.fetchSemanticsNode().config[SemanticsActions.CustomActions].single()
        assertEquals("Move up", shortcut.label)
        compose.runOnIdle { assertTrue(shortcut.action()) }
        compose.waitForIdle()
        assertEquals(Action.MoveWarp("w2", Placement.Backlog, "thread-1"), changes.last())
        compose.runOnIdle { gate.trySend(false).getOrThrow() }
        release.performClick()
        compose.onNodeWithText("Move up").performClick()
        compose.waitForIdle()
        assertEquals(changes[1], changes[2])
        compose.runOnIdle { gate.trySend(true).getOrThrow() }
        val design = compose.onNodeWithTag("warp-name-w1")
        assertTrue(release.getBoundsInRoot().top < design.getBoundsInRoot().top)
    }

    @Test
    @Config(qualifiers = "w320dp-h420dp")
    fun overflowingWarpListDragAutoScrollsAndLandsOnScrolledTarget() {
        val many =
            (0 until 15).map { i ->
                val thread =
                    RiverPilotThread(
                        "thread-$i",
                        "Warp $i",
                        "",
                        "",
                        Placement.Active,
                        i,
                        status = ThreadStatus.Idle,
                        unread = false,
                    )
                WarpSection(
                    "w$i",
                    "studio",
                    "w$i",
                    Placement.Active,
                    "Warp $i",
                    i,
                    listOf(ThreadRow("studio", "Studio Mac", true, thread, Attention.Idle, "Warp $i")),
                )
            }
        val moves = mutableListOf<Action>()
        compose.setContent {
            RiverPilotTheme {
                ArrangeWarpsForm(
                    Placement.Active,
                    many,
                    online = true,
                    act = {
                        moves.add(it)
                        true
                    },
                    refresh = {},
                    onClose = {},
                )
            }
        }
        val start = compose.onNodeWithContentDescription("Reorder Warp 0").fetchSemanticsNode().boundsInRoot.center
        val sheetRoot = compose.onAllNodes(isRoot()).onLast()
        // Drag warp 0 into the bottom edge zone, then hold the pointer stationary so the continuous
        // auto-scroll loop scrolls Warp 0 completely out of composition to the end of the 15-warp
        // list before release.
        sheetRoot.performTouchInput {
            down(start)
            moveBy(Offset(0f, 300f))
        }
        compose.mainClock.advanceTimeBy(1_500L)
        compose.waitForIdle()
        sheetRoot.performTouchInput { up() }
        compose.waitForIdle()
        assertEquals(listOf(Action.MoveWarp("w0", Placement.Active, before = null)), moves)
    }

    @Test
    fun optimisticOrderReconcilesWhenRefreshedSnapshotKeepsOriginalOrder() {
        val sections = mutableStateOf(sections(Placement.Active))
        val generation = mutableStateOf(1)
        val changes = mutableListOf<Action>()
        compose.setContent {
            RiverPilotTheme {
                ArrangeWarpsForm(
                    Placement.Active,
                    sections.value,
                    true,
                    snapshotGeneration = generation.value,
                    act = {
                        changes.add(it)
                        true
                    },
                    refresh = {
                        // Another client reverted the order before the refreshed snapshot arrived:
                        // snapshotGeneration advances while sourceOrder stays [w0, w1, w2].
                        generation.value += 1
                    },
                    onClose = {},
                )
            }
        }
        val release = compose.onNodeWithContentDescription("Reorder Release")
        val design = compose.onNodeWithTag("warp-name-w1")
        release.performClick()
        compose.onNodeWithText("Move up").performClick()
        compose.waitForIdle()
        assertEquals(listOf(Action.MoveWarp("w2", Placement.Active, "thread-1")), changes)
        // After snapshotGeneration advances with original order, the sheet reconciles back to [w0,
        // w1, w2].
        assertTrue(release.getBoundsInRoot().top > design.getBoundsInRoot().top)
        // A second Move up on Release must compute its anchor from the reconciled order, not stale
        // optimisticOrder.
        release.performClick()
        compose.onNodeWithText("Move up").performClick()
        compose.waitForIdle()
        assertEquals(Action.MoveWarp("w2", Placement.Active, "thread-1"), changes.last())
    }
}
