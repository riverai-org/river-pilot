package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.AppRoute
import ai.river.pilot.AppTab
import ai.river.pilot.PairingPreferences
import ai.river.pilot.kit.AccountLimitWindow
import ai.river.pilot.kit.BriefDetail
import ai.river.pilot.kit.BriefSummary
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DashboardPR
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DocRef
import ai.river.pilot.kit.HostInfo
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.MobileDashboard
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.PlanDetail
import ai.river.pilot.kit.PlanSummary
import ai.river.pilot.kit.ProviderLimits
import ai.river.pilot.kit.QueuedMessage
import ai.river.pilot.kit.RelayTransport
import ai.river.pilot.kit.RelayUpdate
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.toJson
import android.app.Application
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertContentDescriptionContains
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.dp
import java.io.IOException
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class DocsParityScreenTest {
    @get:Rule val compose = createComposeRule()
    private val relay = DocsRelay()
    private lateinit var model: AppModel

    private class DocsRelay : RelayTransport {
        override val url = "fixture"
        override val updates = Channel<RelayUpdate>(Channel.UNLIMITED)
        override val hostConnections = MutableStateFlow(emptyMap<String, ConnectionState>())
        override val openUpdate = RelayUpdate.State(ConnectionState.Open)
        val computers = listOf(HostInfo("a", "Desk", 1, "1"), HostInfo("b", "Laptop", 1, "1"))
        var failList = false
        var failRead = false
        var plainTitle = "Report b"
        var deskRemaining = 72
        val calls = CopyOnWriteArrayList<Pair<String, String>>()

        override suspend fun start() {
            updates.send(openUpdate)
            updates.send(RelayUpdate.Hosts(computers))
        }

        override suspend fun close() {
            updates.close()
        }

        override suspend fun networkSwitched() = false

        override suspend fun reconnectNow(fresh: Boolean) = false

        override suspend fun call(host: String, name: String, args: JsonElement): JsonElement {
            calls += host to name
            val id = args.jsonObject["id"]?.jsonPrimitive?.content
            return when (name) {
                "snapshot" -> {
                    val threads =
                        listOf("waiting", "queued", "idle").map { thread ->
                            RiverPilotThread(
                                thread,
                                thread,
                                "",
                                "",
                                Placement.Active,
                                status =
                                    if (thread == "waiting") ThreadStatus.Waiting
                                    else ThreadStatus.Idle,
                                unread = false,
                            )
                        }
                    Snapshot(
                            threads,
                            emptyList(),
                            listOf(QueuedMessage("q", "queued", "later", "queued")),
                            emptyMap(),
                            capabilities =
                                Capabilities(
                                    documents = true,
                                    buildPlan = true,
                                    dashboard = true,
                                    accountLimits = true,
                                ),
                        )
                        .toJson()
                }
                "account_limits" -> {
                    val window = AccountLimitWindow("5h", if (host == "a") deskRemaining else 35)
                    mapOf("providers" to listOf(ProviderLimits("Hosted", listOf(window)))).toJson()
                }
                "dashboard" -> {
                    val number = if (host == "a") 1 else 2
                    val pr =
                        DashboardPR(
                            "change-$host",
                            "https://github.com/team/project/pull/$number",
                            number,
                            "idle",
                            threadTitle = "Review",
                            title = "Change $host",
                            state = "open",
                            autoMerge = false,
                        )
                    MobileDashboard(
                            listOf(pr),
                            emptyList(),
                            totalPRs = 1,
                            moreHistory = false,
                            truncated = false,
                        )
                        .toJson()
                }
                "plans" -> {
                    if (failList && host == "b") throw IOException("private failure")
                    listOf(
                            PlanSummary(
                                "p$host",
                                "Plan $host",
                                revision = if (host == "a") 3.0 else 2.0,
                                at = "2025-01-01T10:00:00Z",
                            )
                        )
                        .toJson()
                }
                "plan" ->
                    PlanDetail(
                            checkNotNull(id),
                            "Plan $host",
                            text = "Plan on $host",
                            state = "active",
                            revision = 2,
                            threadId = id,
                            at = if (id == "waiting") "2025-01-01T10:00:00Z" else null,
                        )
                        .toJson()
                "read_brief" -> {
                    if (id == null)
                        listOf(BriefSummary("r$host", "Report $host", revision = 1.0)).toJson()
                    else {
                        check(id == "r$host")
                        if (failRead) throw IOException("private failure")
                        BriefDetail(
                                id,
                                if (host == "b") plainTitle else "Report $host",
                                text = "Read from $host",
                                revision = 1.0,
                                threadId = "idle",
                                at = "2025-01-01T10:00:00Z",
                                html = if (host == "a") "<h2>Comparison</h2>" else null,
                            )
                            .toJson()
                    }
                }
                else -> JsonObject(emptyMap())
            }
        }
    }

    private fun start(
        scoped: String? = null,
        plan: String? = null,
        tab: AppTab = AppTab.Docs,
        selected: String = ThreadGrouping.ALL_HOSTS,
    ) {
        val app = RuntimeEnvironment.getApplication() as Application
        PairingPreferences(app)
            .saveAll(
                relay.computers.map { host ->
                    DirectPairing(
                        null,
                        RiverPilotAddress.Iroh(
                            host.id.repeat(64),
                            listOf("https://relay.invalid/"),
                            Lookup.Public,
                            emptyList(),
                        ),
                        host.id,
                        host.name,
                        "test-${host.id}",
                    )
                }
            )
        model = AppModel(app, relayClient = relay, routes = { error("No live routes") })
        model.chooseOrderingHost(selected)
        model.select(tab)
        if (plan != null) model.openPlan("a", plan)
        compose.runOnUiThread { model.store.start() }
        compose.setContent {
            RiverPilotTheme {
                if (scoped != null) DocsScreen(model, 16.dp, hostId = scoped) else RootScreen(model)
            }
        }
    }

    private fun waitFor(tag: String) {
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            compose.onAllNodes(hasTestTag(tag)).fetchSemanticsNodes().isNotEmpty()
        }
    }

    @After
    fun close() {
        if (::model.isInitialized) runBlocking { model.close() }
    }

    @Test
    fun refreshAndAccountChangeReplaceOnlyTheOpenComputersUsage() {
        start(selected = "b")
        waitFor("plan-pb")
        compose.onNodeWithTag("settings").performClick()
        compose.onNodeWithTag("settings-computer-a").performClick()
        fun awaitReading(percent: Int) {
            compose.waitUntil(10_000) {
                ShadowLooper.idleMainLooper()
                compose.onAllNodes(hasText("$percent% left")).fetchSemanticsNodes().isNotEmpty()
            }
        }
        awaitReading(72)
        val laptopSnapshots = relay.calls.count { it == "b" to "snapshot" }
        relay.deskRemaining = 63
        compose.onNodeWithTag("settings-computer-refresh").performClick()
        awaitReading(63)
        compose.onNodeWithText("72% left").assertDoesNotExist()
        relay.deskRemaining = 98
        relay.updates.trySend(
            RelayUpdate.Event("a", "river-pilot-limits-changed", JsonObject(emptyMap()))
        )
        awaitReading(98)
        compose.onNodeWithText("63% left").assertDoesNotExist()
        assertEquals(laptopSnapshots, relay.calls.count { it == "b" to "snapshot" })
        assertEquals(
            List(3) { "a" },
            relay.calls.filter { it.second == "account_limits" }.map { it.first },
        )
        assertEquals("b", model.orderingHost)
    }

    @Test
    fun oneComputerSelectionScopesEveryTabButNotUsageInSettings() {
        start(selected = "a")
        waitFor("plan-pa")
        val picker = compose.onNodeWithTag("sidebar-host")
        val left = compose.onNodeWithTag("settings").fetchSemanticsNode().boundsInRoot.left
        fun visit(tab: AppTab, name: String) {
            compose.onNodeWithTag("tab-${tab.name}").performClick()
            val status = compose.onNodeWithTag("settings").fetchSemanticsNode().boundsInRoot
            assertEquals(left, status.left)
            picker.assertTextContains(name)
            assertTrue(status.right <= picker.fetchSemanticsNode().boundsInRoot.left)
        }
        picker.assertTextContains("Desk")
        compose.onNodeWithTag("plan-pb").assertDoesNotExist()
        visit(AppTab.PullRequests, "Desk")
        waitFor("pr-change-a")
        compose.onNodeWithTag("pr-change-b").assertDoesNotExist()
        picker.performClick()
        compose.onNodeWithTag("sidebar-host-b").performClick()
        waitFor("pr-change-b")
        compose.onNodeWithTag("pr-change-a").assertDoesNotExist()
        visit(AppTab.Search, "Laptop")
        compose.onNodeWithTag("search-open").performClick()
        compose.onNodeWithTag("search-field").performTextReplacement("Change")
        waitFor("pr-change-b")
        compose.onNodeWithTag("pr-change-a").assertDoesNotExist()
        visit(AppTab.Threads, "Laptop")
        visit(AppTab.Docs, "Laptop")
        waitFor("plan-pb")
        compose.onNodeWithTag("plan-pa").assertDoesNotExist()
        compose.onNodeWithTag("settings").performClick()
        compose.onNodeWithTag("settings-computer-b").assertIsDisplayed()
        assertTrue(relay.calls.none { it.second == "account_limits" })
        compose.onNodeWithTag("settings-computer-a").performClick()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            compose.onAllNodes(hasText("72% left")).fetchSemanticsNodes().isNotEmpty()
        }
        assertEquals(
            listOf("a" to "account_limits"),
            relay.calls.filter { it.second == "account_limits" },
        )
        assertEquals("b", model.orderingHost)
        compose.onNodeWithTag("settings-back").performClick()
        compose.onNodeWithTag("settings-back").performClick()
        picker.assertTextContains("Laptop")
        compose.onNodeWithTag("plan-pb").assertIsDisplayed()
        compose.onNodeWithTag("plan-pa").assertDoesNotExist()
        picker.performClick()
        compose.onNodeWithTag("sidebar-host-a").performClick()
        waitFor("plan-pa")
        visit(AppTab.PullRequests, "Desk")
        waitFor("pr-change-a")
        compose.onNodeWithTag("tab-Search").performClick()
        picker.assertDoesNotExist()
        compose.onNodeWithTag("search-field").assertTextContains("Change")
        waitFor("pr-change-a")
        compose.onNodeWithTag("pr-change-b").assertDoesNotExist()
        compose.onNodeWithTag("search-close").performClick()
        picker.assertTextContains("Desk")
        visit(AppTab.Threads, "Desk")
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("sidebar-computers").performScrollTo().performClick()
        compose.onNodeWithTag("sidebar-host-all").performClick()
        visit(AppTab.Docs, "All computers")
        waitFor("plan-pa")
        waitFor("plan-pb")
        visit(AppTab.PullRequests, "All computers")
        waitFor("pr-change-a")
        waitFor("pr-change-b")
    }

    @Test
    fun multipleComputersRetryIndependentlyAndSelectionKeepsTheRightRoute() {
        relay.failList = true
        start()
        waitFor("docs-error")
        waitFor("plan-pa")
        compose.onNodeWithTag("plan-pa").assertContentDescriptionContains("Desk", substring = true)
        compose.onNodeWithText("private failure", substring = true).assertDoesNotExist()
        relay.failList = false
        compose.onNodeWithTag("docs-error").performClick()
        waitFor("plan-pb")
        compose
            .onNodeWithTag("plan-pb")
            .assertContentDescriptionContains("Laptop", substring = true)
        compose.onNodeWithTag("sidebar-host").performClick()
        compose.onNodeWithTag("sidebar-host-b").performClick()
        compose.onNodeWithTag("plan-pa").assertDoesNotExist()
        compose.onNodeWithTag("plan-pb").performClick()
        assertEquals(AppRoute.Plan("b", "pb"), model.currentRoute)
        waitFor("plan-detail")
        compose.onNodeWithText("Plan on b").assertIsDisplayed()
        compose
            .onNodeWithTag("plan-source")
            .assertTextContains("Laptop · Updated", substring = true)
        compose.onNodeWithTag("doc-back").performClick()
        compose.onNodeWithTag("sidebar-host").performClick()
        compose.onNodeWithTag("sidebar-host-all").performClick()
        compose.onNodeWithTag("plan-pa").assertIsDisplayed()
        assertEquals(ThreadGrouping.ALL_HOSTS, model.orderingHost)
    }

    @Test
    fun chatScopeNeverAsksTheOtherComputer() {
        start(scoped = "b", selected = "a")
        waitFor("plan-pb")
        compose.onNodeWithTag("sidebar-host").assertDoesNotExist()
        compose.onNodeWithTag("docs-briefs").performClick()
        compose.onNodeWithTag("brief-rb").performClick()
        assertEquals(AppRoute.Brief("b", "rb"), model.currentRoute)
        assertTrue(
            relay.calls.none { (host, name) ->
                host == "a" && name in setOf("plans", "plan", "read_brief")
            }
        )
    }

    @Test
    fun aFilteredListWithoutTheRequestedBriefStillOpensItWithoutPaging() {
        start()
        waitFor("plan-pa")
        compose.runOnIdle { model.openBrief("a", "ra", listOf(DocRef("b", "rb"))) }
        waitFor("brief-detail")
        assertEquals(DocRef("a", "ra"), (model.currentRoute as AppRoute.Brief).ref)
        compose.onNodeWithTag("brief-next").assertDoesNotExist()
        compose.onNodeWithTag("brief-previous").assertDoesNotExist()
    }

    @Test
    fun forgettingAnotherComputerPrunesItsPagesAndInvalidatesOldPagerCallbacks() {
        start()
        waitFor("plan-pa")
        waitFor("plan-pb")
        compose.onNodeWithTag("docs-briefs").performClick()
        compose.onNodeWithTag("brief-ra").performClick()
        waitFor("brief-next")
        compose.runOnIdle {
            val previous = model.currentRoute as AppRoute.Brief
            val cached = checkNotNull(previous.lastRead)
            model.forget("b")
            model.pageBrief(previous, 1)
            val current = model.currentRoute as AppRoute.Brief
            assertEquals("a", current.pages.single().host)
            assertTrue(current.lastRead === cached)
        }
        compose.onNodeWithTag("brief-next").assertDoesNotExist()
        compose.onNodeWithTag("doc-back").performClick()
        assertEquals(null, model.currentRoute)
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun pageTurnsSlideOnlyTheBodyAndReverseDirectionWithoutPushingHistory() {
        relay.plainTitle =
            "A much longer document title that wraps to three lines on this phone. ".repeat(2)
        start()
        waitFor("plan-pa")
        waitFor("plan-pb")
        compose.onNodeWithTag("docs-briefs").performClick()
        compose.onNodeWithTag("brief-ra").performClick()
        waitFor("brief-detail")
        fun bounds(tag: String) = compose.onNodeWithTag(tag).fetchSemanticsNode().boundsInRoot
        val resting = bounds("document-body")
        val badge = compose.onNodeWithText("1 of 2").fetchSemanticsNode().boundsInRoot
        val controls = listOf("doc-back", "brief-previous", "brief-next").associateWith(::bounds)
        compose.mainClock.autoAdvance = false
        try {
            for ((tag, id) in listOf("brief-next" to "rb", "brief-previous" to "ra")) {
                compose.onNodeWithTag(tag).performClick()
                compose.mainClock.advanceTimeBy(96)
                assertEquals(id, (model.currentRoute as AppRoute.Brief).id)
                for ((control, before) in controls) assertEquals(before, bounds(control))
                val count = if (id == "rb") "2 of 2" else "1 of 2"
                assertEquals(badge, compose.onNodeWithText(count).fetchSemanticsNode().boundsInRoot)
                val moving = bounds("document-body")
                if (tag == "brief-next") assertTrue("Next: $moving", moving.left > resting.left)
                else assertTrue("Previous: $moving", moving.right < resting.right)
                compose.mainClock.advanceTimeBy(300)
                assertEquals(resting, bounds("document-body"))
                assertEquals(badge, compose.onNodeWithText(count).fetchSemanticsNode().boundsInRoot)
            }
        } finally {
            compose.mainClock.autoAdvance = true
        }
        compose.onNodeWithTag("doc-back").performClick()
        compose.onNodeWithTag("docs-grid").assertIsDisplayed()
    }

    @Test
    fun readAcrossComputersInTheOriginalUnreadOrderWithoutStackingPages() {
        start()
        waitFor("plan-pa")
        waitFor("plan-pb")
        compose.onNodeWithTag("docs-briefs").performClick()
        compose.onNodeWithTag("brief-filter-Unread").performClick()
        compose.onNodeWithTag("brief-ra").performClick()
        waitFor("brief-detail")
        compose.onNodeWithTag("brief-previous").assertIsNotEnabled()
        compose.onNodeWithText("1 of 2").assertIsDisplayed()
        compose.waitUntil(10_000) {
            compose
                .onAllNodes(androidx.compose.ui.test.hasText("Comparison"))
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        compose.onNodeWithText("Markdown").performClick()
        compose.onNodeWithText("Read from a").assertIsDisplayed()
        compose.runOnIdle { model.restoreNavigation(model.saveNavigation()) }
        compose.onNodeWithTag("brief-owner").performClick()
        relay.failRead = true
        compose.runOnIdle { model.back() }
        compose.waitUntil(10_000) {
            compose
                .onAllNodes(androidx.compose.ui.test.hasText("Read from a"))
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        compose.onNodeWithText("Read from a").assertIsDisplayed()
        relay.failRead = false
        compose.onNodeWithTag("brief-next").performClick()
        waitFor("brief-detail")
        compose
            .onNodeWithTag("brief-source")
            .assertTextContains("Laptop · Updated", substring = true)
        compose.onNodeWithText("Read from b").assertIsDisplayed()
        compose.onNodeWithTag("brief-next").assertIsNotEnabled()
        compose.onNodeWithText("2 of 2").assertIsDisplayed()
        compose.onNodeWithTag("brief-previous").performClick()
        waitFor("brief-detail")
        compose.onNodeWithTag("brief-owner").performClick()
        assertEquals(AppRoute.Thread(ai.river.pilot.kit.ThreadKey("a", "idle")), model.currentRoute)
        compose.runOnIdle { model.back() }
        compose.onNodeWithTag("doc-back").performClick()
        assertEquals(null, model.currentRoute)
        compose.onNodeWithTag("brief-filter-Unread").assertTextContains("Unread 0")
    }

    @Test
    fun filtersAndBadgeTrackReadArchiveAndFailedOpens() {
        start(tab = AppTab.Threads)
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.docs.hosts.value.values.count { it.loaded } == 2
        }
        compose.onNodeWithTag("docs-unread", useUnmergedTree = true).assertIsDisplayed()
        assertTrue(relay.calls.none { it.second == "plan" })
        compose.onNodeWithTag("tab-Docs").performClick()
        waitFor("plan-pa")
        waitFor("plan-pb")
        compose.onNodeWithTag("docs-briefs").performClick()
        compose.onNodeWithTag("brief-filter-Unread").assertTextContains("Unread 2").performClick()
        compose.onNodeWithTag("docs-unread", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithTag("brief-actions-a|ra").performClick()
        compose.onNodeWithText("Archive").performClick()
        compose.onNodeWithTag("brief-ra").assertDoesNotExist()
        compose.runOnIdle { model.chooseOrderingHost("a") }
        compose.onNodeWithTag("docs-unread", useUnmergedTree = true).assertDoesNotExist()
        compose.runOnIdle { model.chooseOrderingHost(ThreadGrouping.ALL_HOSTS) }
        compose.onNodeWithTag("docs-unread", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithTag("brief-filter-Archived").assertTextContains("Archived 1")
        relay.failRead = true
        compose.onNodeWithTag("brief-rb").performClick()
        waitFor("doc-detail-error")
        compose.onNodeWithTag("doc-back").performClick()
        compose.onNodeWithTag("brief-filter-Unread").assertTextContains("Unread 1")
        relay.failRead = false
        compose.onNodeWithTag("brief-rb").performClick()
        waitFor("brief-detail")
        compose.onNodeWithText("Read from b").assertIsDisplayed()
        assertEquals(listOf(DocRef("b", "rb")), (model.currentRoute as AppRoute.Brief).pages)
        compose.onNodeWithTag("doc-back").performClick()
        compose.onNodeWithTag("brief-filter-Unread").assertTextContains("Unread 0")
        compose.onNodeWithTag("docs-unread", useUnmergedTree = true).assertDoesNotExist()
        compose.onNodeWithTag("brief-filter-All").performClick()
        compose.onNodeWithTag("brief-actions-b|rb").performClick()
        compose.onNodeWithText("Mark as unread").performClick()
        compose.onNodeWithTag("docs-unread", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithTag("brief-actions-b|rb").performClick()
        compose.onNodeWithText("Mark as read").performClick()
        compose.onNodeWithTag("brief-filter-Archived").performClick()
        compose.onNodeWithTag("brief-actions-a|ra").performClick()
        compose.onNodeWithText("Unarchive").performClick()
        compose.onNodeWithTag("brief-filter-Unread").assertTextContains("Unread 1").performClick()
        compose.onNodeWithTag("brief-ra").assertIsDisplayed()
        compose.onNodeWithTag("brief-rb").assertDoesNotExist()
    }

    @Test
    fun waitingPlanShowsItsOwnTimestampAndLinksOnlyToTheOwningComputer() {
        start(plan = "waiting")
        waitFor("plan-build")
        compose.onNodeWithTag("plan-build").assertIsNotEnabled()
        compose
            .onNodeWithTag("plan-source")
            .assertTextContains("Revision 2 · Desk · Updated", substring = true)
        compose
            .onNodeWithTag("plan-owner")
            .assertTextContains("Owner thread: waiting")
            .performClick()
        assertEquals(AppRoute.Thread(ThreadKey("a", "waiting")), model.currentRoute)
        assertTrue(relay.calls.none { it.second == "build_plan" })
    }

    @Test
    fun olderDetailDoesNotInheritANewerCardsTimestampOrInventAnOwnerLink() {
        start()
        waitFor("plan-pa")
        compose.onNodeWithTag("plan-pa").performClick()
        waitFor("plan-detail")
        val title = compose.onNodeWithText("Plan a").assertIsDisplayed().fetchSemanticsNode()
        assertTrue(title.config.contains(SemanticsProperties.Heading))
        val back = compose.onNodeWithTag("doc-back").fetchSemanticsNode().boundsInRoot
        assertTrue(back.right <= title.boundsInRoot.left)
        assertEquals(back.center.y, title.boundsInRoot.center.y, 1f)
        assertTrue(
            title.boundsInRoot.bottom <=
                compose.onNodeWithTag("plan-detail").fetchSemanticsNode().boundsInRoot.top
        )
        compose.onNodeWithTag("plan-source").assertTextContains("Revision 2 · Desk")
        compose.onNodeWithTag("plan-owner").assertDoesNotExist()
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Config(qualifiers = "w320dp-h800dp")
    fun pagedPlainBriefLimitsLongTitlesToThreeLinesWithoutCrowdingControls() {
        relay.plainTitle =
            "A long report about how to reproduce the change across two computers. "
                .repeat(3)
                .trim()
        start()
        waitFor("plan-pb")
        waitFor("plan-pa")
        compose.onNodeWithTag("docs-briefs").performClick()
        compose.onNodeWithTag("brief-rb").performClick()
        waitFor("brief-detail")
        fun target(tag: String) =
            compose.onNodeWithTag(tag).assertIsDisplayed().getUnclippedBoundsInRoot().also {
                assertTrue(it.right - it.left >= 48.dp && it.bottom - it.top >= 48.dp)
            }
        val back = target("doc-back")
        val previous = target("brief-previous")
        val next = target("brief-next")
        assertTrue(back.right <= previous.left)
        assertEquals(back.top, previous.top)
        assertEquals(previous.right, next.left)
        assertEquals(previous.top, next.top)
        val heading = compose.onNodeWithText(relay.plainTitle).assertIsDisplayed()
        val layouts = mutableListOf<TextLayoutResult>()
        heading.performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
        assertEquals(3, layouts.single().lineCount)
        assertTrue(layouts.single().isLineEllipsized(2))
        val title = heading.fetchSemanticsNode()
        assertTrue(title.config.contains(SemanticsProperties.Heading))
        val titleBounds = heading.getUnclippedBoundsInRoot()
        assertTrue(titleBounds.left >= back.right && titleBounds.right <= previous.left)
        assertTrue(titleBounds.top < back.bottom && titleBounds.bottom > back.top)
        assertTrue(
            title.boundsInRoot.bottom <=
                compose.onNodeWithTag("brief-detail").fetchSemanticsNode().boundsInRoot.top
        )
        assertTrue(
            title.boundsInRoot.bottom <=
                compose.onNodeWithTag("brief-owner").fetchSemanticsNode().boundsInRoot.top
        )
        val badge = compose.onNodeWithText("2 of 2").assertIsDisplayed().getUnclippedBoundsInRoot()
        val owner = compose.onNodeWithTag("brief-owner").getUnclippedBoundsInRoot()
        assertTrue(badge.top >= next.bottom && badge.left >= owner.right)
        assertTrue(badge.top < owner.bottom && badge.bottom > owner.top)
        compose.onNodeWithTag("brief-next").assertIsNotEnabled()
        compose.onNodeWithTag("brief-previous").performClick()
        assertEquals("ra", (model.currentRoute as AppRoute.Brief).id)
    }

    @Test
    fun buildExplainsWaitingAndQueuedOwnersButEnablesAnIdleOwner() {
        start(plan = "waiting")
        waitFor("plan-build")
        compose.onNodeWithTag("plan-build").assertIsNotEnabled()
        compose.onNodeWithTag("plan-build-caption").assertTextContains("waiting", substring = true)
        compose.runOnUiThread { model.openPlan("a", "queued") }
        waitFor("plan-build")
        compose.onNodeWithTag("plan-build").assertIsNotEnabled()
        compose.onNodeWithTag("plan-build-caption").assertTextContains("queued", substring = true)
        compose.runOnUiThread { model.openPlan("a", "idle") }
        waitFor("plan-build")
        compose.onNodeWithTag("plan-build").assertIsEnabled()
        assertTrue(relay.calls.none { it.second == "build_plan" })
    }
}
