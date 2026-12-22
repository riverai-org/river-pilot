package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.AppRoute
import ai.river.pilot.PairingPreferences
import ai.river.pilot.kit.BriefSummary
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.DashboardPR
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.HistoryEntry
import ai.river.pilot.kit.MobileDashboard
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.PlanSummary
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.WebSocketConnection
import ai.river.pilot.kit.toJson
import android.app.Application
import androidx.compose.ui.test.assertContentDescriptionContains
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertIsNotFocused
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performImeAction
import androidx.compose.ui.test.performTextReplacement
import java.time.Instant
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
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
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h1050dp")
class SearchParityJourneyTest {
    @get:Rule val compose = createComposeRule()
    private val mac = "11111111-1111-4111-8111-111111111111"
    private val vm = "22222222-2222-4222-8222-222222222222"
    private val reads = CopyOnWriteArrayList<Pair<String, String>>()
    private lateinit var model: AppModel
    private lateinit var relay: RelayClient
    private val updated = Instant.now().toString()
    private val historyText =
        "A longer explanation of the reviewed changes and the remaining work. ".repeat(3).trim()
    @Volatile private var holdMac = false
    @Volatile private var failMac = false
    @Volatile private var delayed: JsonObject? = null

    // Both computers use the same thread and document IDs, but different titles and revisions.
    private inner class Socket : WebSocketConnection {
        val incoming = Channel<String>(Channel.UNLIMITED)

        init {
            incoming.trySend(
                """{"type":"hosts","hosts":[{"id":"$mac","name":"Studio Mac","protocol":1,"version":"1.0"},{"id":"$vm","name":"Build VM","protocol":1,"version":"1.0"}]}"""
            )
        }

        override suspend fun send(text: String) {
            val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
            val host = frame.getValue("host").jsonPrimitive.content
            val call = frame.getValue("call").jsonPrimitive.content
            if (call == "plans" && host == mac && holdMac) {
                delayed = frame
                return
            }
            reply(frame)
        }

        fun reply(frame: JsonObject) {
            val host = frame.getValue("host").jsonPrimitive.content
            val call = frame.getValue("call").jsonPrimitive.content
            val args = frame.getValue("args").jsonObject
            val owner = if (host == vm) "Restart" else "Training"
            val thread =
                RiverPilotThread(
                    "t",
                    owner,
                    "/repo/workspace",
                    "",
                    Placement.Active,
                    status = ThreadStatus.Idle,
                    unread = false,
                )
            val pr =
                DashboardPR(
                    "pr",
                    "https://github.com/team/project/pull/128",
                    128,
                    "t",
                    threadTitle = owner,
                    title = "Checkpoints",
                    state = "open",
                    autoMerge = false,
                )
            val revision = if (host == vm) 7 else 3
            val result =
                when (call) {
                    "snapshot" ->
                        Snapshot(
                                listOf(thread),
                                emptyList(),
                                emptyList(),
                                emptyMap(),
                                capabilities = Capabilities(documents = true, dashboard = true),
                            )
                            .toJson()
                    "dashboard" ->
                        MobileDashboard(
                                if (host == vm) listOf(pr) else emptyList(),
                                if (host == vm)
                                    listOf(
                                        HistoryEntry(
                                            "h",
                                            "t",
                                            threadTitle = "Review",
                                            at = updated,
                                            kind = "result",
                                            text = historyText,
                                        )
                                    )
                                else emptyList(),
                                totalPRs = if (host == vm) 1 else 0,
                                moreHistory = false,
                                truncated = false,
                            )
                            .toJson()
                    "plans" ->
                        listOf(
                                PlanSummary(
                                    "p",
                                    "Run again",
                                    threadId = "t",
                                    revision = revision.toDouble(),
                                )
                            )
                            .toJson()
                    "read_brief",
                    "plan" ->
                        if ("id" in args) {
                            val id = args.getValue("id").jsonPrimitive.content
                            reads.add(host to id)
                            buildJsonObject {
                                put("id", id)
                                put("title", "$owner reader")
                                put("text", "Document body")
                                put("revision", revision)
                            }
                        } else {
                            val brief =
                                BriefSummary(
                                    "b",
                                    "Loss explained",
                                    summary = "One shard lagged",
                                    threadId = "t",
                                    at = updated,
                                )
                            buildJsonObject { put("briefs", listOf(brief).toJson()) }
                        }
                    else -> buildJsonObject {}
                }
            incoming.trySend(
                buildJsonObject {
                        put("host", host)
                        put("id", frame.getValue("id"))
                        if (call == "plans" && host == mac && failMac) {
                            put("type", "error")
                            put("error", "Fixture unavailable")
                        } else {
                            put("type", "result")
                            put("result", result)
                        }
                    }
                    .toString()
            )
        }

        override suspend fun receive(): String = incoming.receive()

        override suspend fun ping() = Unit

        override fun close() {
            incoming.close()
        }
    }

    private val socket = Socket()

    private fun settled(check: () -> Boolean) =
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            check()
        }

    // Set the relay behavior before the dock can preload brief lists for its badge.
    private fun connect() {
        val app = RuntimeEnvironment.getApplication() as Application
        val url = "wss://fixture.invalid/client"
        PairingPreferences(app).save(DirectPairing(url, ByteArray(32), mac, "Studio Mac", "phone"))
        relay = RelayClient(url, { socket }, Dispatchers.Default.limitedParallelism(1))
        compose.runOnUiThread {
            model = AppModel(app, relay)
            model.store.start()
        }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        settled { model.store.hosts.value.count { it.hasCurrentSnapshot } == 2 }
    }

    @After
    fun disconnect() = runBlocking {
        model.close()
        relay.close()
    }

    private fun query(text: String) =
        compose.onNodeWithTag("search-field").performTextReplacement(text)

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun searchShowsScopeInTheFieldAndHistoryUsesTheWidthBelowTheTimestamp() {
        connect()
        compose.onNodeWithTag("tab-Search").performClick()
        settled { compose.onAllNodes(hasText(historyText)).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithText("Search").assertDoesNotExist()
        compose.onNodeWithTag("search-field").assertDoesNotExist()
        val button = compose.onNodeWithTag("search-open").assertIsDisplayed()
        val leading = compose.onNodeWithTag("settings").fetchSemanticsNode().boundsInRoot
        val picker = compose.onNodeWithTag("sidebar-host").fetchSemanticsNode().boundsInRoot
        val closed = button.fetchSemanticsNode().boundsInRoot
        assertTrue(closed.left >= picker.right)
        val historyTop = compose.onNodeWithText(historyText).fetchSemanticsNode().boundsInRoot.top
        button.performClick()
        val field = compose.onNodeWithTag("search-field").fetchSemanticsNode().boundsInRoot
        compose.onNodeWithTag("sidebar-host").assertDoesNotExist()
        compose.onNodeWithTag("settings").assertDoesNotExist()
        assertEquals(leading.left, field.left, 1f)
        assertEquals(closed.right, field.right, 1f)
        assertEquals(closed.center.y, field.center.y, 1f)
        assertEquals(
            historyTop,
            compose.onNodeWithText(historyText).fetchSemanticsNode().boundsInRoot.top,
            1f,
        )
        compose
            .onNodeWithTag("search-field")
            .assertIsFocused()
            .assertContentDescriptionContains("briefs, plans", substring = true)
        fun bounds(text: String) =
            compose.onNodeWithText(text, useUnmergedTree = true).fetchSemanticsNode().boundsInRoot
        val stamp = bounds("now")
        val preview = bounds(historyText)
        assertTrue(preview.top >= stamp.bottom)
        assertTrue(
            "Preview $preview should use the space below $stamp",
            preview.right >= stamp.right,
        )
        compose.onNodeWithText(historyText).performClick()
        assertEquals(vm, model.route?.host)
    }

    @Test
    fun closeClearsTheQueryAndRestoresHistoryAndComputerPicker() {
        connect()
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithTag("search-open").performClick()
        val field = compose.onNodeWithTag("search-field")
        query("loss")
        field.assertIsFocused().performImeAction()
        field.assertIsNotFocused()
        compose.onNodeWithTag("search-close").performClick()
        field.assertDoesNotExist()
        settled { compose.onAllNodes(hasText(historyText)).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithTag("sidebar-host").assertIsDisplayed()
        compose.onNodeWithTag("search-open").performClick()
        field.assertIsFocused().assertTextContains("")
        compose.onNodeWithTag("search-results").assertDoesNotExist()
        compose.onNodeWithTag("search-close").assertIsDisplayed().performClick()
        field.assertDoesNotExist()
    }

    @Test
    fun coldSearchShowsTheFastHostsSnippetAndOpensTheChosenBrief() {
        holdMac = true
        connect()
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithTag("search-open").performClick()
        query("shard")
        val vmResult = hasText("Loss explained") and hasText("Build VM · Restart")
        settled {
            delayed != null && compose.onAllNodes(vmResult).fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNode(vmResult).assertTextContains("One shard lagged").assertTextContains("now")
        holdMac = false
        socket.reply(checkNotNull(delayed))
        settled { compose.onAllNodes(hasText("Loss explained")).fetchSemanticsNodes().size == 2 }
        assertEquals(emptyList<Pair<String, String>>(), reads)
        query("loss")
        compose
            .onNode(hasText("Loss explained") and hasText("Studio Mac · Training"))
            .performClick()
        settled {
            compose.onAllNodes(hasText("Training reader")).fetchSemanticsNodes().isNotEmpty()
        }
        assertEquals(AppRoute.Brief(mac, "b"), model.currentRoute)
        assertEquals(listOf(mac to "b"), reads)
        compose.onNodeWithTag("doc-back").performClick()
        compose.onNodeWithTag("search-field").assertTextContains("loss")
    }

    @Test
    fun failedDocumentListOffersTargetedRetryWithoutClearingTheQuery() {
        failMac = true
        connect()
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithTag("search-open").performClick()
        query("loss")
        settled { model.docs.state(mac).error != null && mac in model.dashboard.snapshots.value }
        compose.onNodeWithTag("search-retry-docs/$mac").assertIsDisplayed()
        failMac = false
        compose.onNodeWithTag("search-retry-docs/$mac").performClick()
        settled { compose.onAllNodes(hasText("Loss explained")).fetchSemanticsNodes().size == 2 }
        compose.onNodeWithTag("search-field").assertTextContains("loss")
        compose.onNodeWithTag("search-retry-docs/$mac").assertDoesNotExist()
    }

    @Test
    fun aFailedListDoesNotHideAnotherComputersResultsAndResyncUsesTheCurrentQuery() {
        failMac = true
        connect()
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithTag("search-open").performClick()
        query("loss")
        settled {
            model.docs.state(mac).error != null &&
                compose.onAllNodes(hasText("Loss explained")).fetchSemanticsNodes().size == 1
        }
        compose.onNodeWithText("Loss explained").assertTextContains("Build VM · Restart")
        failMac = false
        compose.runOnIdle { model.store.resync(mac) }
        settled { compose.onAllNodes(hasText("Loss explained")).fetchSemanticsNodes().size == 2 }
        compose.runOnIdle { model.docs.forget(vm) }
        settled { compose.onAllNodes(hasText("Loss explained")).fetchSemanticsNodes().size == 1 }
        compose.onNodeWithText("Loss explained").assertTextContains("Studio Mac · Training")
    }

    @Test
    fun ownerSearchOpensThePlanOnItsComputerAndPreservesPrLookup() {
        connect()
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithTag("search-open").performClick()
        query("restart")
        settled {
            compose.onAllNodes(hasText("Run again")).fetchSemanticsNodes().size == 1 &&
                compose.onAllNodes(hasText("Checkpoints")).fetchSemanticsNodes().size == 1
        }
        compose.onNodeWithText("Checkpoints").assertIsDisplayed()
        compose.onNodeWithText("Run again").assertTextContains("Build VM · Restart").performClick()
        settled { compose.onAllNodes(hasText("Restart reader")).fetchSemanticsNodes().isNotEmpty() }
        assertEquals(AppRoute.Plan(vm, "p"), model.currentRoute)
        compose.onNodeWithText("Revision 7 · Build VM").assertIsDisplayed()
        assertEquals(listOf(vm to "p"), reads)
        compose.onNodeWithTag("doc-back").performClick()
        query("team/project")
        compose.onNodeWithText("Checkpoints").performClick()
        assertEquals(vm, model.selectedPR?.threadKey?.host)
        assertEquals(128, model.selectedPR?.pr?.number)
    }
}
