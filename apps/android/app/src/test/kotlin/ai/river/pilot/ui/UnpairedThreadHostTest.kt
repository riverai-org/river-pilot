package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.PairingPreferences
import ai.river.pilot.PairingTarget
import ai.river.pilot.kit.Admission
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.PairingLinkProblem
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.SidebarThread
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.WebSocketConnection
import ai.river.pilot.kit.base64Url
import android.app.Application
import android.graphics.Bitmap
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import java.io.File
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
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class UnpairedThreadHostTest {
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

    private fun socketServing(
        hostId: String,
        hostName: String,
        snapshot: Snapshot,
    ): WebSocketConnection =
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
                                put("version", "1.0")
                            }
                        )
                    }
                }
                incoming.trySend(hostsFrame.toString())
            }

            override suspend fun send(text: String) {
                val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
                if (frame["type"]?.jsonPrimitive?.content != "call") return
                val id = frame["id"]?.jsonPrimitive?.long ?: return
                val call = frame["call"]?.jsonPrimitive?.content ?: return
                val result =
                    when (call) {
                        "snapshot" ->
                            RiverPilotJson.parseToJsonElement(
                                RiverPilotJson.encodeToString(snapshot)
                            )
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

            override val keepsItselfAlive: Boolean
                get() = true
        }

    private fun relayServing(hostId: String, hostName: String, snapshot: Snapshot): RelayClient =
        RelayClient(
            url = "wss://fixture.invalid/client",
            opener = { socketServing(hostId, hostName, snapshot) },
            dispatcher = Dispatchers.Default,
        )

    private fun macSnapshotWithReplicatedVmThread(vmHostName: String? = null): Snapshot =
        Snapshot(
            threads = emptyList(),
            items = emptyList(),
            queued = emptyList(),
            alerts = emptyMap(),
            capabilities = Capabilities(sidebarOrder = true),
            sidebarThreads =
                listOf(
                    SidebarThread(
                        id = "t-vm-1",
                        host = vmId,
                        title = "Ship Android APK",
                        placement = Placement.Active,
                        position = 0,
                        status = ThreadStatus.Running,
                        unread = false,
                        hostName = vmHostName,
                    )
                ),
        )

    private fun vmSnapshotWithOwnedThread(): Snapshot {
        val thread =
            RiverPilotThread(
                id = "t-vm-1",
                title = "Ship Android APK",
                cwd = "/workspace",
                model = "test-model",
                placement = Placement.Active,
                position = 0,
                status = ThreadStatus.Idle,
                unread = false,
            )
        return Snapshot(
            threads = listOf(thread),
            items = emptyList(),
            queued = emptyList(),
            alerts = emptyMap(),
            capabilities = Capabilities(sidebarOrder = true),
            sidebarThreads =
                listOf(
                    SidebarThread(
                        id = thread.id,
                        host = vmId,
                        title = thread.title,
                        placement = thread.placement,
                        position = thread.position,
                        status = thread.status,
                        unread = thread.unread,
                    )
                ),
        )
    }

    @Test
    fun unpairedLinkedThreadShowsNotPairedStateWithAddAction() {
        PairingPreferences(app).saveAll(listOf(macPairing))
        val model =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayServing(macId, "Studio Mac", macSnapshotWithReplicatedVmThread()),
                )
            )
        model.chooseOrderingHost(macId)
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled { model.store.host(macId)?.hasCurrentSnapshot == true }

        // The Mac's sidebar lists the replicated VM thread; tapping it opens the unpaired state.
        compose.onNodeWithTag("thread-t-vm-1").assertIsDisplayed().performClick()
        compose.waitForIdle()

        compose.onNodeWithTag("thread-host-not-paired").assertIsDisplayed()
        compose.onNodeWithText("Computer not paired").assertIsDisplayed()
        compose
            .onNodeWithText(
                "This thread is on another computer, which isn’t paired with this phone."
            )
            .assertIsDisplayed()
        compose.onNodeWithText("Waiting for this thread's host…").assertDoesNotExist()
        compose.onNodeWithTag("sync-status").assertDoesNotExist()

        // Tapping "Add this computer" passes the owning host ID through and opens Add a computer.
        compose.onNodeWithTag("add-thread-computer").assertIsDisplayed().performClick()
        compose.waitForIdle()

        assertTrue(model.showAddComputer)
        assertFalse(model.showSettings)
        assertEquals(PairingTarget(vmId, null), model.pairingTarget)
        compose.onNodeWithText("Add a computer").assertIsDisplayed()

        compose.onNodeWithTag("add-computer-back").performClick()
        compose.waitForIdle()
        assertFalse(model.showAddComputer)
        assertNull(model.pairingTarget)
        compose.onNodeWithTag("thread-host-not-paired").assertIsDisplayed()
    }

    @Test
    fun unpairedLinkedThreadUsesSidebarHostNameAndPassesHostIdToEntryPoint() {
        PairingPreferences(app).saveAll(listOf(macPairing))
        val model =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayServing(
                            macId,
                            "Studio Mac",
                            macSnapshotWithReplicatedVmThread(vmHostName = "Build VM"),
                        ),
                )
            )
        compose.runOnUiThread { model.store.start() }
        val invoked = mutableListOf<Pair<String, String?>>()
        compose.setContent {
            RiverPilotTheme {
                ThreadScreen(
                    model = model,
                    key = ThreadKey(vmId, "t-vm-1"),
                    onBack = {},
                    onSettings = {},
                    onPairHost = { id, name -> invoked += id to name },
                )
            }
        }

        settled { model.store.host(macId)?.hasCurrentSnapshot == true }
        compose.waitForIdle()

        compose
            .onNodeWithText("This thread is on Build VM, which isn’t paired with this phone.")
            .assertIsDisplayed()
        compose.onNodeWithTag("add-thread-computer").performClick()
        assertEquals(listOf(vmId to "Build VM"), invoked)
    }

    @Test
    fun connectionStatusNeverShowsOfflineForUnpairedHostWhilePairedHostIsOnline() {
        PairingPreferences(app).saveAll(listOf(macPairing))
        val model =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayServing(macId, "Studio Mac", macSnapshotWithReplicatedVmThread()),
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
                    nowMillis = clock::get,
                )
            }
        }

        settled { model.store.host(macId)?.hasCurrentSnapshot == true }
        // Advance past the 8-second ConnectionNotice grace period.
        clock.set(115_000L)
        compose.mainClock.advanceTimeBy(15_000L)
        compose.waitForIdle()

        compose.onNodeWithText("Offline", substring = true).assertDoesNotExist()
        compose.onNodeWithText("River Pilot · Offline").assertDoesNotExist()
        compose.onNodeWithTag("settings").assertIsDisplayed()
    }

    @Test
    fun pairedHostStillShowsWaitingWhenTemporarilyUnreachable() {
        PairingPreferences(app).saveAll(listOf(macPairing, vmPairing))
        val model =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayServing(macId, "Studio Mac", macSnapshotWithReplicatedVmThread()),
                )
            )
        compose.runOnUiThread { model.store.start() }
        compose.setContent {
            RiverPilotTheme {
                ThreadScreen(
                    model = model,
                    key = ThreadKey(vmId, "t-vm-1"),
                    onBack = {},
                    onSettings = {},
                )
            }
        }

        settled { model.store.host(macId)?.hasCurrentSnapshot == true }
        compose.waitForIdle()

        compose.onNodeWithText("Waiting for this thread's host…").assertIsDisplayed()
        compose.onNodeWithTag("thread-host-not-paired").assertDoesNotExist()
    }

    @Test
    fun connectionStatusStillShowsOfflineForPairedUnreachableHost() {
        PairingPreferences(app).saveAll(listOf(macPairing, vmPairing))
        val model =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayServing(macId, "Studio Mac", macSnapshotWithReplicatedVmThread()),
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
                    nowMillis = clock::get,
                )
            }
        }

        settled { model.store.host(macId)?.hasCurrentSnapshot == true }
        clock.set(115_000L)
        compose.mainClock.advanceTimeBy(2_000L)
        compose.waitForIdle()

        compose.onNodeWithText("Build VM · Offline").assertIsDisplayed()
    }

    @Test
    fun rootHeaderIgnoresUnpairedOrderingHostAndNeverShowsOfflineWhilePairedHostIsOnline() {
        // Pure helper checks: both when disconnected and connected, an unpaired orderingHost
        // falls back to a paired/online host instead of returning the unpaired ID.
        assertEquals(macId, resolveRootHostId(vmId, emptyList(), listOf(macPairing)))
        val onlineMac =
            HostState(
                id = macId,
                name = "Studio Mac",
                online = true,
                lastSeen = 1_000L,
                snapshot = macSnapshotWithReplicatedVmThread(),
                syncGeneration = 1,
            )
        assertEquals(macId, resolveRootHostId(vmId, listOf(onlineMac), listOf(macPairing)))

        PairingPreferences(app).saveAll(listOf(macPairing))
        val model =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayServing(macId, "Studio Mac", macSnapshotWithReplicatedVmThread()),
                )
            )
        model.chooseOrderingHost(vmId)
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled { model.store.host(macId)?.hasCurrentSnapshot == true }
        compose.waitForIdle()

        compose.onNodeWithText("Studio Mac").assertIsDisplayed()
        compose.onNodeWithText("Saved sidebar").assertIsDisplayed()
        compose.onNodeWithText("Offline", substring = true).assertDoesNotExist()
        compose.onNodeWithText("River Pilot · Offline").assertDoesNotExist()
        compose.onNodeWithTag("settings").performClick()
        val summary = compose.onNodeWithTag("settings-computers")
        summary.assertTextContains("Saved sidebar")
        compose.onNodeWithTag("settings-usage").assertDoesNotExist()
        compose.onNodeWithText("Last synced", substring = true).assertDoesNotExist()
        summary.performClick()
        compose.onNodeWithTag("settings-computer-$macId").assertIsNotSelected()
        repeat(2) { compose.onNodeWithTag("settings-back").performClick() }
        assertEquals(vmId, model.orderingHost)
        compose.onNodeWithTag("sidebar-host").assertTextContains("Saved sidebar")
    }

    @Test
    fun loadedThreadFallbackInfoStaysNullAcrossOtherHostUpdates() {
        val ownedVm =
            HostState(
                id = vmId,
                name = "Build VM",
                online = true,
                lastSeen = 1_000L,
                snapshot = vmSnapshotWithOwnedThread(),
                syncGeneration = 1,
            )
        val macV1 =
            HostState(
                id = macId,
                name = "Studio Mac",
                online = true,
                lastSeen = 1_000L,
                snapshot = macSnapshotWithReplicatedVmThread(),
                syncGeneration = 1,
            )
        val macV2 = macV1.copy(lastSeen = 2_000L, syncGeneration = 2)
        val key = ThreadKey(vmId, "t-vm-1")
        val paired = setOf(macId, vmId)

        assertNull(
            computeFallbackHostInfo(key, listOf(macV1, ownedVm), paired, ConnectionState.Open, null)
        )
        assertNull(
            computeFallbackHostInfo(key, listOf(macV2, ownedVm), paired, ConnectionState.Open, null)
        )
    }

    @Test
    fun completingPairingFromUnpairedThreadClosesAddComputerAndReturnsToThread() {
        PairingPreferences(app).saveAll(listOf(macPairing))
        val vmLink = PairingLink(epVm, ByteArray(32) { 7 }.base64Url(), vmId, "Build VM")
        val vmDialDigits = Channel<String>(Channel.UNLIMITED)
        val vmDialAnswer = CompletableDeferred<Admission>()
        val model =
            track(
                AppModel(
                    app,
                    routes = { address ->
                        if (address !is RiverPilotAddress.Iroh) error("only Iroh here")
                        object : DirectRoute {
                            override val hasConnectDeadline = false

                            override suspend fun admit(
                                request: RelayRequest,
                                claim: PairingClaim?,
                                confirm: (digits: String) -> Unit,
                            ): Admission {
                                if (claim != null) {
                                    confirm(vmDialDigits.receive())
                                    return vmDialAnswer.await()
                                }
                                return if (address.endpointId == epMac.endpointId) {
                                    Admission(
                                        socketServing(
                                            macId,
                                            "Studio Mac",
                                            macSnapshotWithReplicatedVmThread(),
                                        ),
                                        macPairing,
                                    )
                                } else {
                                    Admission(
                                        socketServing(
                                            vmId,
                                            "Build VM",
                                            vmSnapshotWithOwnedThread(),
                                        ),
                                        vmPairing,
                                    )
                                }
                            }
                        }
                    },
                    parseLink = { text ->
                        if (text == "vm-link") vmLink
                        else throw PairingLinkProblem("Malformed pairing link.")
                    },
                )
            )
        model.chooseOrderingHost(macId)
        compose.runOnUiThread { model.start() }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled { model.store.host(macId)?.hasCurrentSnapshot == true }
        compose.onNodeWithTag("thread-t-vm-1").assertIsDisplayed().performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("thread-host-not-paired").assertIsDisplayed()

        // Tap "Add this computer" and pair the VM.
        compose.onNodeWithTag("add-thread-computer").performClick()
        compose.waitForIdle()
        assertTrue(model.showAddComputer)
        assertEquals(PairingTarget(vmId, null), model.pairingTarget)

        val completionsBefore = model.pairingCompletions
        compose.onNodeWithTag("pairing-next").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("pairing-link").performTextInput("vm-link")
        compose.onNodeWithTag("pairing-connect").performClick()
        vmDialDigits.trySend("614209")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "614209" }
        vmDialAnswer.complete(
            Admission(socketServing(vmId, "Build VM", vmSnapshotWithOwnedThread()), vmPairing)
        )

        settled {
            model.pairingCompletions == completionsBefore + 1 &&
                !model.showAddComputer &&
                model.store.host(vmId)?.hasCurrentSnapshot == true
        }
        compose.waitForIdle()

        assertFalse(model.showAddComputer)
        assertNull(model.pairingTarget)
        assertEquals(ThreadKey(vmId, "t-vm-1"), model.route)
        compose.onNodeWithTag("thread-host-not-paired").assertDoesNotExist()
        compose.onNodeWithText("Ship Android APK").assertIsDisplayed()
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun rendersUnpairedThreadInLightAndDark() {
        PairingPreferences(app).saveAll(listOf(macPairing))
        val model =
            track(
                AppModel(
                    app,
                    relayClient =
                        relayServing(
                            macId,
                            "Studio Mac",
                            macSnapshotWithReplicatedVmThread(vmHostName = null),
                        ),
                )
            )
        compose.runOnUiThread { model.store.start() }
        var dark by mutableStateOf(false)
        compose.setContent {
            RiverPilotTheme(dark = dark) {
                ThreadScreen(
                    model = model,
                    key = ThreadKey(vmId, "t-vm-1"),
                    onBack = {},
                    onSettings = {},
                )
            }
        }
        settled { model.store.host(macId)?.hasCurrentSnapshot == true }
        compose.waitForIdle()

        val outDir = File("build/reports/unpaired-host").apply { mkdirs() }
        File(outDir, "unpaired-thread-android-light.png").outputStream().use {
            compose
                .onRoot()
                .captureToImage()
                .asAndroidBitmap()
                .compress(Bitmap.CompressFormat.PNG, 100, it)
        }
        compose.runOnIdle { dark = true }
        compose.waitForIdle()
        File(outDir, "unpaired-thread-android-dark.png").outputStream().use {
            compose
                .onRoot()
                .captureToImage()
                .asAndroidBitmap()
                .compress(Bitmap.CompressFormat.PNG, 100, it)
        }
    }
}
