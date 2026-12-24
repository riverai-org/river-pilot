package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.PairingPreferences
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.PairingConnectionStatus
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.SidebarThread
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.WebSocketConnection
import android.app.Application
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.snapshots.Snapshot as ComposeSnapshot
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertContentDescriptionEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.dp
import java.io.File
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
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
class SyncUiTest {
    @get:Rule val compose = createComposeRule()
    private val models = mutableListOf<AppModel>()
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    private val vmId = "b38929d5-fe84-478d-b119-971680a759c5"
    private val epVm =
        RiverPilotAddress.Iroh(
            "b".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.2:7842"),
        )
    private val vmPairing = DirectPairing(null, epVm, vmId, "Build VM", "dev-vm")

    @After
    fun tearDown() {
        runBlocking { for (model in models) model.close() }
        models.clear()
    }

    private fun track(model: AppModel): AppModel = model.also { models.add(it) }

    private fun settled(check: () -> Boolean) =
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            check()
        }

    private fun scriptedSocket(
        hostId: String,
        hostName: String,
        announceHost: Boolean = true,
        snapshotGate: CompletableDeferred<Snapshot?>? = null,
        snapshot: Snapshot? = null,
        snapshotError: String? = null,
    ): WebSocketConnection =
        object : WebSocketConnection {
            val incoming = Channel<String>(Channel.UNLIMITED)

            init {
                if (announceHost) {
                    val hostsFrame = buildJsonObject {
                        put("type", "hosts")
                        putJsonArray("hosts") {
                            add(
                                buildJsonObject {
                                    put("id", hostId)
                                    put("name", hostName)
                                    put("protocol", 1)
                                    put("version", "1.0")
                                }
                            )
                        }
                    }
                    incoming.trySend(hostsFrame.toString())
                }
            }

            override suspend fun send(text: String) {
                val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
                if (frame["type"]?.jsonPrimitive?.content != "call") return
                val id = frame["id"]?.jsonPrimitive?.long ?: return
                val call = frame["call"]?.jsonPrimitive?.content ?: return
                if (call == "snapshot") {
                    if (snapshotError != null) {
                        val err = buildJsonObject {
                            put("type", "error")
                            put("host", hostId)
                            put("id", id)
                            put("error", snapshotError)
                        }
                        incoming.trySend(err.toString())
                        return
                    }
                    val resolved =
                        if (snapshotGate != null) {
                            snapshotGate.await() ?: return
                        } else {
                            snapshot ?: return
                        }
                    val reply = buildJsonObject {
                        put("type", "result")
                        put("host", hostId)
                        put("id", id)
                        put(
                            "result",
                            RiverPilotJson.parseToJsonElement(
                                RiverPilotJson.encodeToString(resolved)
                            ),
                        )
                    }
                    incoming.trySend(reply.toString())
                } else {
                    val reply = buildJsonObject {
                        put("type", "result")
                        put("host", hostId)
                        put("id", id)
                        put("result", buildJsonObject {})
                    }
                    incoming.trySend(reply.toString())
                }
            }

            override suspend fun receive(): String = incoming.receive()

            override suspend fun ping() = Unit

            override fun close() {
                incoming.close()
            }

            override val keepsItselfAlive: Boolean
                get() = true
        }

    private fun relayWithSocket(socket: WebSocketConnection): RelayClient =
        RelayClient(
            url = "wss://fixture.invalid/client",
            opener = { socket },
            dispatcher = Dispatchers.Default,
        )

    private fun snapshotWithThread(id: String, title: String): Snapshot =
        Snapshot(
            threads =
                listOf(
                    RiverPilotThread(
                        id = id,
                        title = title,
                        cwd = "/work",
                        model = "m",
                        placement = Placement.Active,
                        position = 0,
                        status = ThreadStatus.Idle,
                        unread = false,
                    )
                ),
            items = emptyList(),
            queued = emptyList(),
            alerts = emptyMap(),
            capabilities = Capabilities(sidebarOrder = true),
            sidebarThreads =
                listOf(
                    SidebarThread(
                        id = id,
                        host = vmId,
                        title = title,
                        placement = Placement.Active,
                        position = 0,
                        status = ThreadStatus.Idle,
                        unread = false,
                    )
                ),
        )

    @Test
    fun anEmptyDashboardRequiresFreshEvidenceFromEachSelectedComputer() {
        val snapshot =
            snapshotWithThread("one", "First").copy(capabilities = Capabilities(dashboard = true))
        val mac = HostState("mac", "Desk", true, 0, snapshot, syncGeneration = 2)
        val vm = mac.copy(id = vmId, name = "Build VM")
        val hosts = listOf(mac, vm)
        val generations = mapOf(mac.id to 2, vm.id to 2)
        val current = currentDashboards(hosts, generations.keys, generations)
        val stale = currentDashboards(hosts, generations.keys, generations + (vm.id to 1))
        assertEquals(
            PRListState.Ready,
            prListState(hosts, current, emptySet(), ConnectionState.Open),
        )
        assertEquals(
            PRListState.Loading,
            prListState(hosts, stale, emptySet(), ConnectionState.Open),
        )
        assertEquals(
            PRListState.Availability,
            prListState(hosts, stale, setOf(vm.id), ConnectionState.Open),
        )
        assertEquals(
            PRListState.Failed,
            prListState(listOf(vm), stale, setOf(vm.id), ConnectionState.Open),
        )
        assertEquals(
            PRListState.Ready,
            prListState(listOf(mac), stale, setOf(vm.id), ConnectionState.Open),
        )
        assertEquals(
            PRListState.Offline,
            prListState(hosts, current, emptySet(), ConnectionState.Offline("Disconnected")),
        )
    }

    @Test
    fun connectionStatusStaysSyncingPastEightSecondsWhileOpenAndActivelySyncing() {
        PairingPreferences(app).saveAll(listOf(vmPairing))
        val neverFinishes = CompletableDeferred<Snapshot?>()
        val model =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayWithSocket(
                            scriptedSocket(vmId, "Build VM", snapshotGate = neverFinishes)
                        ),
                )
            )
        val clock = AtomicLong(100_000L)
        compose.runOnUiThread { model.store.start() }
        compose.setContent {
            RiverPilotTheme {
                ConnectionStatus(
                    model = model,
                    hostId = vmId,
                    onSettings = {},
                    showHost = true,
                    nowMillis = clock::get,
                )
            }
        }

        settled {
            model.store.host(vmId)?.let { it.online && it.syncing && it.snapshot == null } == true
        }
        clock.set(120_000L)
        compose.mainClock.advanceTimeBy(15_000L)
        compose.waitForIdle()

        val node = compose.onNodeWithTag("settings").fetchSemanticsNode()
        assertEquals("Syncing", node.config[SemanticsProperties.StateDescription])
        compose.onNodeWithText("Offline", substring = true).assertDoesNotExist()
    }

    @Test
    fun connectionStatusShowsOfflinePastEightSecondsWhenUnreachableNonOpenOrErrored() {
        // Pure reachability contract checks across all unreachable conditions.
        val syncingHost =
            HostState(
                vmId,
                "Build VM",
                online = true,
                lastSeen = 0L,
                snapshot = null,
                syncing = true,
            )
        assertTrue(isHostReachable(syncingHost, ConnectionState.Open))
        val cached =
            syncingHost.copy(hubCopy = true, snapshot = snapshotWithThread("cache", "Cached"))
        assertTrue(isHostSyncing(cached, ConnectionState.Open))
        assertFalse(isHostSyncing(cached.copy(syncing = false), ConnectionState.Open))
        assertFalse(isHostConnected(syncingHost, ConnectionState.Open))
        assertFalse(isHostReachable(syncingHost, ConnectionState.Connecting))
        assertFalse(isHostReachable(syncingHost, ConnectionState.Offline("dropped")))
        assertFalse(
            isHostReachable(
                syncingHost,
                ConnectionState.Open,
                pairingStatuses =
                    mapOf(vmId to PairingConnectionStatus(ConnectionState.Offline("down"))),
            )
        )
        assertFalse(isHostReachable(syncingHost.copy(online = false), ConnectionState.Open))
        assertFalse(isHostReachable(syncingHost.copy(error = "failed"), ConnectionState.Open))
        assertFalse(isHostReachable(syncingHost.copy(syncing = false), ConnectionState.Open))

        // Errored snapshot on an open connection flips to Offline after 8s.
        PairingPreferences(app).saveAll(listOf(vmPairing))
        val errored =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayWithSocket(
                            scriptedSocket(vmId, "Build VM", snapshotError = "daemon database busy")
                        ),
                )
            )
        val clock = AtomicLong(100_000L)
        compose.runOnUiThread { errored.store.start() }
        compose.setContent {
            RiverPilotTheme {
                ConnectionStatus(
                    model = errored,
                    hostId = vmId,
                    onSettings = {},
                    showHost = true,
                    nowMillis = clock::get,
                )
            }
        }

        settled { errored.store.host(vmId)?.error != null }
        clock.set(120_000L)
        compose.mainClock.advanceTimeBy(2_000L)
        compose.waitForIdle()

        val node = compose.onNodeWithTag("settings").fetchSemanticsNode()
        assertEquals("Offline", node.config[SemanticsProperties.StateDescription])
    }

    @Test
    fun connectionStatusShowsOfflinePastEightSecondsWhenHostIsNotOnline() {
        PairingPreferences(app).saveAll(listOf(vmPairing))
        val model =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayWithSocket(scriptedSocket(vmId, "Build VM", announceHost = false)),
                )
            )
        val clock = AtomicLong(100_000L)
        compose.runOnUiThread { model.store.start() }
        compose.setContent {
            RiverPilotTheme {
                ConnectionStatus(
                    model = model,
                    hostId = vmId,
                    onSettings = {},
                    showHost = true,
                    nowMillis = clock::get,
                )
            }
        }

        settled { model.store.connection.value == ConnectionState.Open }
        fun statusAt(elapsed: Long): String {
            clock.set(100_000L + elapsed)
            compose.mainClock.advanceTimeBy(2_000L)
            compose.waitForIdle()
            return compose
                .onNodeWithTag("settings")
                .fetchSemanticsNode()
                .config[SemanticsProperties.StateDescription]
        }
        assertEquals("Connecting", statusAt(7_999))
        assertEquals("Offline", statusAt(8_000))
    }

    private fun showWithLivePeer(
        host: () -> HostState,
        opening: () -> Boolean,
        replicated: Snapshot? = null,
    ) {
        val ready =
            HostState(
                "second",
                "Laptop",
                true,
                0L,
                replicated ?: Snapshot(emptyList(), emptyList(), emptyList(), emptyMap()),
                syncGeneration = 1,
            )
        compose.setContent {
            val entries = listOf(ready, host())
            RiverPilotTheme {
                ThreadListContent(
                    ThreadComputers(
                        entries.filter { it.snapshot != null },
                        entries,
                        ThreadGrouping.ALL_HOSTS,
                        entries.associate { it.id to it.name },
                        ConnectionState.Open,
                        emptyMap(),
                        emptyMap(),
                    ),
                    Placement.Active,
                    0.dp,
                    ThreadRowActions({ null }, {}, {}, {}, { null }),
                    preferredHostId = null,
                    pullRequests = emptyMap(),
                    busy = emptySet(),
                    collapsed = emptySet(),
                    foldIdle = false,
                    onShowActive = {},
                    onRefresh = {},
                    onReconnect = {},
                    onToggle = {},
                    onStart = { _, _ -> },
                    onArrange = { _, _ -> },
                    onAction = { _, _ -> },
                    onSetPlacement = { _, _, _ -> },
                    opening = opening(),
                )
            }
        }
    }

    @Test
    fun unifiedListWaitsForDelayedComputerBeforeClaimingItIsEmpty() {
        val delayed = mutableStateOf(HostState(vmId, "Build VM", false, 0L))
        showWithLivePeer({ delayed.value }, { true })
        compose.onNodeWithTag("threads-empty").assertDoesNotExist()
        compose.onNodeWithTag("threads-loading").assertIsDisplayed()
        compose.runOnUiThread {
            delayed.value =
                delayed.value.copy(
                    online = true,
                    snapshot = snapshotWithThread("late", "Late task"),
                    syncGeneration = 1,
                )
        }
        compose.onNodeWithTag("thread-late").assertIsDisplayed()
        compose.onNodeWithTag("threads-loading").assertDoesNotExist()
    }

    @Test
    fun replicatedSidebarWaitsForThePairedOwnerToAnnounceItself() {
        val pending = HostState(vmId, "Build VM", false, 0L)
        val replicated = snapshotWithThread("stub", "Remote task").copy(threads = emptyList())
        showWithLivePeer({ pending }, { true }, replicated)
        val row = compose.onNodeWithTag("thread-stub").assertIsDisplayed().fetchSemanticsNode()
        assertFalse(row.config[SemanticsProperties.StateDescription].contains("Offline"))
        compose
            .onNodeWithText("Offline", substring = true, useUnmergedTree = true)
            .assertDoesNotExist()
    }

    @Test
    fun mixedListOnlyLabelsCachedRowsOfflineAfterStartupGrace() {
        val cached =
            HostState(vmId, "Build VM", false, 0L, snapshotWithThread("saved", "Saved task"))
        val opening = mutableStateOf(true)
        showWithLivePeer({ cached }, { opening.value })
        val row = compose.onNodeWithTag("thread-saved")
        fun offline() =
            row.fetchSemanticsNode()
                .config[SemanticsProperties.StateDescription]
                .contains("Offline")
        row.assertIsDisplayed()
        assertFalse(offline())
        compose
            .onNodeWithText("Offline", substring = true, useUnmergedTree = true)
            .assertDoesNotExist()
        compose.runOnUiThread { opening.value = false }
        assertTrue(offline())
        compose.onNodeWithText("Offline", useUnmergedTree = true).assertIsDisplayed()
    }

    @Test
    fun aSecondComputerCanAnnounceLaterWithoutFlashingOfflineOverTheSavedList() {
        saveThreadsForNextLaunch()
        val other = vmPairing.copy(hostId = "second", hostName = "Work laptop")
        PairingPreferences(app).saveAll(listOf(vmPairing, other))
        val model =
            track(
                AppModel(
                    app,
                    network = {},
                    relayClient =
                        relayWithSocket(scriptedSocket(vmId, "Build VM", announceHost = false)),
                )
            )
        compose.runOnUiThread { model.start() }
        settled {
            model.store.connection.value == ConnectionState.Open && model.store.cacheRestored.value
        }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        compose.onNodeWithTag("thread-t-cached").assertIsDisplayed()
        compose.onNodeWithTag("sync-banner").assertDoesNotExist()
        compose.runOnUiThread { model.chooseOrderingHost(other.hostId) }
        compose.onNodeWithTag("thread-t-cached").assertDoesNotExist()
        compose.onNodeWithTag("threads-retry").assertIsDisplayed()
        assertFalse(model.startupGrace)
    }

    @Test
    fun openingWithoutAHostListShowsPlaceholdersThenOffersRetry() {
        PairingPreferences(app).saveAll(listOf(vmPairing))
        val model =
            track(
                AppModel(
                    app,
                    network = {},
                    relayClient =
                        relayWithSocket(scriptedSocket(vmId, "Build VM", announceHost = false)),
                )
            )
        compose.runOnUiThread { model.start() }
        settled {
            model.store.connection.value == ConnectionState.Open && model.store.cacheRestored.value
        }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        compose.onNodeWithTag("threads-loading").assertIsDisplayed()
        compose.onNodeWithTag("threads-unavailable").assertDoesNotExist()
        compose.onNodeWithTag("threads-empty").assertDoesNotExist()
        ShadowLooper.idleMainLooper(8_000, TimeUnit.MILLISECONDS)
        compose.waitForIdle()
        compose.onNodeWithTag("threads-loading").assertDoesNotExist()
        compose.onNodeWithTag("threads-retry").assertIsDisplayed()
    }

    @Test
    fun emptyStateNeverShowsNoThreadsWithoutSyncedSnapshotAndSuppressesDuplicateSyncBanner() {
        // Pure resolver checks across connecting, offline, syncing, errored, and synced empty.
        assertEquals(
            ThreadListEmptyState.Connecting,
            resolveThreadListEmptyState(
                host = null,
                connection = ConnectionState.Connecting,
                hasPairings = true,
                fallbackHostId = vmId,
            ),
        )
        assertEquals(
            ThreadListEmptyState.Offline(retryHostId = vmId),
            resolveThreadListEmptyState(
                host = null,
                connection = ConnectionState.Offline("unreachable"),
                hasPairings = true,
                fallbackHostId = vmId,
            ),
        )
        val connectingHost =
            HostState(vmId, "Build VM", online = false, lastSeen = 0L, snapshot = null)
        assertEquals(
            ThreadListEmptyState.Connecting,
            resolveThreadListEmptyState(
                connectingHost,
                ConnectionState.Connecting,
                hasPairings = true,
            ),
        )
        assertEquals(
            ThreadListEmptyState.Offline(retryHostId = vmId),
            resolveThreadListEmptyState(
                connectingHost,
                ConnectionState.Offline("lost"),
                hasPairings = true,
            ),
        )
        val syncingHost =
            HostState(
                vmId,
                "Build VM",
                online = true,
                lastSeen = 0L,
                snapshot = null,
                syncing = true,
            )
        assertEquals(
            ThreadListEmptyState.Syncing,
            resolveThreadListEmptyState(syncingHost, ConnectionState.Open, hasPairings = true),
        )
        val erroredHost =
            HostState(
                vmId,
                "Build VM",
                online = true,
                lastSeen = 0L,
                snapshot = null,
                error = "boom",
            )
        assertEquals(
            ThreadListEmptyState.Unavailable(retryHostId = vmId),
            resolveThreadListEmptyState(erroredHost, ConnectionState.Open, hasPairings = true),
        )
        val syncedEmptyHost =
            HostState(
                vmId,
                "Build VM",
                online = true,
                lastSeen = 0L,
                snapshot = Snapshot(emptyList(), emptyList(), emptyList(), emptyMap()),
                syncGeneration = 1,
                syncing = false,
            )
        assertEquals(
            ThreadListEmptyState.Empty,
            resolveThreadListEmptyState(syncedEmptyHost, ConnectionState.Open, hasPairings = true),
        )

        // Banner is suppressed while empty state is already Syncing or Connecting, and shown over
        // cached rows.
        assertNull(
            resolveSyncBannerState(
                syncingHost,
                ConnectionState.Open,
                emptyMap(),
                hasRows = false,
                emptyState = ThreadListEmptyState.Syncing,
            )
        )
        assertNull(
            resolveSyncBannerState(
                connectingHost,
                ConnectionState.Connecting,
                emptyMap(),
                hasRows = false,
                emptyState = ThreadListEmptyState.Connecting,
            )
        )
        assertEquals(
            SyncBannerState.Syncing,
            resolveSyncBannerState(
                syncingHost,
                ConnectionState.Open,
                emptyMap(),
                hasRows = true,
                emptyState = ThreadListEmptyState.Syncing,
            ),
        )
        assertEquals(
            SyncBannerState.Connecting,
            resolveSyncBannerState(
                connectingHost,
                ConnectionState.Connecting,
                emptyMap(),
                hasRows = true,
                emptyState = ThreadListEmptyState.Connecting,
            ),
        )
        assertEquals(
            SyncBannerState.SyncError(vmId),
            resolveSyncBannerState(
                erroredHost,
                ConnectionState.Open,
                emptyMap(),
                hasRows = true,
                emptyState = ThreadListEmptyState.Unavailable(vmId),
            ),
        )

        // Announce the skeleton once, then show the empty state only after a real snapshot.
        PairingPreferences(app).saveAll(listOf(vmPairing))
        val gate = CompletableDeferred<Snapshot?>()
        val model =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayWithSocket(scriptedSocket(vmId, "Build VM", snapshotGate = gate)),
                )
            )
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled { model.store.host(vmId)?.syncing == true }
        compose.waitForIdle()
        compose
            .onNodeWithTag("threads-loading")
            .assertIsDisplayed()
            .assertContentDescriptionEquals("Syncing threads…")
        compose.onNodeWithText("Syncing threads…").assertDoesNotExist()
        compose.onNodeWithTag("sync-banner").assertDoesNotExist()
        compose.onNodeWithText("No active threads").assertDoesNotExist()
        compose.onNodeWithTag("threads-empty").assertDoesNotExist()

        gate.complete(Snapshot(emptyList(), emptyList(), emptyList(), emptyMap()))
        settled { model.store.host(vmId)?.hasCurrentSnapshot == true }
        compose.waitForIdle()
        compose.onNodeWithTag("threads-empty").assertIsDisplayed()
        compose.onNodeWithText("No active threads").assertIsDisplayed()
        compose.onNodeWithTag("sync-banner").assertDoesNotExist()
    }

    @Test
    fun completionOnlyFollowsSuccessfulSyncInTheSameScope() {
        val activity = mutableStateOf<String?>(null)
        val current = mutableStateOf(true)
        val host = mutableStateOf("desk")
        compose.setContent {
            RiverPilotTheme {
                Box(Modifier.fillMaxSize().padding(top = 64.dp).pilotBody().testTag("chat-body")) {
                    key(host.value) { SyncActivityLine(activity.value, current.value) }
                }
            }
        }
        val done = compose.onNodeWithTag("sync-complete")
        val line = compose.onNodeWithTag("sync-status")
        done.assertDoesNotExist()
        compose.mainClock.autoAdvance = false
        fun update(busy: Boolean, synced: Boolean, owner: String = "desk") {
            ComposeSnapshot.withMutableSnapshot {
                host.value = owner
                current.value = synced
                activity.value = if (busy) "Syncing" else null
            }
            compose.mainClock.advanceTimeBy(64)
            compose.waitForIdle()
        }
        try {
            update(true, false)
            line.assertIsDisplayed()
            val body = compose.onNodeWithTag("chat-body").fetchSemanticsNode().boundsInRoot
            val sweep = line.fetchSemanticsNode().boundsInRoot
            assertEquals(body.left, sweep.left, 1f)
            assertEquals(body.right, sweep.right, 1f)
            assertEquals(body.top, sweep.top, 1f)
            update(false, false)
            line.assertDoesNotExist()
            done.assertDoesNotExist()
            update(true, false)
            update(false, true, "laptop")
            done.assertDoesNotExist()
            update(true, false)
            update(false, true)
            done.assertIsDisplayed()
            assertEquals(sweep, done.fetchSemanticsNode().boundsInRoot)
            compose.mainClock.advanceTimeBy(1200)
            done.assertDoesNotExist()
        } finally {
            compose.mainClock.autoAdvance = true
        }
    }

    private fun saveThreadsForNextLaunch() {
        PairingPreferences(app).saveAll(listOf(vmPairing))
        val cachedSnapshot = snapshotWithThread("t-cached", "Cached VM task")
        val first =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayWithSocket(scriptedSocket(vmId, "Build VM", snapshot = cachedSnapshot)),
                )
            )
        compose.runOnUiThread { first.store.start() }
        settled { first.store.host(vmId)?.hasCurrentSnapshot == true }
        val storageRoot = File(app.noBackupFilesDir, "river-pilot-mobile")
        settled {
            ShadowLooper.idleMainLooper(600, TimeUnit.MILLISECONDS)
            storageRoot.walkTopDown().any {
                it.isFile && it.parentFile?.name == "sidebar" && it.length() > 0L
            }
        }

        runBlocking { first.close() }
        models.remove(first)
    }

    @Test
    fun coldLaunchKeepsSavedRowsAfterConnectionFailure() {
        saveThreadsForNextLaunch()
        val relay =
            RelayClient(
                url = "wss://fixture.invalid/client",
                opener = { throw java.io.IOException("Computer unreachable") },
                dispatcher = Dispatchers.Default,
            )
        val model = track(AppModel(app, relayClient = relay, network = {}))
        compose.runOnUiThread { model.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        settled { model.store.cacheRestored.value && model.store.lastFailure.value != null }
        assertFalse(model.awaitingFirstSidebar)
        assertFalse(checkNotNull(model.store.host(vmId)).hasCurrentSnapshot)
        ShadowLooper.idleMainLooper(9_000, TimeUnit.MILLISECONDS)
        compose.waitForIdle()
        compose.onNodeWithTag("thread-t-cached").assertIsDisplayed()
        compose.onNodeWithTag("threads-loading").assertDoesNotExist()
        compose.onNodeWithTag("threads-unavailable").assertDoesNotExist()
        compose.onNodeWithTag("threads-empty").assertDoesNotExist()
    }

    @Test
    fun cachedThreadsKeepTheirPositionWhileOnlyTheComputerRingShowsSyncActivity() {
        saveThreadsForNextLaunch()
        // Keep the cached row visible while the header indicates an in-flight snapshot.
        val gate = CompletableDeferred<Snapshot?>()
        val second =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayWithSocket(scriptedSocket(vmId, "Build VM", snapshotGate = gate)),
                )
            )
        compose.runOnUiThread { second.start() }
        compose.setContent { RiverPilotTheme { RootScreen(second) } }

        settled {
            second.store.host(vmId)?.let { it.online && it.syncing && it.snapshot != null } == true
        }
        compose.waitForIdle()
        assertFalse(second.awaitingFirstSidebar)
        compose.onNodeWithTag("threads-loading").assertDoesNotExist()
        compose.onNodeWithText("Cached VM task").assertIsDisplayed()
        compose
            .onNodeWithText("Syncing", substring = true, useUnmergedTree = true)
            .assertDoesNotExist()
        val cachedRow = compose.onNodeWithTag("thread-t-cached").fetchSemanticsNode()
        val cachedHeight = cachedRow.boundsInRoot.height
        val rowState = cachedRow.config[SemanticsProperties.StateDescription]
        assertFalse(rowState.contains("Syncing"))
        assertFalse(rowState.contains("Offline"))
        val list = compose.onNodeWithTag("thread-list")
        val original = list.fetchSemanticsNode().boundsInRoot
        val settings = compose.onNodeWithTag("settings")
        assertEquals(
            "Syncing…",
            settings.fetchSemanticsNode().config[SemanticsProperties.StateDescription],
        )
        compose.onNodeWithTag("sync-status").assertDoesNotExist()
        compose.onNodeWithTag("sync-banner").assertDoesNotExist()
        compose.onNodeWithTag("threads-empty").assertDoesNotExist()

        val ring = compose.onNodeWithTag("computer-sync-ring", useUnmergedTree = true)
        ring.assertIsDisplayed()
        compose.onNodeWithTag("tab-Docs").performClick()
        ring.assertIsDisplayed()
        compose.onNodeWithTag("sync-status").assertDoesNotExist()
        val pill = settings.fetchSemanticsNode().boundsInRoot
        assertTrue(pill.contains(ring.fetchSemanticsNode().boundsInRoot.center))
        compose.onNodeWithTag("tab-Threads").performClick()
        ring.assertIsDisplayed()
        compose.onNodeWithTag("sync-status").assertDoesNotExist()
        gate.complete(snapshotWithThread("t-live", "Live VM task"))
        settled { second.store.host(vmId)?.hasCurrentSnapshot == true }
        compose.waitForIdle()
        compose.onNodeWithText("Live VM task").assertIsDisplayed()
        compose.onNodeWithTag("thread-t-cached").assertDoesNotExist()
        assertEquals(
            cachedHeight,
            compose.onNodeWithTag("thread-t-live").fetchSemanticsNode().boundsInRoot.height,
            1f,
        )
        compose.onNodeWithTag("sync-status").assertDoesNotExist()
        compose.onNodeWithTag("sync-complete").assertDoesNotExist()
        ring.assertDoesNotExist()
        assertEquals(original, list.fetchSemanticsNode().boundsInRoot)
        compose.onNodeWithTag("tab-Docs").performClick()
        ring.assertDoesNotExist()
        assertEquals(pill, settings.fetchSemanticsNode().boundsInRoot)
        compose.onNodeWithTag("sync-banner").assertDoesNotExist()
    }

    @Test
    fun offlineDirectPairingWithOpenProxyRouteStaysSyncingNotOffline() {
        val syncingHost =
            HostState(id = vmId, name = "Build VM", online = true, lastSeen = 0L, syncing = true)
        val offlineDirect =
            mapOf(vmId to PairingConnectionStatus(ConnectionState.Offline("Direct unreachable")))
        val openProxy = mapOf(vmId to ConnectionState.Open)

        assertTrue(
            "open proxy route must keep host reachable when direct pairing is offline",
            isHostReachable(syncingHost, ConnectionState.Open, openProxy, offlineDirect),
        )
        assertFalse(isHostConnected(syncingHost, ConnectionState.Open, openProxy, offlineDirect))
        assertEquals(
            ThreadListEmptyState.Syncing,
            resolveThreadListEmptyState(
                host = syncingHost,
                connection = ConnectionState.Open,
                hostConnections = openProxy,
                pairingStatuses = offlineDirect,
                hasPairings = true,
                fallbackHostId = vmId,
            ),
        )
        assertEquals(
            SyncBannerState.Syncing,
            resolveSyncBannerState(
                host = syncingHost,
                connection = ConnectionState.Open,
                hostConnections = openProxy,
                pairingStatuses = offlineDirect,
                hasRows = true,
                emptyState = ThreadListEmptyState.Empty,
            ),
        )
    }
}
