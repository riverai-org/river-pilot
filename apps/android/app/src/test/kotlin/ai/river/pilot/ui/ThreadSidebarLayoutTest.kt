package ai.river.pilot.ui

import ai.river.pilot.AppRoute
import ai.river.pilot.AppTab
import ai.river.pilot.kit.Attention
import ai.river.pilot.kit.DashboardPR
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.ThreadIndicator
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.ThreadSyncStatus
import ai.river.pilot.kit.ThreadWait
import ai.river.pilot.kit.WaitingFor
import ai.river.pilot.kit.WarpSection
import android.app.Application
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.click
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTouchInput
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

    @Test
    fun openWarpMenuCannotRetargetAnotherComputer() {
        val section =
            mutableStateOf(
                WarpSection("shared", "mac", "warp", Placement.Active, "Project", 3, listOf(row))
            )
        compose.setContent {
            RiverPilotTheme {
                ProjectHeader(
                    section.value,
                    canArrange = true,
                    liveHosts = setOf(row.hostId),
                    onToggle = {},
                    onRename = {},
                    arrange = {},
                )
            }
        }
        compose.onNodeWithTag("collapse-warp").performSemanticsAction(SemanticsActions.OnLongClick)
        compose.onNodeWithText("Rename warp…").assertIsDisplayed()
        compose.runOnIdle { section.value = section.value.copy(hostId = "other") }
        compose.onNodeWithText("Rename warp…").assertDoesNotExist()
        compose.onNodeWithText("Arrange warps…").assertDoesNotExist()
        compose.onNodeWithTag("collapse-warp").assertIsDisplayed()
    }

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
                        ProjectHeader(
                            section.value,
                            canArrange = true,
                            liveHosts = setOf(row.hostId),
                            onToggle = {},
                            arrange = {},
                        )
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
    fun collapsedWarpShowsOpenControlsAndCountsOnlyLiveTurnsAndWaitingThreads() {
        val rows =
            listOf(
                row.copy(thread = thread.copy(status = ThreadStatus.Running)),
                row.copy(thread = thread.copy(status = ThreadStatus.Waiting)),
                row.copy(
                    thread = thread.copy(status = ThreadStatus.Running, delegation = "finished")
                ),
                row.copy(thread = thread.copy(status = ThreadStatus.Delegating)),
                row.copy(thread = thread.copy(unread = true)),
                row.copy(alerts = 1),
            )
        compose.setContent {
            RiverPilotTheme {
                ProjectHeader(
                    WarpSection("project", "mac", "warp", Placement.Active, "Build", 3, rows),
                    false,
                    setOf("mac"),
                    collapsed = true,
                    needs = 4,
                    onToggle = {},
                    arrange = {},
                )
            }
        }
        compose
            .onNodeWithContentDescription("1 Working", useUnmergedTree = true)
            .assertIsDisplayed()
        compose
            .onNodeWithContentDescription("1 Needs you", useUnmergedTree = true)
            .assertIsDisplayed()
        compose
            .onNodeWithContentDescription("4 waiting", useUnmergedTree = true)
            .assertIsDisplayed()
    }

    @Test
    fun onlyRetirementUsesTheDestructiveMenuColor() {
        var destructive = Color.Unspecified
        compose.setContent {
            RiverPilotTheme {
                val error = MaterialTheme.colorScheme.error
                SideEffect { destructive = error }
                ThreadRowView(
                    row,
                    depth = 0,
                    showHost = false,
                    online = true,
                    onOpen = {},
                    onAction = {},
                    canEditPlacement = true,
                    onSetPlacement = {},
                )
            }
        }
        compose.onNodeWithTag("thread-review").performSemanticsAction(SemanticsActions.OnLongClick)
        assertEquals(destructive, layout("Retire").layoutInput.style.color)
        assertFalse(destructive == layout("Move to Backlog").layoutInput.style.color)
    }

    @Test
    fun topScreenSlidesAndFadesOverAStationaryScreenOnPushAndBack() {
        val next = mutableStateOf(false)
        compose.setContent {
            val route = if (next.value) AppRoute.Thread(ThreadKey("mac", "t")) else null
            val motion = Modifier.screenMotion(AppTab.Threads, route) { false }
            Box(Modifier.size(200.dp).background(Color.Black).testTag("viewport")) {
                key(route) {
                    Box(
                        Modifier.fillMaxSize()
                            .then(motion)
                            .background(if (next.value) Color.Blue else Color.Red)
                            .testTag(if (next.value) "incoming" else "outgoing")
                    )
                }
            }
        }
        fun pixels() = compose.onNodeWithTag("viewport").captureToImage().toPixelMap()
        assertEquals(Color.Red, pixels()[0, 1])
        compose.mainClock.autoAdvance = false
        compose.runOnUiThread {
            next.value = true
            androidx.compose.runtime.snapshots.Snapshot.sendApplyNotifications()
        }
        compose.mainClock.advanceTimeBy(112)
        compose.onNodeWithTag("outgoing").assertDoesNotExist()
        compose.onNodeWithTag("incoming").assertIsDisplayed()
        fun assertOverlay() {
            val frame = pixels()
            assertEquals(Color.Red, frame[1, frame.height / 2])
            val middle = frame[frame.width / 2, frame.height / 2]
            assertTrue(
                "Expected the overlay to blend with the original screen: $middle",
                middle.blue > 0f && middle.red > 0f && middle.red + middle.blue > 0.98f,
            )
        }
        assertOverlay()
        compose.mainClock.advanceTimeBy(300)
        assertEquals(Color.Blue, pixels()[0, 1])
        compose.runOnUiThread {
            next.value = false
            androidx.compose.runtime.snapshots.Snapshot.sendApplyNotifications()
        }
        compose.mainClock.advanceTimeBy(112)
        assertOverlay()
        compose.mainClock.autoAdvance = true
        compose.waitForIdle()
        assertEquals(Color.Red, pixels()[0, 1])
    }

    @Test
    fun backBetweenThreadsDoesNotStopTheParentThroughTheChildDrawing() {
        val parent = AppRoute.Thread(ThreadKey("mac", "parent"))
        val child = AppRoute.Thread(ThreadKey("mac", "child"))
        val route = mutableStateOf(child)
        val stops = mutableListOf<AppRoute.Thread>()
        compose.setContent {
            val current = route.value
            val motion = Modifier.screenMotion(null, current) { false }
            key(current) {
                Box(Modifier.size(200.dp).then(motion)) {
                    Box(Modifier.size(48.dp).testTag("stop").clickable { stops.add(current) })
                }
            }
        }
        val stop = compose.onNodeWithTag("stop")
        stop.performTouchInput { click() }
        compose.waitForIdle()
        assertEquals(listOf(child), stops)
        compose.mainClock.autoAdvance = false
        compose.runOnUiThread {
            route.value = parent
            androidx.compose.runtime.snapshots.Snapshot.sendApplyNotifications()
        }
        compose.mainClock.advanceTimeBy(64)
        stop.performTouchInput { click() }
        stop.performTouchInput { down(center) }
        compose.mainClock.advanceTimeBy(300)
        stop.performTouchInput { up() }
        compose.mainClock.autoAdvance = true
        compose.waitForIdle()
        assertEquals(listOf(child), stops)
        stop.performTouchInput { click() }
        compose.waitForIdle()
        assertEquals(listOf(child, parent), stops)
    }

    @Test
    fun tabDirectionFollowsTabOrderAndBackUncoversThePageInPlace() {
        val tab = mutableStateOf(AppTab.Threads)
        val route = mutableStateOf<AppRoute?>(null)
        val stack = mutableListOf<AppRoute>()
        compose.setContent {
            val motion = Modifier.screenMotion(tab.value, route.value, stack::contains)
            Box(Modifier.size(240.dp), contentAlignment = Alignment.Center) {
                Box(motion.size(80.dp).testTag("page"))
            }
        }
        fun left() = compose.onNodeWithTag("page").fetchSemanticsNode().boundsInRoot.left
        val resting = left()
        compose.mainClock.autoAdvance = false
        fun move(direction: Int, change: () -> Unit) {
            compose.runOnUiThread {
                change()
                androidx.compose.runtime.snapshots.Snapshot.sendApplyNotifications()
            }
            compose.mainClock.advanceTimeBy(64)
            val delta = left() - resting
            assertEquals("delta=$delta, resting=$resting", direction, delta.compareTo(0f))
            compose.mainClock.advanceTimeBy(300)
            assertEquals(resting, left(), 0.01f)
        }
        move(1) { tab.value = AppTab.Docs }
        move(-1) { tab.value = AppTab.Threads }
        val thread = AppRoute.Thread(ThreadKey("host", "chat"))
        move(1) { route.value = thread.also(stack::add) }
        move(1) { route.value = AppRoute.Plan("host", "plan").also(stack::add) }
        move(0) {
            stack.removeAt(1)
            route.value = thread
        }
        move(0) {
            stack.clear()
            route.value = null
        }
    }

    @Test
    fun reconnectingReplacesTheSubtitleUntilTheThreadIsLive() {
        val offline = mutableStateOf(true)
        compose.setContent {
            RiverPilotTheme {
                ThreadHeading(
                    thread,
                    HostState("host", "Computer", !offline.value, 0),
                    "Computer",
                    reconnecting =
                        if (offline.value) ThreadSyncStatus.Reconnecting("lost") else null,
                )
            }
        }
        val subtitle = compose.onNodeWithTag("thread-connection", useUnmergedTree = true)
        val heading = compose.onNodeWithTag("thread-heading")
        assertTrue(
            heading
                .fetchSemanticsNode()
                .boundsInRoot
                .contains(subtitle.fetchSemanticsNode().boundsInRoot.center)
        )
        compose.runOnIdle { offline.value = false }
        subtitle.assertDoesNotExist()
        compose.onNodeWithText("Computer", substring = true).assertIsDisplayed()
    }

    @Test
    fun headingAndRowAnnounceTheSameStateBadgesAndUnreadChanges() {
        val current =
            mutableStateOf(
                thread.copy(
                    unread = true,
                    status = ThreadStatus.Failed,
                    indicator =
                        ThreadIndicator(hold = "Review", privateThread = true, published = true),
                )
            )
        val live = mutableStateOf(true)
        val owner = HostState("host", "Computer", true, 0)
        val since = mutableStateOf<String?>(null)
        val waitingOn = mutableStateOf<ThreadWait?>(null)
        val now = mutableStateOf(14_999L)
        compose.setContent {
            RiverPilotTheme {
                CompositionLocalProvider(LocalDisplayTime provides now.value) {
                    Column {
                        ThreadHeading(
                            current.value,
                            owner,
                            null,
                            live.value,
                            silentSince = since.value,
                        )
                        ThreadRowView(
                            row.copy(thread = current.value),
                            0,
                            false,
                            live.value,
                            {},
                            {},
                            waitingOn = waitingOn.value,
                            silentSince = since.value,
                        )
                    }
                }
            }
        }
        fun check(status: String) {
            val heading = compose.onNodeWithTag("thread-heading").fetchSemanticsNode().config
            val sidebar = compose.onNodeWithTag("thread-review").fetchSemanticsNode().config
            val headingText =
                heading[SemanticsProperties.Text].joinToString() +
                    heading[SemanticsProperties.StateDescription]
            for (label in
                listOf(status, "Private thread", "Published to team", "Unread", "Hold: Review")) {
                assertTrue(headingText, headingText.contains(label))
                assertTrue(sidebar[SemanticsProperties.StateDescription].contains(label))
            }
        }
        check("Failed")
        compose.runOnIdle { current.value = current.value.copy(status = ThreadStatus.Delegating) }
        check("Waiting on threads")
        for (more in listOf(0, 1, 2)) {
            compose.runOnIdle { waitingOn.value = ThreadWait("Build 50%", more) }
            val sidebar = compose.onNodeWithTag("thread-review").fetchSemanticsNode().config
            val label = sidebar[SemanticsProperties.StateDescription].substringBefore(" · ")
            assertEquals("Waiting on Build 50%" + if (more == 0) "" else " + $more more", label)
        }
        val indicator = current.value.indicator
        for ((waiting, label) in
            listOf(
                WaitingFor(prs = listOf(35880)) to "Waiting to merge PR #35880",
                WaitingFor(prs = listOf(7, 41)) to "Waiting to merge PR #7, #41",
                WaitingFor(text = "the signed contract") to "Waiting for the signed contract",
                WaitingFor() to "Waiting",
            )) {
            compose.runOnIdle {
                current.value =
                    current.value.copy(
                        status = ThreadStatus.Idle,
                        indicator = indicator?.copy(openTask = true, waitingFor = waiting),
                    )
            }
            check(label)
        }
        compose.runOnIdle {
            waitingOn.value = ThreadWait("Build", 0)
            current.value =
                current.value.copy(
                    indicator = indicator?.copy(waitingFor = WaitingFor(thread = "build"))
                )
        }
        assertTrue(
            compose
                .onNodeWithTag("thread-review")
                .fetchSemanticsNode()
                .config[SemanticsProperties.StateDescription]
                .startsWith("Waiting on Build · ")
        )
        compose.runOnIdle {
            current.value = current.value.copy(status = ThreadStatus.Running, indicator = indicator)
            live.value = false
        }
        check("Offline")
        compose.runOnIdle {
            live.value = true
            since.value = java.time.Instant.EPOCH.toString()
        }
        check("Working")
        compose.runOnIdle { now.value = 15_000L }
        check("Computer not responding")
        compose.runOnIdle { since.value = null }
        check("Working")
    }

    @Test
    fun prBadgeCombinesAllChecksAndKeepsStalenessSeparateFromColor() {
        val pr =
            DashboardPR(
                "pr",
                "https://example.invalid/pr",
                1,
                thread.id,
                threadTitle = thread.title,
                title = thread.title,
                state = "OPEN",
                autoMerge = true,
                lastCheckedAt = "2026-01-01T00:00:00Z",
            )
        val now = mutableStateOf(java.time.Instant.parse(pr.lastCheckedAt).toEpochMilli() + 120_000)
        val failed = pr.copy(checks = "failed")
        val passing = pr.copy(checks = "passed", url = "https://example.invalid/other", number = 2)
        val checks = mutableStateOf(listOf(failed, passing))
        var badge: ThreadPRBadge? = null
        compose.setContent {
            CompositionLocalProvider(LocalDisplayTime provides now.value) {
                val value = threadPRBadge(checks.value, true)
                SideEffect { badge = value }
                ThreadBadges(value, 0)
            }
        }
        compose.onNodeWithText("2").assertIsDisplayed()
        assertEquals(CheckDot.Failed, badge?.dot)
        assertEquals(false, badge?.stale)
        compose.runOnIdle { checks.value = listOf(failed.copy(checks = "failing"), passing) }
        compose.runOnIdle {
            assertEquals(CheckDot.Failed, badge?.dot)
            now.value++
        }
        compose.runOnIdle {
            assertEquals(true, badge?.stale)
            checks.value = listOf(failed.copy(isDraft = true), passing)
        }
        compose.runOnIdle {
            assertEquals(CheckDot.Unknown, badge?.dot)
            checks.value = listOf(pr.copy(checks = "pending"), passing)
        }
        compose.runOnIdle {
            assertEquals(CheckDot.Pending, badge?.dot)
            checks.value = listOf(pr.copy(checks = "cancelled"))
        }
        compose.runOnIdle { assertEquals(CheckDot.Unknown, badge?.dot) }
    }

    @Test
    fun singleLineRowsKeepActivityAccessibleAndMoveBadgesBelowLargeText() {
        val title = "A long review title that wraps across several lines of the sidebar"
        val activity = "Reviewing the change"
        val scale = mutableFloatStateOf(1f)
        val pr =
            DashboardPR(
                "p",
                "https://example.invalid/p",
                12,
                thread.id,
                threadTitle = title,
                title = title,
                state = "open",
                autoMerge = false,
            )
        compose.setContent {
            CompositionLocalProvider(
                LocalDensity provides Density(LocalDensity.current.density, scale.floatValue)
            ) {
                RiverPilotTheme {
                    Box(Modifier.width(340.dp)) {
                        ThreadRowView(
                            row.copy(
                                thread = thread.copy(title = title, delegate = true, unread = true),
                                activity = activity,
                            ),
                            depth = 0,
                            showHost = false,
                            online = true,
                            onOpen = {},
                            onAction = {},
                            pullRequests = listOf(pr),
                            waiting = 12,
                        )
                    }
                }
            }
        }
        val button = compose.onNodeWithTag("thread-review")
        val state = button.fetchSemanticsNode().config[SemanticsProperties.StateDescription]
        assertTrue(state.contains(activity))
        assertTrue(state.contains("Chief of Staff"))
        assertTrue(state.contains("Unread"))
        assertTrue(state.contains("12 waiting"))
        assertTrue(state.contains("Pull request 12"))
        assertEquals(1, layout(title).lineCount)
        compose.onNodeWithText(activity, useUnmergedTree = true).assertDoesNotExist()
        val icon = compose.onNodeWithTag("thread-pr", useUnmergedTree = true)
        val count = compose.onNodeWithText("12", useUnmergedTree = true)
        val label = compose.onNodeWithText(title, useUnmergedTree = true)
        assertTrue(
            label.fetchSemanticsNode().boundsInRoot.right <=
                icon.fetchSemanticsNode().boundsInRoot.left
        )
        assertTrue(
            icon.fetchSemanticsNode().boundsInRoot.right <
                count.fetchSemanticsNode().boundsInRoot.left
        )
        compose.runOnIdle { scale.floatValue = 1.8f }
        assertTrue(layout(title).lineCount > 1)
        val prBounds = icon.assertIsDisplayed().fetchSemanticsNode().boundsInRoot
        val countBounds = count.assertIsDisplayed().fetchSemanticsNode().boundsInRoot
        val largeTitle = label.fetchSemanticsNode().boundsInRoot
        assertTrue(largeTitle.bottom <= prBounds.top)
        assertTrue(prBounds.right < countBounds.left)
        assertTrue(countBounds.right <= button.fetchSemanticsNode().boundsInRoot.right)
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
            38f,
            (title.left - bounds.left) / compose.density.density,
            1f,
        )
        assertEquals(
            "Time inset in dp",
            14f,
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
