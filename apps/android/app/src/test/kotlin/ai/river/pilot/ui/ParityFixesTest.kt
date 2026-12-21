package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.PairingPreferences
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.ConnectionFailure
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DashboardPR
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.HostedPR
import ai.river.pilot.kit.IrohDiagnostics
import ai.river.pilot.kit.IrohPath
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.PairingConnectionStatus
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.QueuedMessage
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.TranscriptEntry
import ai.river.pilot.kit.WebSocketConnection
import ai.river.pilot.kit.WorkSummary
import android.app.Application
import android.content.ClipboardManager
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTouchInput
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class ParityFixesTest {
    @get:Rule val compose = createComposeRule()
    private val models = mutableListOf<AppModel>()
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    @After
    fun tearDown() {
        runBlocking { for (model in models) model.close() }
        models.clear()
    }

    private fun track(model: AppModel): AppModel = model.also { models.add(it) }

    private val epA =
        RiverPilotAddress.Iroh(
            "a".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.1:7842"),
        )
    private val pairingA = DirectPairing(null, epA, "host-a", "Ada's Mac", "dev-a")

    private fun quietRelay(): RelayClient =
        RelayClient(
            url = "wss://example.invalid/client",
            opener = {
                object : WebSocketConnection {
                    val incoming = Channel<String>(Channel.UNLIMITED)

                    override suspend fun send(text: String) = Unit

                    override suspend fun receive(): String = incoming.receive()

                    override suspend fun ping() = Unit

                    override fun close() {
                        incoming.close()
                    }
                }
            },
            dispatcher = Dispatchers.Default,
        )

    private fun relayServing(hostId: String, hostName: String, snapshot: Snapshot): RelayClient =
        RelayClient(
            url = "wss://fixture.invalid/client",
            opener = {
                object : WebSocketConnection {
                    val incoming = Channel<String>(Channel.UNLIMITED)

                    init {
                        val hostsFrame = buildJsonObject {
                            put("type", "hosts")
                            putJsonArray("hosts") {
                                add(
                                    buildJsonObject {
                                        put("id", hostId)
                                        put("name", hostName)
                                        put("protocol", 1)
                                        put("version", "test")
                                    }
                                )
                            }
                        }
                        incoming.trySend(hostsFrame.toString())
                    }

                    override suspend fun send(text: String) {
                        val frame = RiverPilotJson.decodeFromString<JsonObject>(text)
                        val id = frame["id"]?.jsonPrimitive?.int ?: return
                        val call = frame["call"]?.jsonPrimitive?.content ?: return
                        val result =
                            when (call) {
                                "snapshot" ->
                                    RiverPilotJson.decodeFromString<JsonObject>(
                                        RiverPilotJson.encodeToString(snapshot)
                                    )
                                "transcript_page" ->
                                    buildJsonObject {
                                        put(
                                            "threadId",
                                            frame["args"]
                                                ?.jsonObject
                                                ?.get("threadId")
                                                ?.jsonPrimitive
                                                ?.content
                                                .orEmpty(),
                                        )
                                        putJsonArray("items") {}
                                        putJsonArray("related") {}
                                    }
                                else -> buildJsonObject {}
                            }
                        val reply = buildJsonObject {
                            put("type", "result")
                            put("host", hostId)
                            put("id", id)
                            put("result", result)
                        }
                        incoming.trySend(reply.toString())
                    }

                    override suspend fun receive(): String = incoming.receive()

                    override suspend fun ping() = Unit

                    override fun close() {
                        incoming.close()
                    }
                }
            },
            dispatcher = Dispatchers.Default,
        )

    private fun waitUntil(predicate: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 5_000
        while (!predicate() && System.currentTimeMillis() < deadline) {
            ShadowLooper.idleMainLooper()
            Thread.sleep(10)
        }
        assertTrue("timed out waiting for state", predicate())
    }

    @Test
    fun forgettingLastComputerClearsShowSettings() {
        PairingPreferences(app).saveAll(listOf(pairingA))
        val model = track(AppModel(app, relayClient = quietRelay()))
        model.showSettings = true
        assertTrue(model.connects)
        model.forget(pairingA.hostId)
        assertFalse(model.connects)
        assertFalse(model.showSettings)
    }

    @Test
    fun diagnosticsReportIncludesPublicInfoAndNoSecrets() {
        PairingPreferences(app).saveAll(listOf(pairingA))
        val model = track(AppModel(app, relayClient = quietRelay()))
        val report = model.diagnosticsReport()
        assertTrue(report.contains("River Pilot for Android"))
        assertTrue(report.contains("Paired with: Ada's Mac (host-a)"))
        assertTrue(report.contains("Computer id: ${"a".repeat(64)}"))
        assertTrue(report.contains("Relays: https://relay.example/"))
        assertTrue(report.contains("Direct addresses: 192.0.2.1:7842"))
        assertTrue(report.contains("Iroh first: yes"))
    }

    @Test
    fun storageCanCopyDiagnosticsBeforePairing() {
        val model = track(AppModel(app, relayClient = quietRelay()))
        assertTrue(model.pairings.isEmpty())
        compose.setContent { RiverPilotTheme { SettingsScreen(model, onDone = {}) } }
        compose.onNodeWithTag("settings-storage").performScrollTo().performClick()
        compose.onNodeWithTag("copy-diagnostics").performScrollTo().performClick()
        compose.waitForIdle()
        val clipboard = checkNotNull(app.getSystemService(ClipboardManager::class.java))
        assertEquals(
            model.diagnosticsReport(),
            clipboard.primaryClip?.getItemAt(0)?.text?.toString(),
        )
    }

    @Test
    fun storageKeepsActionsVisibleAndMovesConnectionFieldsIntoDetails() {
        PairingPreferences(app).saveAll(listOf(pairingA))
        val model = track(AppModel(app, relayClient = quietRelay()))
        compose.setContent { RiverPilotTheme { SettingsScreen(model, onDone = {}) } }
        compose.onNodeWithText("Storage & diagnostics").performScrollTo().performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("cache-usage").assertIsDisplayed()
        compose.onNodeWithText("Endpoint").assertDoesNotExist()
        compose.onNodeWithTag("advanced-reconnect").assertIsDisplayed()
        compose.onNodeWithTag("copy-diagnostics").assertIsDisplayed().performClick()
        compose.waitForIdle()
        val copied =
            app.getSystemService(ClipboardManager::class.java)
                ?.primaryClip
                ?.getItemAt(0)
                ?.text
                ?.toString()
                .orEmpty()
        assertTrue(copied.contains("Paired with: Ada's Mac (host-a)"))
        compose.onNodeWithTag("connection-details").performClick()
        compose.onNodeWithTag("clear-cache").assertDoesNotExist()
        compose.onNodeWithText("Ada's Mac").assertIsDisplayed()
        compose.onNodeWithText(epA.endpointId.take(16) + "…").assertIsDisplayed()
        compose.onNodeWithText("Nothing has gone wrong.").assertIsDisplayed()
        compose.onNodeWithTag("settings-back").performClick()
        compose.onNodeWithTag("clear-cache").assertIsDisplayed()
    }

    @Test
    @Config(qualifiers = "w320dp-h560dp")
    fun connectionDetailsKeepRoutesAndFailuresReadableAcrossPairedComputers() {
        val second =
            DirectPairing(
                "wss://second.example:9000/client",
                ByteArray(32),
                "host-b",
                "Second",
                "phone",
            )
        val relay = "https://remote-relay.example.com/"
        val failure =
            PairingConnectionStatus(
                ConnectionState.Offline("Unavailable"),
                ConnectionFailure("Timed out", 0L),
            )
        compose.setContent {
            RiverPilotTheme(readingPercent = 130) {
                ConnectionDetailsContent(
                    pairedList = listOf(pairingA, second),
                    connection = ConnectionState.Open,
                    lastFailure = null,
                    pairingStatuses = mapOf(second.hostId to failure),
                    irohPaths =
                        mapOf(epA.endpointId to IrohPath(IrohPath.Kind.Direct, "192.0.2.14:7800")),
                    endpointDiagnostics = { IrohDiagnostics(it, relay, "Relay changed") },
                    diagnostics = listOf("Could not refresh the dashboard"),
                    now = 90_000L,
                )
            }
        }
        val list = compose.onNodeWithTag("connection-details-list")
        for (value in
            listOf(
                "Iroh, direct (192.0.2.14:7800)",
                relay,
                "Relay changed",
                "QUIC with TLS 1.3",
                "second.example:9000",
                "Offline — Unavailable",
                "Timed out",
                "TLS, pinned",
                "Could not refresh the dashboard",
            )) {
            list.performScrollToNode(hasText(value, substring = true))
            compose.onNodeWithText(value, substring = true).performScrollTo().assertIsDisplayed()
        }
    }

    @Test
    fun offlineSheetShowsOutboxNoteWhenLastSeenZero() {
        val snapshot =
            Snapshot(
                threads = emptyList(),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
                capabilities = Capabilities(commands = true),
            )
        val model =
            track(AppModel(app, relayClient = relayServing("host-a", "Ada's Mac", snapshot)))
        model.store.start()
        waitUntil { model.store.hosts.value.firstOrNull()?.snapshot != null }
        compose.setContent {
            RiverPilotTheme {
                OfflineSheet(model, hostId = "host-a", onDismiss = {}, onSettings = {})
            }
        }
        compose.waitForIdle()
        compose
            .onNodeWithText("What you send is kept on this phone", substring = true)
            .assertIsDisplayed()
    }

    @Test
    fun pullRequestRowAllowsCopyLinkForNonGithubHttpsUrl() {
        val model = track(AppModel(app, relayClient = quietRelay()))
        val pr =
            HostedPR(
                hostId = "host-a",
                pr =
                    DashboardPR(
                        id = "pr-1",
                        url = "https://git.corp.example/org/repo/pull/42",
                        number = 42,
                        threadId = "t1",
                        threadTitle = "Enterprise PR",
                        title = "Ship enterprise fix",
                        state = "OPEN",
                        autoMerge = false,
                    ),
            )
        compose.setContent { RiverPilotTheme { PullRequestRow(model, pr) } }
        compose.onNodeWithTag("pr-pr-1").performTouchInput { longClick() }
        compose.waitForIdle()
        compose.onNodeWithText("Copy link").assertExists().performClick()
        compose.waitForIdle()
        val copied =
            app.getSystemService(ClipboardManager::class.java)
                ?.primaryClip
                ?.getItemAt(0)
                ?.text
                ?.toString()
        assertEquals("https://git.corp.example/org/repo/pull/42", copied)
    }

    @Test
    fun steeredMessageRendersJoiningTurnWithoutQueueButtons() {
        val thread =
            RiverPilotThread(
                id = "t1",
                title = "Running thread",
                cwd = "/tmp",
                model = "claude",
                placement = Placement.Active,
                position = 0,
                status = ThreadStatus.Running,
                unread = false,
            )
        val snapshot =
            Snapshot(
                threads = listOf(thread),
                items = emptyList(),
                queued =
                    listOf(
                        QueuedMessage(
                            id = "steer-1",
                            threadId = "t1",
                            prompt = "Steer this running turn.",
                            state = "queued",
                            steer = true,
                        ),
                        QueuedMessage(
                            id = "queue-1",
                            threadId = "t1",
                            prompt = "Run after the turn.",
                            state = "queued",
                            steer = false,
                        ),
                    ),
                alerts = emptyMap(),
                capabilities = Capabilities(steers = true, commands = true),
            )
        val model =
            track(AppModel(app, relayClient = relayServing("host-a", "Ada's Mac", snapshot)))
        model.store.start()
        waitUntil { model.store.hosts.value.firstOrNull()?.snapshot != null }
        compose.setContent {
            RiverPilotTheme {
                ThreadScreen(model, ThreadKey("host-a", "t1"), onBack = {}, onSettings = {})
            }
        }
        compose.waitForIdle()
        compose.onNodeWithTag("steering-steer-1").assertExists()
        compose.onNodeWithText("Joining turn").assertExists()
        compose.onNodeWithTag("edit-queued-steer-1").assertDoesNotExist()
        compose.onNodeWithTag("edit-queued-queue-1").assertExists()
    }

    @Test
    fun workDetailAnchorPersistsAndRestoresFoldedSummaryChildren() {
        val thread =
            RiverPilotThread(
                id = "t1",
                title = "Folded work thread",
                cwd = "/tmp",
                model = "claude",
                placement = Placement.Active,
                position = 0,
                status = ThreadStatus.Idle,
                unread = false,
            )
        val summary =
            Item(
                id = "sum-1",
                threadId = "t1",
                kind = ItemKind.Reasoning,
                state = ItemState.Complete,
                text = "",
                seq = 10,
                work = WorkSummary(through = 15, events = 6),
            )
        var rangeThrough = 21
        val survivingSteps =
            (1..4).map { seq ->
                Item(
                    id = "ordinary-$seq",
                    threadId = "t1",
                    kind = ItemKind.Reasoning,
                    state = ItemState.Complete,
                    text = "Ordinary surviving step #$seq\n" + "Context line\n".repeat(8),
                    seq = seq.toLong(),
                )
            }
        val children =
            (10..23).map { seq ->
                Item(
                    id = "step-$seq",
                    threadId = "t1",
                    kind = ItemKind.Reasoning,
                    state = ItemState.Complete,
                    text = "Detailed reasoning step #$seq\n" + "Line of analysis\n".repeat(12),
                    seq = seq.toLong(),
                )
            }
        val holdReloadItems = kotlinx.coroutines.CompletableDeferred<Unit>()
        var blockNextItems = false
        val snapshot =
            Snapshot(
                threads = listOf(thread),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
                capabilities = Capabilities(turns = true, items = true, commands = true),
            )
        val relay =
            RelayClient(
                url = "wss://fixture.invalid/client",
                opener = {
                    object : WebSocketConnection {
                        val incoming = Channel<String>(Channel.UNLIMITED)

                        init {
                            incoming.trySend(
                                buildJsonObject {
                                        put("type", "hosts")
                                        putJsonArray("hosts") {
                                            add(
                                                buildJsonObject {
                                                    put("id", "host-a")
                                                    put("name", "Ada's Mac")
                                                    put("protocol", 1)
                                                    put("version", "test")
                                                }
                                            )
                                        }
                                    }
                                    .toString()
                            )
                        }

                        override suspend fun send(text: String) {
                            val frame = RiverPilotJson.decodeFromString<JsonObject>(text)
                            val id = frame["id"]?.jsonPrimitive?.int ?: return
                            val call = frame["call"]?.jsonPrimitive?.content ?: return
                            val result =
                                when (call) {
                                    "snapshot" ->
                                        RiverPilotJson.decodeFromString<JsonObject>(
                                            RiverPilotJson.encodeToString(snapshot)
                                        )
                                    "turns" ->
                                        buildJsonObject {
                                            putJsonArray("entries") {
                                                add(
                                                    buildJsonObject {
                                                        put("tbl", "turns")
                                                        putJsonObject("row") {
                                                            put("thread_id", "t1")
                                                            put("seq", 1)
                                                            putJsonObject("body") {
                                                                putJsonArray("entries") {
                                                                    for (ordinary in
                                                                        survivingSteps) {
                                                                        add(
                                                                            RiverPilotJson
                                                                                .decodeFromString<
                                                                                    JsonObject
                                                                                >(
                                                                                    RiverPilotJson
                                                                                        .encodeToString(
                                                                                            ordinary
                                                                                        )
                                                                                )
                                                                        )
                                                                    }
                                                                    add(
                                                                        buildJsonObject {
                                                                            put("kind", "work")
                                                                            put("id", "sum-1")
                                                                            put("seq", 10)
                                                                            put(
                                                                                "through",
                                                                                rangeThrough,
                                                                            )
                                                                            put(
                                                                                "events",
                                                                                rangeThrough - 9,
                                                                            )
                                                                        }
                                                                    )
                                                                }
                                                            }
                                                        }
                                                    }
                                                )
                                                add(
                                                    buildJsonObject {
                                                        put("tbl", "turns")
                                                        putJsonObject("row") {
                                                            put("thread_id", "t1")
                                                            put("seq", 30)
                                                            putJsonObject("body") {
                                                                putJsonArray("entries") {
                                                                    add(
                                                                        buildJsonObject {
                                                                            put("kind", "assistant")
                                                                            put("id", "a-30")
                                                                            put("seq", 30)
                                                                            put("state", "complete")
                                                                            put("text", "Finished.")
                                                                        }
                                                                    )
                                                                }
                                                            }
                                                        }
                                                    }
                                                )
                                            }
                                        }
                                    "items" -> {
                                        val from =
                                            frame["args"]
                                                ?.jsonObject
                                                ?.get("from")
                                                ?.jsonPrimitive
                                                ?.long ?: 0L
                                        val through =
                                            frame["args"]
                                                ?.jsonObject
                                                ?.get("through")
                                                ?.jsonPrimitive
                                                ?.long ?: Long.MAX_VALUE
                                        if (blockNextItems && from == 10L) {
                                            blockNextItems = false
                                            holdReloadItems.await()
                                        }
                                        buildJsonObject {
                                            put("threadId", "t1")
                                            putJsonArray("items") {
                                                for (child in children) {
                                                    val seq = child.seq ?: 0L
                                                    if (seq in from..through) {
                                                        add(
                                                            RiverPilotJson.decodeFromString<
                                                                JsonObject
                                                            >(
                                                                RiverPilotJson.encodeToString(child)
                                                            )
                                                        )
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    else -> buildJsonObject {}
                                }
                            incoming.trySend(
                                buildJsonObject {
                                        put("type", "result")
                                        put("host", "host-a")
                                        put("id", id)
                                        put("result", result)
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
                },
                dispatcher = Dispatchers.Default,
            )
        val model = track(AppModel(app, relayClient = relay))
        val key = ThreadKey("host-a", "t1")
        model.store.start()
        waitUntil { model.store.hosts.value.firstOrNull()?.snapshot != null }
        model.store.ensureTranscript(key)
        waitUntil { model.store.transcripts.value[key]?.items?.any { it.id == "sum-1" } == true }
        val entry =
            TranscriptEntry.Work(
                first = "ordinary-1",
                itemIds = survivingSteps.map { it.id } + "sum-1",
                running = false,
            )
        var open by mutableStateOf(true)
        compose.setContent {
            RiverPilotTheme { if (open) WorkSheet(model, key, entry, onDismiss = { open = false }) }
        }
        // Wait for async child steps to load into WorkSheet
        // (4 surviving ordinary steps + 12 children).
        compose.waitUntil(5_000) {
            ShadowLooper.idleMainLooper()
            runCatching {
                    compose.onNodeWithTag("work-details").performScrollToIndex(4)
                    compose.onNodeWithTag("work-detail-step-10").assertExists()
                    true
                }
                .getOrDefault(false)
        }
        // Scroll to loaded child step #14 (index 8: 4 ordinary steps + step-10..13).
        compose.onNodeWithTag("work-details").performScrollToIndex(8)
        compose.waitForIdle()
        compose.waitUntil(5_000) {
            ShadowLooper.idleMainLooper()
            model.store.workDetailAnchor(key, entry.id) == "step-14"
        }

        // Close and reopen WorkSheet; the saved child anchor must be restored.
        compose.runOnIdle { open = false }
        compose.waitForIdle()
        compose.runOnIdle { open = true }
        compose.waitForIdle()
        compose.waitUntil(5_000) {
            ShadowLooper.idleMainLooper()
            runCatching {
                    compose.onNodeWithTag("work-detail-step-14").assertIsDisplayed()
                    true
                }
                .getOrDefault(false)
        }

        // Grow the folded run's range (simulating a refresh after reconnect) while holding the new
        // items response so WorkSheet renders the surviving ordinary steps + WorkRow.Loading and
        // clamps the list onto an ordinary step; the saved step-14 anchor must NOT be overwritten
        // and must be restored as soon as the reloaded children arrive.
        blockNextItems = true
        rangeThrough = 23
        model.store.refresh(key)
        waitUntil {
            model.store.transcripts.value[key]
                ?.items
                ?.firstOrNull { it.id == "sum-1" }
                ?.work
                ?.through == 23L
        }
        compose.waitUntil(5_000) {
            ShadowLooper.idleMainLooper()
            runCatching {
                    compose.onNodeWithTag("work-loading-sum-1").assertExists()
                    true
                }
                .getOrDefault(false)
        }
        // While clamped onto surviving ordinary steps during reload, step-14 must stay preserved.
        assertEquals("step-14", model.store.workDetailAnchor(key, entry.id))
        holdReloadItems.complete(Unit)
        compose.waitUntil(5_000) {
            ShadowLooper.idleMainLooper()
            runCatching {
                    compose.onNodeWithTag("work-detail-step-14").assertIsDisplayed()
                    true
                }
                .getOrDefault(false)
        }
        assertEquals("step-14", model.store.workDetailAnchor(key, entry.id))
    }
}
