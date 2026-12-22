package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.PairingPreferences
import ai.river.pilot.kit.Admission
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.ConnectionFailure
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.PairingConnectionStatus
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.SidebarThread
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.Warp
import ai.river.pilot.kit.WebSocketConnection
import android.app.Application
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CompletableDeferred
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
class UnifiedThreadListTest {
    @get:Rule val compose = createComposeRule()
    private val models = mutableListOf<AppModel>()
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    private val macId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
    private val vmId = "b38929d5-fe84-478d-b119-971680a759c5"
    private val epMac =
        RiverPilotAddress.Iroh(
            "a".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.1:7842"),
        )
    private val epVm =
        RiverPilotAddress.Iroh(
            "b".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.2:7842"),
        )
    private val macPairing = DirectPairing(null, epMac, macId, "Studio Mac", "dev-mac")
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

    private class ScriptedHostSocket(
        val hostId: String,
        val hostName: String,
        val snapshot: Snapshot? = null,
        @Volatile var snapshotGate: CompletableDeferred<Snapshot?>? = null,
        val stopError: String? = null,
        val stopGate: CompletableDeferred<Unit>? = null,
        @Volatile var stopCount: Int = 1,
        @Volatile var stopFailures: List<String> = emptyList(),
        val resumeError: String? = null,
        @Volatile var resumeCount: Int = 1,
        @Volatile var resumeFailures: List<String> = emptyList(),
        val onAction: ((String, String) -> Unit)? = null,
    ) : WebSocketConnection {
        val incoming = Channel<String>(Channel.UNLIMITED)
        val actions = CopyOnWriteArrayList<String>()

        init {
            incoming.trySend(
                buildJsonObject {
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
                    .toString()
            )
        }

        override suspend fun send(text: String) {
            val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
            if (frame["type"]?.jsonPrimitive?.content != "call") return
            val id = frame["id"]?.jsonPrimitive?.long ?: return
            val call = frame["call"]?.jsonPrimitive?.content ?: return
            when (call) {
                "snapshot" -> {
                    val snap = snapshotGate?.await() ?: snapshot ?: return
                    incoming.trySend(
                        buildJsonObject {
                                put("type", "result")
                                put("host", hostId)
                                put("id", id)
                                put(
                                    "result",
                                    RiverPilotJson.parseToJsonElement(
                                        RiverPilotJson.encodeToString(snap)
                                    ),
                                )
                            }
                            .toString()
                    )
                }
                "act" -> {
                    val action =
                        frame["args"]
                            ?.jsonObject
                            ?.get("action")
                            ?.jsonObject
                            ?.get("action")
                            ?.jsonPrimitive
                            ?.content
                            .orEmpty()
                    actions.add(action)
                    onAction?.invoke(hostId, action)
                    if (action == "stop_all") stopGate?.await()
                    if (action == "stop_all" && stopError != null) {
                        incoming.trySend(
                            buildJsonObject {
                                    put("type", "error")
                                    put("host", hostId)
                                    put("id", id)
                                    put("error", stopError)
                                }
                                .toString()
                        )
                        return
                    }
                    if (action == "resume_all" && resumeError != null) {
                        incoming.trySend(
                            buildJsonObject {
                                    put("type", "error")
                                    put("host", hostId)
                                    put("id", id)
                                    put("error", resumeError)
                                }
                                .toString()
                        )
                        return
                    }
                    val res =
                        when (action) {
                            "stop_all" ->
                                buildJsonObject {
                                    put("stopped", stopCount)
                                    put("paused", 0)
                                    putJsonArray("failures") {
                                        for (failure in stopFailures) {
                                            add(kotlinx.serialization.json.JsonPrimitive(failure))
                                        }
                                    }
                                }
                            "resume_all" ->
                                buildJsonObject {
                                    put("resumed", resumeCount)
                                    putJsonArray("failures") {
                                        for (failure in resumeFailures) {
                                            add(kotlinx.serialization.json.JsonPrimitive(failure))
                                        }
                                    }
                                }
                            else -> buildJsonObject {}
                        }
                    incoming.trySend(
                        buildJsonObject {
                                put("type", "result")
                                put("host", hostId)
                                put("id", id)
                                put("result", res)
                            }
                            .toString()
                    )
                }
                else ->
                    incoming.trySend(
                        buildJsonObject {
                                put("type", "result")
                                put("host", hostId)
                                put("id", id)
                                put("result", buildJsonObject {})
                            }
                            .toString()
                    )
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

    private fun twoHostModel(
        macSocket: ScriptedHostSocket,
        vmSocket: ScriptedHostSocket,
    ): AppModel {
        PairingPreferences(app).saveAll(listOf(macPairing, vmPairing))
        return track(
            AppModel(
                app,
                routes = { addr ->
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission =
                            when (addr) {
                                epMac -> Admission(macSocket, macPairing)
                                epVm -> Admission(vmSocket, vmPairing)
                                else -> error("unexpected $addr")
                            }
                    }
                },
                timing = fastRelayTiming,
            )
        )
    }

    @Test
    fun unifiedViewDefaultsToAllComputersDedupesRoutesToOwnerAndFiltersSingleHost() {
        val warp = Warp("w-ship", "Release", color = 1)
        val macThread =
            RiverPilotThread(
                "t-mac",
                "Mac release check",
                "/mac",
                "m",
                Placement.Active,
                0,
                status = ThreadStatus.Running,
                unread = false,
                warp = "w-ship",
            )
        val vmThread =
            RiverPilotThread(
                "t-vm",
                "VM live build",
                "/vm",
                "m",
                Placement.Active,
                0,
                status = ThreadStatus.Running,
                unread = false,
                warp = "w-ship",
            )
        val macSnap =
            Snapshot(
                threads = listOf(macThread),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
                warps = emptyList(),
                capabilities = Capabilities(sidebarOrder = true, newThreads = true),
                sidebarThreads =
                    listOf(
                        SidebarThread(
                            id = "t-mac",
                            host = macId,
                            title = "Mac release check",
                            placement = Placement.Active,
                            position = 0,
                            warp = "w-ship",
                            status = ThreadStatus.Running,
                            unread = false,
                        ),
                        SidebarThread(
                            id = "t-vm",
                            host = vmId,
                            title = "Stale VM replica",
                            placement = Placement.Active,
                            position = 1,
                            warp = "w-ship",
                            status = ThreadStatus.Idle,
                            unread = false,
                        ),
                    ),
            )
        val vmSnap =
            Snapshot(
                threads = listOf(vmThread),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
                warps = listOf(warp),
                capabilities = Capabilities(sidebarOrder = true),
            )
        val macSocket = ScriptedHostSocket(macId, "Studio Mac", macSnap)
        val vmSocket = ScriptedHostSocket(vmId, "Build VM", vmSnap)
        val model = twoHostModel(macSocket, vmSocket)
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled {
            model.store.host(macId)?.hasCurrentSnapshot == true &&
                model.store.host(vmId)?.hasCurrentSnapshot == true
        }
        compose.waitForIdle()

        // Defaults to "All computers" with both hosts' threads, live VM title, merged warp header,
        // and host badges.
        val settingsNode = compose.onNodeWithTag("settings").fetchSemanticsNode()
        assertEquals(
            "All computers",
            settingsNode.config[SemanticsProperties.ContentDescription].single(),
        )
        assertEquals("Connected", settingsNode.config[SemanticsProperties.StateDescription])
        compose.onNodeWithText("Mac release check").assertIsDisplayed()
        compose.onNodeWithText("VM live build").assertIsDisplayed()
        compose.onNodeWithText("Stale VM replica").assertDoesNotExist()
        assertEquals(1, compose.onAllNodesWithText("Release").fetchSemanticsNodes().size)
        compose.onNodeWithText("Build VM", substring = true).assertIsDisplayed()
        compose.onNodeWithText(vmId, substring = true).assertDoesNotExist()

        // Tapping VM thread routes strictly to ThreadKey(vmId, "t-vm"), never the hub.
        compose.onNodeWithTag("thread-t-vm").performClick()
        compose.waitForIdle()
        assertEquals(ThreadKey(vmId, "t-vm"), model.route)
        compose.runOnUiThread { model.back() }
        compose.waitForIdle()

        // Filter to Studio Mac only, then back to All computers.
        compose.onNodeWithTag("sidebar-host").performClick()
        compose.onNodeWithTag("sidebar-host-$macId").performClick()
        compose.waitForIdle()
        assertEquals(macId, model.orderingHost)
        // Only the VM owns this warp. The Mac can display it but cannot start a thread in it.
        compose.onNodeWithTag("collapse-w-ship").assertIsDisplayed()
        compose.onNodeWithTag("new-in-w-ship").assertDoesNotExist()
        assertEquals(
            "Studio Mac",
            compose
                .onNodeWithTag("settings")
                .fetchSemanticsNode()
                .config[SemanticsProperties.ContentDescription]
                .single(),
        )

        compose.onNodeWithTag("sidebar-host").performClick()
        val settings = compose.onNodeWithTag("sidebar-host-settings").assertIsDisplayed()
        val all = compose.onNodeWithTag("sidebar-host-all").assertIsDisplayed()
        assertTrue(settings.fetchSemanticsNode().boundsInRoot.bottom <= all.fetchSemanticsNode().boundsInRoot.top)
        settings.performClick()
        compose.onNodeWithTag("settings-computers").assertIsDisplayed()
        compose.onNodeWithTag("settings-back").performClick()
        compose.onNodeWithTag("sidebar-host-settings").assertDoesNotExist()
        assertEquals(macId, model.orderingHost)

        compose.onNodeWithTag("sidebar-host").performClick()
        compose.onNodeWithTag("sidebar-host-all").performClick()
        compose.waitForIdle()
        assertEquals("all", model.orderingHost)
        assertEquals(
            "All computers",
            compose
                .onNodeWithTag("settings")
                .fetchSemanticsNode()
                .config[SemanticsProperties.ContentDescription]
                .single(),
        )

        // During resync the VM still reports online, but its cached work is not live.
        val header = compose.onNodeWithTag("collapse-w-ship")
        val refreshing = CompletableDeferred<Snapshot?>()
        header.performClick()
        vmSocket.snapshotGate = refreshing
        compose.runOnIdle { model.store.resync(vmId) }
        settled { model.store.host(vmId)?.let { it.online && it.syncing } == true }
        compose
            .onNodeWithContentDescription("1 Working", useUnmergedTree = true)
            .assertIsDisplayed()
        header.performClick()
        compose.onNodeWithTag("computer-sync-ring", useUnmergedTree = true).assertIsDisplayed()
        val cached = compose.onNodeWithTag("thread-t-vm").assertTextContains("Build VM")
        assertEquals(
            "Last known status",
            cached.fetchSemanticsNode().config[SemanticsProperties.StateDescription],
        )
        refreshing.complete(vmSnap)
        settled { model.store.host(vmId)?.hasCurrentSnapshot == true }
        compose
            .onNodeWithContentDescription("2 Working", useUnmergedTree = true)
            .assertIsDisplayed()

        // A connected Mac must not make the VM's cached running row look live.
        vmSocket.incoming.trySend("""{"type":"hosts","hosts":[]}""").getOrThrow()
        settled { model.store.host(vmId)?.online == false }
        compose.onNodeWithTag("thread-t-vm").assertTextContains("Offline · Build VM")
        fun state(tag: String) =
            compose
                .onNodeWithTag(tag)
                .fetchSemanticsNode()
                .config[SemanticsProperties.StateDescription]
        assertEquals("Offline", state("thread-t-vm"))
        assertEquals("Working, Thinking", state("thread-t-mac"))
        compose
            .onNodeWithContentDescription("1 Working", useUnmergedTree = true)
            .assertIsDisplayed()
        assertEquals("Connected", state("settings"))
    }

    @Test
    fun multiHostEmptyAndSyncBannerStayHonestWithActiveRoutePrecedence() {
        val syncedEmptyMac =
            HostState(
                macId,
                "Studio Mac",
                online = true,
                lastSeen = 1L,
                snapshot = Snapshot(emptyList(), emptyList(), emptyList(), emptyMap()),
                syncGeneration = 1,
            )
        val syncingVm =
            HostState(
                vmId,
                "Build VM",
                online = true,
                lastSeen = 0L,
                snapshot = null,
                syncing = true,
            )
        val connectingVm =
            HostState(vmId, "Build VM", online = false, lastSeen = 0L, snapshot = null)
        val offlineDirect =
            mapOf(vmId to PairingConnectionStatus(ConnectionState.Offline("Direct unreachable")))
        val openProxy = mapOf(macId to ConnectionState.Open, vmId to ConnectionState.Open)

        // Never shows "No threads" while another paired host is still syncing (even via proxy
        // route) or connecting.
        val syncingEmpty =
            resolveThreadListEmptyState(
                hosts = listOf(syncedEmptyMac, syncingVm),
                connection = ConnectionState.Open,
                hostConnections = openProxy,
                pairingStatuses = offlineDirect,
                hasPairings = true,
            )
        assertEquals(ThreadListEmptyState.Syncing, syncingEmpty)
        assertNull(
            resolveSyncBannerState(
                hosts = listOf(syncedEmptyMac, syncingVm),
                connection = ConnectionState.Open,
                hostConnections = openProxy,
                pairingStatuses = offlineDirect,
                hasRows = false,
                emptyState = syncingEmpty,
            )
        )
        assertEquals(
            ThreadListEmptyState.Connecting,
            resolveThreadListEmptyState(
                hosts = listOf(syncedEmptyMac, connectingVm),
                connection = ConnectionState.Open,
                pairingStatuses =
                    mapOf(vmId to PairingConnectionStatus(ConnectionState.Connecting)),
                hasPairings = true,
            ),
        )

        // Over existing rows, active-route proxy sync shows Syncing Build VM (not Offline).
        assertEquals(
            SyncBannerState.HostStatus(SyncBannerState.Kind.Syncing, "Build VM", 1),
            resolveSyncBannerState(
                hosts = listOf(syncedEmptyMac, syncingVm),
                connection = ConnectionState.Open,
                hostConnections = openProxy,
                pairingStatuses = offlineDirect,
                hasRows = true,
                emptyState = ThreadListEmptyState.Empty,
            ),
        )
        assertEquals(
            SyncBannerState.HostStatus(SyncBannerState.Kind.Offline, "Build VM", 1),
            resolveSyncBannerState(
                hosts = listOf(syncedEmptyMac, connectingVm),
                connection = ConnectionState.Open,
                pairingStatuses = offlineDirect,
                hasRows = true,
                emptyState = ThreadListEmptyState.Empty,
            ),
        )
    }

    @Test
    fun scopedStopAllAndResumeRequireExplicitChoiceAndSupportSingleOrAllComputers() {
        val macSnap =
            Snapshot(
                threads =
                    listOf(
                        RiverPilotThread(
                            "t1",
                            "Mac job",
                            "/m",
                            "m",
                            Placement.Active,
                            0,
                            status = ThreadStatus.Running,
                            unread = false,
                        )
                    ),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
            )
        val vmSnap =
            Snapshot(
                threads =
                    listOf(
                        RiverPilotThread(
                            "t2",
                            "VM job",
                            "/v",
                            "m",
                            Placement.Active,
                            0,
                            status = ThreadStatus.Running,
                            unread = false,
                        )
                    ),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
            )
        val macSocket = ScriptedHostSocket(macId, "Studio Mac", macSnap)
        val vmSocket = ScriptedHostSocket(vmId, "Build VM", vmSnap, stopError = "busy")
        val model = twoHostModel(macSocket, vmSocket)
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled {
            model.store.host(macId)?.hasCurrentSnapshot == true &&
                model.store.host(vmId)?.hasCurrentSnapshot == true
        }
        compose.waitForIdle()

        // 1. Unlinked pair: Stop All opens scope picker with confirm disabled until user picks a
        // computer or All
        // computers; picking unlinked Studio Mac leaves unlinked Build VM untouched.
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("stop-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("stop-all-confirm").assertIsNotEnabled()
        compose.onNodeWithTag("stop-all-host-$macId").performClick()
        compose.onNodeWithTag("stop-all-confirm").assertIsEnabled().performClick()
        settled { macSocket.actions.contains("stop_all") }
        assertTrue(
            "Unlinked VM must not be stopped when only Studio Mac was chosen",
            vmSocket.actions.isEmpty(),
        )

        // 2. Picking "All computers" on unlinked hosts stops both and reports the partial failure
        // cleanly without polluting store.error.
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("stop-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("stop-all-host-all").performClick()
        compose.onNodeWithText("all 2 computers", substring = true).assertIsDisplayed()
        compose.onNodeWithTag("stop-all-confirm").performClick()
        settled { vmSocket.actions.contains("stop_all") }
        settled {
            compose
                .onAllNodesWithText("1 computer error: Build VM: busy.", substring = true)
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        assertNull(
            "Multi-host stopAll must not pollute global store.error",
            model.store.error.value,
        )

        // 3. Resume opens scope picker and routes to chosen scope (All computers).
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("resume-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("resume-all-confirm").assertIsNotEnabled()
        compose.onNodeWithTag("resume-all-host-all").performClick()
        compose.onNodeWithTag("resume-all-confirm").assertIsEnabled().performClick()
        settled {
            macSocket.actions.contains("resume_all") && vmSocket.actions.contains("resume_all")
        }
    }

    @Test
    fun linkedComputersLabelHubWithPeerSumCountsAndDeduplicateAllComputersStop() {
        val macSnap =
            Snapshot(
                threads =
                    listOf(
                        RiverPilotThread(
                            "t1",
                            "Mac job",
                            "/m",
                            "m",
                            Placement.Active,
                            0,
                            status = ThreadStatus.Running,
                            unread = false,
                        )
                    ),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
                sidebarThreads =
                    listOf(
                        SidebarThread(
                            id = "t1",
                            host = macId,
                            title = "Mac job",
                            placement = Placement.Active,
                            position = 0,
                            status = ThreadStatus.Running,
                            unread = false,
                        ),
                        SidebarThread(
                            id = "t2",
                            host = vmId,
                            title = "VM job",
                            placement = Placement.Active,
                            position = 1,
                            status = ThreadStatus.Running,
                            unread = false,
                            hostName = "Build VM",
                        ),
                    ),
            )
        val vmSnap =
            Snapshot(
                threads =
                    listOf(
                        RiverPilotThread(
                            "t2",
                            "VM job",
                            "/v",
                            "m",
                            Placement.Active,
                            0,
                            status = ThreadStatus.Running,
                            unread = false,
                        )
                    ),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
            )
        val callOrder = CopyOnWriteArrayList<String>()
        val macSocket =
            ScriptedHostSocket(
                macId,
                "Studio Mac",
                macSnap,
                stopCount = 1,
                stopFailures = listOf("$vmId: not linked; its threads were not reached"),
                onAction = { h, a -> if (a == "stop_all") callOrder.add(h) },
            )
        val vmSocket =
            ScriptedHostSocket(
                vmId,
                "Build VM",
                vmSnap,
                stopCount = 2,
                // Symmetric broken link: VM's daemon also reports Mac unreachable by UUID and name!
                stopFailures =
                    listOf(
                        "$macId: not linked; its threads were not reached",
                        "Studio Mac: [link] Studio Mac is offline",
                    ),
                onAction = { h, a -> if (a == "stop_all") callOrder.add(h) },
            )
        val model = twoHostModel(macSocket, vmSocket)
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled {
            model.store.host(macId)?.hasCurrentSnapshot == true &&
                model.store.host(vmId)?.hasCurrentSnapshot == true
        }
        compose.waitForIdle()

        // 1. Symmetric broken link: Mac reports VM unreachable AND VM reports Mac unreachable,
        // while phone reaches both sequentially -> calls [Mac, VM], totals stopped=3, and reports
        // every route's failures honestly with sanitized host names (zero raw UUIDs).
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("stop-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithText("Studio Mac (+ Build VM)").assertIsDisplayed()
        compose.onNodeWithText("2 running").assertIsDisplayed()
        compose.onNodeWithTag("stop-all-host-all").performClick()
        compose.onNodeWithTag("stop-all-confirm").performClick()
        settled { callOrder.size >= 2 }
        assertEquals(listOf(macId, vmId), callOrder.toList())
        settled {
            compose
                .onAllNodesWithText(
                    "Stopped 3 threads. Resume stopped threads brings them back. 3 computer errors: Build VM: not linked; its threads were not reached; Studio Mac: not linked; its threads were not reached; Studio Mac: [link] Studio Mac is offline."
                )
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        compose.onNodeWithText(macId, substring = true).assertDoesNotExist()
        compose.onNodeWithText(vmId, substring = true).assertDoesNotExist()

        // 2. When Mac already stopped VM (Mac returns stopped=2, failures=[]; VM sees 0 left),
        // total is 2 with zero double-counting.
        callOrder.clear()
        macSocket.stopCount = 2
        macSocket.stopFailures = emptyList()
        vmSocket.stopCount = 0
        vmSocket.stopFailures = emptyList()
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("stop-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("stop-all-host-all").performClick()
        compose.onNodeWithTag("stop-all-confirm").performClick()
        settled { callOrder.size >= 2 }
        assertEquals(listOf(macId, vmId), callOrder.toList())
        settled {
            compose
                .onAllNodesWithText("Stopped 2 threads. Resume stopped threads brings them back.")
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
    }

    @Test
    fun navigatingAwayDuringMultiHostStopAllCompletesRemainingComputersAndPreservesNotice() {
        val macSnap =
            Snapshot(
                threads =
                    listOf(
                        RiverPilotThread(
                            "t1",
                            "Mac job",
                            "/m",
                            "m",
                            Placement.Active,
                            0,
                            status = ThreadStatus.Running,
                            unread = false,
                        )
                    ),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
            )
        val vmSnap =
            Snapshot(
                threads =
                    listOf(
                        RiverPilotThread(
                            "t2",
                            "VM job",
                            "/v",
                            "m",
                            Placement.Active,
                            0,
                            status = ThreadStatus.Running,
                            unread = false,
                        )
                    ),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
            )
        val macGate = CompletableDeferred<Unit>()
        val macSocket = ScriptedHostSocket(macId, "Studio Mac", macSnap, stopGate = macGate)
        val vmSocket = ScriptedHostSocket(vmId, "Build VM", vmSnap)
        val model = twoHostModel(macSocket, vmSocket)
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled {
            model.store.host(macId)?.hasCurrentSnapshot == true &&
                model.store.host(vmId)?.hasCurrentSnapshot == true
        }
        compose.waitForIdle()

        // Confirm multi-host Stop All; first host stays in flight behind macGate.
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("stop-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("stop-all-host-all").performClick()
        compose.onNodeWithTag("stop-all-confirm").performClick()
        settled { macSocket.actions.contains("stop_all") && model.stopAllBusy.value }
        assertTrue(vmSocket.actions.isEmpty())

        // Navigate away from the sidebar to a thread (tearing down SidebarOptions & Scaffold).
        compose.runOnUiThread { model.open(ThreadKey(macId, "t1")) }
        compose.waitForIdle()
        assertEquals(ThreadKey(macId, "t1"), model.route)

        // Release first host while away: second computer still runs and notice is preserved.
        macGate.complete(Unit)
        settled { vmSocket.actions.contains("stop_all") && !model.stopAllBusy.value }
        assertEquals(
            "Stopped 2 threads. Resume stopped threads brings them back.",
            model.stopAllNotice.value,
        )

        // Returning to the sidebar surfaces the preserved notice in the snackbar, keeps it while
        // displayed (rotation-safe, CAS-protected), and clears it once the snackbar finishes.
        compose.runOnUiThread { model.back() }
        compose.waitForIdle()
        settled {
            compose
                .onAllNodesWithText("Stopped 2 threads. Resume stopped threads brings them back.")
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        assertEquals(
            "Stopped 2 threads. Resume stopped threads brings them back.",
            model.stopAllNotice.value,
        )
        model.clearStopAllNotice("stale notice")
        assertEquals(
            "Stopped 2 threads. Resume stopped threads brings them back.",
            model.stopAllNotice.value,
        )
        compose.mainClock.advanceTimeBy(5_000L)
        settled { model.stopAllNotice.value == null }
        assertNull(model.stopAllNotice.value)
    }

    @Test
    fun singleComputerStopAllTimeoutReportsUnconfirmedNotice() {
        val macSnap =
            Snapshot(
                threads =
                    listOf(
                        RiverPilotThread(
                            "t1",
                            "Mac job",
                            "/m",
                            "m",
                            Placement.Active,
                            0,
                            status = ThreadStatus.Running,
                            unread = false,
                        )
                    ),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
            )
        val stalledGate = CompletableDeferred<Unit>()
        val macSocket = ScriptedHostSocket(macId, "Studio Mac", macSnap, stopGate = stalledGate)
        val vmSocket = ScriptedHostSocket(vmId, "Build VM", macSnap)
        val model = twoHostModel(macSocket, vmSocket)
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled { model.store.host(macId)?.hasCurrentSnapshot == true }
        val macHost = model.store.host(macId)!!
        compose.runOnUiThread {
            model.runStopOrResumeAll(
                isStop = true,
                targets = listOf(macHost),
                perHostTimeoutMs = 50L,
            )
        }
        settled { macSocket.actions.contains("stop_all") && model.stopAllBusy.value }
        ShadowLooper.idleMainLooper(100L, TimeUnit.MILLISECONDS)
        settled { !model.stopAllBusy.value && model.stopAllNotice.value != null }
        assertEquals("Studio Mac did not confirm it: timed out", model.stopAllNotice.value)
        assertEquals("timed out", model.store.error.value)
        assertTrue(model.stopAllNotice.value?.contains(macId) == false)
        settled {
            compose
                .onAllNodesWithText("Studio Mac did not confirm it: timed out")
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
    }

    @Test
    fun proxiedPeerStopAllShowsSingleComputerCopyOwnCountsAndTargetsPeerOnly() {
        val remoteId = "c49a30e6-0f95-489e-c22a-082791b860d6"
        val macSnap =
            Snapshot(
                threads =
                    listOf(
                        RiverPilotThread(
                            "t1",
                            "Mac job",
                            "/m",
                            "m",
                            Placement.Active,
                            0,
                            status = ThreadStatus.Running,
                            unread = false,
                        )
                    ),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
                sidebarThreads =
                    listOf(
                        SidebarThread(
                            id = "t1",
                            host = macId,
                            title = "Mac job",
                            placement = Placement.Active,
                            position = 0,
                            status = ThreadStatus.Running,
                            unread = false,
                        ),
                        SidebarThread(
                            id = "t2",
                            host = vmId,
                            title = "VM job",
                            placement = Placement.Active,
                            position = 1,
                            status = ThreadStatus.Running,
                            unread = false,
                            hostName = "Build VM",
                        ),
                    ),
            )
        val vmSnap =
            Snapshot(
                threads =
                    listOf(
                        RiverPilotThread(
                            "t2",
                            "VM job",
                            "/v",
                            "m",
                            Placement.Active,
                            0,
                            status = ThreadStatus.Running,
                            unread = false,
                        )
                    ),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
                sidebarThreads =
                    listOf(
                        SidebarThread(
                            id = "t2",
                            host = vmId,
                            title = "VM job",
                            placement = Placement.Active,
                            position = 0,
                            status = ThreadStatus.Running,
                            unread = false,
                        ),
                        SidebarThread(
                            id = "t1",
                            host = macId,
                            title = "Mac job",
                            placement = Placement.Active,
                            position = 1,
                            status = ThreadStatus.Running,
                            unread = false,
                            hostName = "Studio Mac",
                        ),
                        SidebarThread(
                            id = "t3",
                            host = remoteId,
                            title = "Remote job",
                            placement = Placement.Active,
                            position = 2,
                            status = ThreadStatus.Running,
                            unread = false,
                            hostName = "Remote Box",
                        ),
                    ),
            )
        val stopCalls = CopyOnWriteArrayList<String>()
        val hubSocket =
            object : WebSocketConnection {
                val incoming = Channel<String>(Channel.UNLIMITED)

                init {
                    incoming.trySend(
                        buildJsonObject {
                                put("type", "hosts")
                                putJsonArray("hosts") {
                                    for ((id, name) in
                                        listOf(macId to "Studio Mac", vmId to "Build VM")) {
                                        add(
                                            buildJsonObject {
                                                put("id", id)
                                                put("name", name)
                                                put("protocol", 1)
                                                put("version", "1.0")
                                            }
                                        )
                                    }
                                }
                            }
                            .toString()
                    )
                }

                override suspend fun send(text: String) {
                    val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
                    if (frame["type"]?.jsonPrimitive?.content != "call") return
                    val id = frame["id"]?.jsonPrimitive?.long ?: return
                    val host = frame["host"]?.jsonPrimitive?.content ?: return
                    val call = frame["call"]?.jsonPrimitive?.content ?: return
                    when (call) {
                        "snapshot" -> {
                            val snap = if (host == macId) macSnap else vmSnap
                            incoming.trySend(
                                buildJsonObject {
                                        put("type", "result")
                                        put("host", host)
                                        put("id", id)
                                        put(
                                            "result",
                                            RiverPilotJson.parseToJsonElement(
                                                RiverPilotJson.encodeToString(snap)
                                            ),
                                        )
                                    }
                                    .toString()
                            )
                        }
                        "act" -> {
                            val action =
                                frame["args"]
                                    ?.jsonObject
                                    ?.get("action")
                                    ?.jsonObject
                                    ?.get("action")
                                    ?.jsonPrimitive
                                    ?.content
                                    .orEmpty()
                            if (action == "stop_all") stopCalls.add(host)
                            incoming.trySend(
                                buildJsonObject {
                                        put("type", "result")
                                        put("host", host)
                                        put("id", id)
                                        put(
                                            "result",
                                            buildJsonObject {
                                                put("stopped", 1)
                                                put("paused", 0)
                                                putJsonArray("failures") {}
                                            },
                                        )
                                    }
                                    .toString()
                            )
                        }
                        else ->
                            incoming.trySend(
                                buildJsonObject {
                                        put("type", "result")
                                        put("host", host)
                                        put("id", id)
                                        put("result", buildJsonObject {})
                                    }
                                    .toString()
                            )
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
        // Only Studio Mac is directly paired; Build VM is reachable solely through Mac's hub proxy.
        PairingPreferences(app).saveAll(listOf(macPairing))
        val model =
            track(
                AppModel(
                    app,
                    routes = {
                        object : DirectRoute {
                            override val hasConnectDeadline = false

                            override suspend fun admit(
                                request: RelayRequest,
                                claim: PairingClaim?,
                                confirm: (digits: String) -> Unit,
                            ): Admission = Admission(hubSocket, macPairing)
                        }
                    },
                    network = {},
                )
            )
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled {
            model.store.host(macId)?.hasCurrentSnapshot == true &&
                model.store.host(vmId)?.hasCurrentSnapshot == true
        }
        compose.waitForIdle()

        // 1. Scope picker lists Mac with its linked peer (2 running) and proxied Build VM alone
        // (1 running, no linked peers).
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("stop-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithText("Studio Mac (+ Build VM)").assertIsDisplayed()
        compose.onNodeWithText("2 running").assertIsDisplayed()
        compose
            .onNodeWithTag("stop-all-host-$vmId")
            .assertIsDisplayed()
            .assertTextContains("Build VM")
        compose.onNodeWithText("1 running").assertIsDisplayed()
        compose.onNodeWithText("Build VM (+", substring = true).assertDoesNotExist()
        compose.onNodeWithText("Build VM and linked", substring = true).assertDoesNotExist()

        // Selecting proxied Build VM shows single-computer copy (no "linked") and stops Build VM
        // only.
        compose.onNodeWithTag("stop-all-host-$vmId").performClick()
        compose.waitForIdle()
        compose
            .onNodeWithText(
                "Every running turn on Build VM stops, and its persistent threads stop ticking. 1 turn is running on Build VM now. Resume stopped threads brings them back."
            )
            .assertIsDisplayed()
        compose.onNodeWithText("linked", substring = true).assertDoesNotExist()
        compose.onNodeWithTag("stop-all-confirm").performClick()
        settled { stopCalls.isNotEmpty() && !model.stopAllBusy.value }
        assertEquals(listOf(vmId), stopCalls.toList())

        // 2. Single-host StopAllDialog when filtered to proxied Build VM also omits "linked".
        compose.onNodeWithTag("sidebar-host").performClick()
        compose.onNodeWithTag("sidebar-host-$vmId").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("stop-all").performClick()
        compose.waitForIdle()
        compose
            .onNodeWithText(
                "Every running turn on Build VM stops, and its persistent threads stop ticking. 1 turn is running on Build VM now. Resume stopped threads brings them back."
            )
            .assertIsDisplayed()
        compose.onNodeWithText("linked", substring = true).assertDoesNotExist()
    }

    @Test
    fun zeroCountStopAllAndResumeSurfaceUnconfirmedErrorsAndCleanEmptyNotices() {
        val macSnap =
            Snapshot(
                threads =
                    listOf(
                        RiverPilotThread(
                            "t1",
                            "Mac idle",
                            "/m",
                            "m",
                            Placement.Active,
                            0,
                            status = ThreadStatus.Idle,
                            unread = false,
                        )
                    ),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
            )
        val vmSnap =
            Snapshot(
                threads =
                    listOf(
                        RiverPilotThread(
                            "t2",
                            "VM idle",
                            "/v",
                            "m",
                            Placement.Active,
                            0,
                            status = ThreadStatus.Idle,
                            unread = false,
                        )
                    ),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
            )
        val macSocket =
            ScriptedHostSocket(macId, "Studio Mac", macSnap, stopCount = 0, resumeCount = 0)
        val vmSocket =
            ScriptedHostSocket(
                vmId,
                "Build VM",
                vmSnap,
                stopError = "vm busy",
                resumeError = "vm busy",
            )
        val model = twoHostModel(macSocket, vmSocket)
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled {
            model.store.host(macId)?.hasCurrentSnapshot == true &&
                model.store.host(vmId)?.hasCurrentSnapshot == true
        }
        compose.waitForIdle()

        // 1. All-computers Stop All with 0 stopped on Mac and error on Build VM reports
        // "Couldn't confirm Stop all." with neutral computer error heading.
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("stop-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("stop-all-host-all").performClick()
        compose.onNodeWithTag("stop-all-confirm").performClick()
        val unconfirmedStop = "Couldn't confirm Stop all. 1 computer error: Build VM: vm busy."
        settled { !model.stopAllBusy.value && model.stopAllNotice.value == unconfirmedStop }
        settled { compose.onAllNodesWithText(unconfirmedStop).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithText("Nothing is running", substring = true).assertDoesNotExist()
        compose.onNodeWithText("Stopped 0 threads", substring = true).assertDoesNotExist()

        // 2. All-computers Resume with 0 resumed on Mac and error on Build VM reports
        // "Couldn't confirm Resume." with neutral computer error heading.
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("resume-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("resume-all-host-all").performClick()
        compose.onNodeWithTag("resume-all-confirm").performClick()
        val unconfirmedResume = "Couldn't confirm Resume. 1 computer error: Build VM: vm busy."
        settled { !model.stopAllBusy.value && model.stopAllNotice.value == unconfirmedResume }
        settled { compose.onAllNodesWithText(unconfirmedResume).fetchSemanticsNodes().isNotEmpty() }
        compose
            .onNodeWithText("Nothing was stopped by Stop all.", substring = true)
            .assertDoesNotExist()

        // 3. Single-computer Stop All with 0 stopped and no errors reports "Nothing is running.".
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("stop-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("stop-all-host-$macId").performClick()
        compose.onNodeWithTag("stop-all-confirm").performClick()
        settled { !model.stopAllBusy.value && model.stopAllNotice.value == "Nothing is running." }
        settled {
            compose.onAllNodesWithText("Nothing is running.").fetchSemanticsNodes().isNotEmpty()
        }

        // 4. Single-computer Resume with 0 resumed and no errors reports
        // "Nothing was stopped by Stop all.".
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("resume-all").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("resume-all-host-$macId").performClick()
        compose.onNodeWithTag("resume-all-confirm").performClick()
        settled {
            !model.stopAllBusy.value &&
                model.stopAllNotice.value == "Nothing was stopped by Stop all."
        }
        settled {
            compose
                .onAllNodesWithText("Nothing was stopped by Stop all.")
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
    }

    @Test
    fun syncBannerAndEmptyStateStayOfflineDuringBackgroundRetriesInsteadOfSpinning() {
        val offlineHub = HostState(macId, "Studio Mac", online = false, lastSeen = 100L)
        val onlineVm =
            HostState(
                vmId,
                "Build VM",
                online = true,
                lastSeen = 200L,
                snapshot = Snapshot(emptyList(), emptyList(), emptyList(), emptyMap()),
                syncGeneration = 1,
                syncing = false,
            )
        val retryingStatuses =
            mapOf(
                macId to
                    PairingConnectionStatus(
                        state = ConnectionState.Connecting,
                        lastFailure = ConnectionFailure("unreachable", 150L),
                        retrying = true,
                    ),
                vmId to PairingConnectionStatus(state = ConnectionState.Open),
            )
        val hostConns = mapOf(macId to ConnectionState.Connecting, vmId to ConnectionState.Open)

        // While offlineHub is background-retrying (state == Connecting, retrying == true),
        // unified SyncBanner calmly reports Offline with no busy spinner.
        val banner =
            resolveSyncBannerState(
                hosts = listOf(offlineHub, onlineVm),
                connection = ConnectionState.Open,
                hostConnections = hostConns,
                pairingStatuses = retryingStatuses,
                hasRows = true,
                emptyState = ThreadListEmptyState.Empty,
            )
        assertEquals(
            SyncBannerState.HostStatus(SyncBannerState.Kind.Offline, "Studio Mac", 1),
            banner,
        )
        assertEquals(false, banner?.isBusy)

        // Initial connect or explicit Retry (retrying == false) shows Connecting with busy spinner.
        val freshStatuses =
            mapOf(
                macId to
                    PairingConnectionStatus(state = ConnectionState.Connecting, retrying = false),
                vmId to PairingConnectionStatus(state = ConnectionState.Open),
            )
        val freshBanner =
            resolveSyncBannerState(
                hosts = listOf(offlineHub, onlineVm),
                connection = ConnectionState.Open,
                hostConnections = hostConns,
                pairingStatuses = freshStatuses,
                hasRows = true,
                emptyState = ThreadListEmptyState.Empty,
            )
        assertEquals(
            SyncBannerState.HostStatus(SyncBannerState.Kind.Connecting, "Studio Mac", 1),
            freshBanner,
        )
        assertEquals(true, freshBanner?.isBusy)

        // Single-host empty state stays Offline (keeping Retry button) during background retries
        // and flips to Connecting on a fresh attempt.
        assertEquals(
            ThreadListEmptyState.Offline(macId),
            resolveThreadListEmptyState(
                hosts = listOf(offlineHub),
                connection = ConnectionState.Connecting,
                hostConnections = mapOf(macId to ConnectionState.Connecting),
                pairingStatuses = retryingStatuses,
                hasPairings = true,
                fallbackHostId = macId,
            ),
        )
        assertEquals(
            ThreadListEmptyState.Offline(macId),
            resolveThreadListEmptyState(
                hosts = emptyList(),
                connection = ConnectionState.Connecting,
                hostConnections = mapOf(macId to ConnectionState.Connecting),
                pairingStatuses = retryingStatuses,
                hasPairings = true,
                fallbackHostId = macId,
            ),
        )
        assertEquals(
            ThreadListEmptyState.Connecting,
            resolveThreadListEmptyState(
                hosts = listOf(offlineHub),
                connection = ConnectionState.Connecting,
                hostConnections = mapOf(macId to ConnectionState.Connecting),
                pairingStatuses = freshStatuses,
                hasPairings = true,
                fallbackHostId = macId,
            ),
        )
    }

    @Test
    fun proxiedHostStaysOfflineDuringHubBackgroundRetriesInsteadOfSpinning() {
        val offlineHub = HostState(macId, "Studio Mac", online = false, lastSeen = 100L)
        val offlineProxiedVm = HostState(vmId, "Build VM", online = false, lastSeen = 100L)
        // Only the hub is directly paired; once it drops, proxied vmId is absent from both
        // pairingStatuses and hostConnections and falls back to the aggregate connection.
        val hubRetrying =
            mapOf(
                macId to
                    PairingConnectionStatus(
                        state = ConnectionState.Connecting,
                        lastFailure = ConnectionFailure("unreachable", 150L),
                        retrying = true,
                    )
            )
        val hubConns = mapOf(macId to ConnectionState.Connecting)

        val multiBanner =
            resolveSyncBannerState(
                hosts = listOf(offlineHub, offlineProxiedVm),
                connection = ConnectionState.Connecting,
                hostConnections = hubConns,
                pairingStatuses = hubRetrying,
                hasRows = true,
                emptyState = ThreadListEmptyState.Empty,
            )
        assertEquals(SyncBannerState.HostStatus(SyncBannerState.Kind.Offline, null, 2), multiBanner)
        assertEquals(false, multiBanner?.isBusy)

        assertEquals(
            null,
            resolveSyncBannerState(
                hosts = listOf(offlineProxiedVm),
                connection = ConnectionState.Connecting,
                hostConnections = hubConns,
                pairingStatuses = hubRetrying,
                hasRows = true,
                emptyState = ThreadListEmptyState.Empty,
            ),
        )
        assertEquals(
            ThreadListEmptyState.Offline(vmId),
            resolveThreadListEmptyState(
                hosts = listOf(offlineProxiedVm),
                connection = ConnectionState.Connecting,
                hostConnections = hubConns,
                pairingStatuses = hubRetrying,
                hasPairings = true,
                fallbackHostId = macId,
            ),
        )
        assertEquals(
            ThreadListEmptyState.Offline(null),
            resolveThreadListEmptyState(
                hosts = emptyList(),
                connection = ConnectionState.Connecting,
                hostConnections = hubConns,
                pairingStatuses = hubRetrying,
                hasPairings = true,
                fallbackHostId = null,
            ),
        )

        // When the hub starts a fresh connect / explicit retry (retrying == false), proxied
        // computers reflect Connecting again.
        val hubFresh =
            mapOf(
                macId to
                    PairingConnectionStatus(state = ConnectionState.Connecting, retrying = false)
            )
        val freshMultiBanner =
            resolveSyncBannerState(
                hosts = listOf(offlineHub, offlineProxiedVm),
                connection = ConnectionState.Connecting,
                hostConnections = hubConns,
                pairingStatuses = hubFresh,
                hasRows = true,
                emptyState = ThreadListEmptyState.Empty,
            )
        assertEquals(
            SyncBannerState.HostStatus(SyncBannerState.Kind.Connecting, null, 2),
            freshMultiBanner,
        )
        assertEquals(true, freshMultiBanner?.isBusy)
        assertEquals(
            ThreadListEmptyState.Connecting,
            resolveThreadListEmptyState(
                hosts = listOf(offlineProxiedVm),
                connection = ConnectionState.Connecting,
                hostConnections = hubConns,
                pairingStatuses = hubFresh,
                hasPairings = true,
                fallbackHostId = macId,
            ),
        )
    }
}
