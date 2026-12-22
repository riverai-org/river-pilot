package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.DirectPairOffer
import ai.river.pilot.PairingPreferences
import ai.river.pilot.R
import ai.river.pilot.kit.Admission
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.Delivery
import ai.river.pilot.kit.Direct
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DirectRefusal
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.IrohOffer
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.RelayError
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.RelayTiming
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.SidebarThread
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.UsageEvent
import ai.river.pilot.kit.UsageSink
import ai.river.pilot.kit.Warp
import ai.river.pilot.kit.WebSocketConnection
import ai.river.pilot.kit.base64Url
import android.app.Application
import android.content.Context
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import java.io.File
import java.io.IOException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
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
class ConnectDirectlyTest {
    @get:Rule val compose = createComposeRule()
    private val models = mutableListOf<AppModel>()
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    private val epHub =
        RiverPilotAddress.Iroh(
            "a".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.1:7842"),
        )
    private val epPeer =
        RiverPilotAddress.Iroh(
            "b".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.2:7842"),
        )
    private val hubId = "host-hub"
    private val peerId = "host-peer"
    private val hubPairing = DirectPairing(null, epHub, hubId, "Hub Desktop", "dev-hub")
    private val peerPairing = DirectPairing(null, epPeer, peerId, "Build VM", "dev-peer")
    private val secretCode = ByteArray(32) { 9 }.base64Url()
    private val validPeerLinkText = "river-pilot://pair?v=2&code=$secretCode&host=$peerId"
    private val validPeerLink = PairingLink(epPeer, secretCode, peerId, "Build VM")

    @After
    fun tearDown() {
        runBlocking { for (model in models) model.close() }
        models.clear()
    }

    private fun openComputers(model: AppModel) {
        compose.setContent { RiverPilotTheme { SettingsScreen(model, onDone = {}) } }
        compose.onNodeWithTag("settings-computers").assertIsDisplayed()
    }

    private fun track(model: AppModel): AppModel = model.also { models.add(it) }

    private fun settled(check: () -> Boolean) =
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            check()
        }

    private class ScriptedConnection(
        advertisedHosts: List<Pair<String, String>>,
        private val snapshots: Map<String, Snapshot>,
        private val onSnapshot: (suspend (host: String) -> Snapshot?)? = null,
        private val onDirectPair:
            (suspend (host: String, id: Long, args: JsonElement?) -> String?)? =
            null,
    ) : WebSocketConnection {
        val incoming = Channel<String>(Channel.UNLIMITED)
        val githubRequests = Channel<Long>(Channel.UNLIMITED)
        val directPairCalls = mutableListOf<Pair<String, JsonElement?>>()
        val snapshotCalls = mutableListOf<String>()
        val calls = mutableListOf<Triple<String, String, JsonElement?>>()
        @Volatile var closed = false
        @Volatile private var closeFailure: Exception? = null
        override val keepsItselfAlive: Boolean = true

        init {
            val frame = buildJsonObject {
                put("type", "hosts")
                putJsonArray("hosts") {
                    for ((id, name) in advertisedHosts) {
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
            incoming.trySend(frame.toString())
        }

        override suspend fun send(text: String) {
            val obj = RiverPilotJson.parseToJsonElement(text).jsonObject
            val host = obj["host"]?.jsonPrimitive?.content ?: return
            val id = obj["id"]?.jsonPrimitive?.long ?: return
            val call = obj["call"]?.jsonPrimitive?.content ?: return
            val args = obj["args"]
            synchronized(calls) { calls.add(Triple(host, call, args)) }
            when (call) {
                "snapshot" -> {
                    synchronized(snapshotCalls) { snapshotCalls.add(host) }
                    val snap =
                        onSnapshot?.invoke(host)
                            ?: snapshots[host]
                            ?: Snapshot(emptyList(), emptyList(), emptyList(), emptyMap())
                    val reply = buildJsonObject {
                        put("type", "result")
                        put("host", host)
                        put("id", id)
                        put(
                            "result",
                            RiverPilotJson.parseToJsonElement(RiverPilotJson.encodeToString(snap)),
                        )
                    }
                    incoming.trySend(reply.toString())
                }
                "github_cli_status" -> githubRequests.trySend(id)
                "direct_pair" -> {
                    synchronized(directPairCalls) { directPairCalls.add(host to args) }
                    onDirectPair?.invoke(host, id, args)?.let { incoming.trySend(it) }
                }
                else -> {
                    val reply = buildJsonObject {
                        put("type", "result")
                        put("host", host)
                        put("id", id)
                        put("result", buildJsonObject { put("ok", true) })
                    }
                    incoming.trySend(reply.toString())
                }
            }
        }

        override suspend fun receive(): String =
            incoming.receiveCatching().getOrNull() ?: throw (closeFailure ?: IOException("closed"))

        override suspend fun ping() = Unit

        fun closeWith(failure: Exception) {
            closeFailure = failure
            close()
        }

        override fun close() {
            closed = true
            incoming.close()
        }
    }

    private fun directPairResult(host: String, id: Long, replyHost: String, link: String): String =
        buildJsonObject {
                put("type", "result")
                put("host", host)
                put("id", id)
                put(
                    "result",
                    buildJsonObject {
                        put("link", link)
                        put("host", replyHost)
                        put("name", "Build VM")
                        put("expiresAt", 4_102_444_800L)
                    },
                )
            }
            .toString()

    private fun directPairError(host: String, id: Long, message: String): String =
        buildJsonObject {
                put("type", "error")
                put("host", host)
                put("id", id)
                put("error", message)
            }
            .toString()

    private fun snap(directPair: Boolean?, recoverable: Boolean? = null): Snapshot =
        Snapshot(
            threads = emptyList(),
            items = emptyList(),
            queued = emptyList(),
            alerts = emptyMap(),
            capabilities =
                Capabilities(directPair = directPair, directPairRecoverable = recoverable),
        )

    private fun autoSnap(): Snapshot = snap(directPair = true, recoverable = true)

    @Test
    fun happyPathTapConnectDirectlyPromotesToDirectAndSavesStandardPairing() =
        connectFromSettings(selected = peerId)

    @Test fun connectDirectlyFromSettingsKeepsSelectedHub() = connectFromSettings(selected = hubId)

    private fun connectFromSettings(selected: String) {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val gateRpc = CompletableDeferred<Unit>()
        val gateDial = CompletableDeferred<Admission>()
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true)),
                onDirectPair = { host, id, _ ->
                    gateRpc.await()
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val peerConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )

        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epPeer ->
                                        if (claim != null) gateDial.await()
                                        else Admission(peerConn, peerPairing)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { text ->
                        assertEquals(validPeerLinkText, text)
                        validPeerLink
                    },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        openComputers(model)

        settled { model.store.host(peerId)?.snapshot?.capabilities?.directPair == true }
        compose.runOnIdle { model.chooseOrderingHost(selected) }
        val completionsBefore = model.pairingCompletions
        compose.waitForIdle()

        // Only the proxied peer offers direct pairing.
        compose.onNodeWithTag("settings-computer-$peerId").performClick()
        compose
            .onNodeWithText(
                app.getString(
                    ai.river.pilot.R.string.settings_connect_detail,
                    checkNotNull(model.store.host(peerId)).name,
                )
            )
            .assertIsDisplayed()
        compose.onNodeWithTag("connect-directly-$peerId").assertIsDisplayed()
        compose.onNodeWithTag("connect-directly-$hubId").assertDoesNotExist()

        // Tap "Connect directly": shows inline progress and disables duplicate taps.
        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { model.directPairingHost == peerId }
        compose.waitForIdle()
        compose.onNodeWithText("Connecting…").assertIsDisplayed()
        compose.onNodeWithTag("connect-directly-$peerId").assertIsNotEnabled()
        assertEquals(AppModel.PairingState.Idle, model.pairingState)

        // Duplicate programmatic call while busy is ignored.
        compose.runOnIdle { model.connectDirectly(peerId) }

        // Complete RPC and direct Iroh admission.
        gateRpc.complete(Unit)
        gateDial.complete(Admission(peerConn, peerPairing))

        settled { model.isDirectlyPaired(peerId) && model.directPairingHost == null }
        settled { synchronized(peerConn.snapshotCalls) { peerId in peerConn.snapshotCalls } }
        compose.waitForIdle()

        // Exactly one direct_pair RPC with args: {}.
        val calls = synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.toList() }
        assertEquals(listOf(peerId to JsonObject(emptyMap())), calls)

        // Standard DirectPairing persisted with zero new required fields.
        assertEquals(listOf(hubPairing, peerPairing), model.pairings)
        assertEquals(listOf(hubPairing, peerPairing), PairingPreferences(app).loadAll())
        val rawSaved =
            app.getSharedPreferences("river-pilot-direct", Context.MODE_PRIVATE)
                .getString("pairings", null)
        val savedPeerJson =
            RiverPilotJson.parseToJsonElement(checkNotNull(rawSaved))
                .jsonArray
                .map { it.jsonObject }
                .first { it["hostId"]?.jsonPrimitive?.content == peerId }
        assertEquals(setOf("iroh", "irohFirst", "hostId", "hostName", "device"), savedPeerJson.keys)
        assertEquals(peerPairing, DirectPairing.from(savedPeerJson))

        // Action disappears once directly paired; preserves orderingHost and QR pairing state.
        compose.onNodeWithTag("connect-directly-$peerId").assertDoesNotExist()
        compose.onNodeWithTag("forget-computer-$peerId").assertIsDisplayed()
        assertEquals(selected, model.orderingHost)
        assertEquals(
            selected,
            resolveRootHostId(model.orderingHost, model.store.hosts.value, model.pairings),
        )
        assertEquals(
            selected,
            app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)
                .getString("sidebarOrderingHost", null),
        )
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertEquals(completionsBefore, model.pairingCompletions)
        assertNull(model.directPairErrors[peerId])
        assertNull(model.store.error.value)
        assertNull(model.notice)
        assertFalse(hubConn.closed)
        assertFalse(peerConn.closed)

        // Closing the desktop hub leaves the newly direct-paired computer online independently.
        hubConn.close()
        settled { model.store.host(hubId)?.online == false }
        assertTrue(model.store.host(peerId)?.online == true)
        assertFalse(peerConn.closed)
    }

    @Test
    fun refreshRetriesOnlyTheSuspendedDirectPairingWhileItsProxyIsOnline() {
        PairingPreferences(app).saveAll(listOf(hubPairing, peerPairing))
        val hub =
            ScriptedConnection(
                listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                mapOf(hubId to snap(null), peerId to snap(null)),
            )
        val peer = ScriptedConnection(listOf(peerId to "Build VM"), mapOf(peerId to snap(null)))
        val hubAttempts = AtomicInteger()
        val peerAttempts = AtomicInteger()
        val model =
            track(
                AppModel(
                    app,
                    routes = { address ->
                        object : DirectRoute {
                            override val hasConnectDeadline = false

                            override suspend fun admit(
                                request: RelayRequest,
                                claim: PairingClaim?,
                                confirm: (digits: String) -> Unit,
                            ): Admission {
                                if (address == epHub) {
                                    hubAttempts.incrementAndGet()
                                    return Admission(hub, hubPairing)
                                }
                                if (peerAttempts.incrementAndGet() == 1)
                                    throw DirectRefusal(Direct.CLOSE_OFF, "", "phones off")
                                return Admission(peer, peerPairing)
                            }
                        }
                    },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled {
            model.pairingStatuses.value[peerId]?.suspended == true &&
                model.store.host(peerId)?.hasCurrentSnapshot == true
        }
        openComputers(model)
        compose.onNodeWithTag("settings-computer-$peerId").performClick()
        val viaProxy =
            app.getString(R.string.settings_online) +
                app.getString(R.string.conversation_detail_separator) +
                app.getString(R.string.settings_via_computer)
        compose.onNodeWithText(viaProxy).assertIsDisplayed()
        compose.onNodeWithTag("settings-computer-refresh").performClick()
        settled {
            model.pairingStatuses.value[peerId]?.state == ConnectionState.Open &&
                synchronized(peer.snapshotCalls) { peerId in peer.snapshotCalls }
        }
        assertEquals(2, peerAttempts.get())
        assertEquals(1, hubAttempts.get())
        assertFalse(hub.closed)
    }

    @Test
    fun githubStatusChecksOnlyTheDirectRouteAndDiscardsStaleReplies() {
        PairingPreferences(app).saveAll(listOf(hubPairing, peerPairing))
        val supported = snap(null).copy(capabilities = Capabilities(githubCliStatus = true))
        val hub =
            ScriptedConnection(
                listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                mapOf(hubId to snap(null), peerId to supported),
            )
        val peer = ScriptedConnection(listOf(peerId to "Build VM"), mapOf(peerId to supported))
        val model =
            track(
                AppModel(
                    app,
                    routes = { address ->
                        object : DirectRoute {
                            override val hasConnectDeadline = false

                            override suspend fun admit(
                                request: RelayRequest,
                                claim: PairingClaim?,
                                confirm: (digits: String) -> Unit,
                            ): Admission =
                                if (address == epHub) Admission(hub, hubPairing)
                                else Admission(peer, peerPairing)
                        }
                    },
                    timing = fastRelayTiming.copy(firstBackoff = 120_000, maxBackoff = 120_000),
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled { model.store.hosts.value.count { it.hasCurrentSnapshot } == 2 }
        openComputers(model)
        assertTrue(peer.githubRequests.tryReceive().isFailure)
        compose.onNodeWithTag("settings-computer-$peerId").performClick()
        fun request(): Long {
            var id: Long? = null
            settled {
                id = peer.githubRequests.tryReceive().getOrNull()
                id != null
            }
            return checkNotNull(id)
        }
        fun reply(id: Long, state: String) {
            peer.incoming.trySend(
                """{"type":"result","host":"$peerId","id":$id,"result":{"state":"$state","login":"ada","version":"2.4","path":"/bin/gh","checkedAt":"2026-01-01T10:00:00Z","lastSyncAt":"2026-01-01T09:59:00Z"}}"""
            )
        }
        fun displayed(text: String) {
            settled { compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty() }
            compose.onNodeWithText(text).assertIsDisplayed()
        }
        val first = request()
        displayed("Checking…")
        reply(first, "connected")
        displayed("Connected")
        compose.onNodeWithText("Path: /bin/gh").assertDoesNotExist()
        compose.onNodeWithText("GitHub").performClick()
        displayed("Connected as @ada")
        displayed("Path: /bin/gh")
        displayed("GitHub CLI: 2.4")
        compose.onNodeWithText("Checked:", substring = true).assertIsDisplayed()
        compose.onNodeWithText("Last successful PR sync:", substring = true).assertIsDisplayed()
        val retry = compose.onNodeWithText("Check again")
        retry.performClick()
        val stale = request()
        retry.assertIsNotEnabled()
        compose.onNodeWithText("Connected as @ada").assertDoesNotExist()
        compose.runOnIdle { model.store.resync(peerId) }
        val next = request()
        reply(next, "signedOut")
        displayed("Signed out")
        reply(stale, "connected")
        compose.onNodeWithText("GitHub").performClick()
        compose.onNodeWithText("gh auth login", substring = true).assertIsDisplayed()
        retry.performClick()
        reply(request(), "notFound")
        displayed("CLI not found")
        compose.onNodeWithText("Install GitHub CLI", substring = true).assertIsDisplayed()
        retry.performClick()
        reply(request(), "unavailable")
        displayed("Status unavailable")
        compose.onNodeWithText("gh auth status", substring = true).assertIsDisplayed()
        retry.performClick()
        peer.incoming.trySend(directPairError(peerId, request(), "private error"))
        displayed("Status unavailable")
        compose.onNodeWithText("private error", substring = true).assertDoesNotExist()
        val generation = checkNotNull(model.store.host(peerId)).syncGeneration
        peer.close()
        settled {
            val host = model.store.host(peerId)
            host?.hasCurrentSnapshot == true && host.syncGeneration > generation
        }
        compose.onNodeWithText("GitHub").assertDoesNotExist()
        assertNull(model.store.githubCliCheck(peerId))
        assertTrue(hub.calls.none { it.second == "github_cli_status" })
        val checks = peer.calls.filter { it.second == "github_cli_status" }
        assertEquals(6, checks.size)
        assertTrue(checks.all { it.first == peerId && it.third == JsonObject(emptyMap()) })
    }

    @Test
    fun capabilityGatingHidesActionWhenFalseOmittedOrDirectlyPaired() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val hubConn =
            ScriptedConnection(
                advertisedHosts =
                    listOf(
                        hubId to "Hub Desktop",
                        "host-false" to "Disabled VM",
                        "host-omitted" to "Legacy VM",
                        "host-true" to "Capable VM",
                    ),
                snapshots =
                    mapOf(
                        hubId to snap(true),
                        "host-false" to snap(false),
                        "host-omitted" to snap(null),
                        "host-true" to snap(true),
                    ),
            )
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
                            ): Admission = Admission(hubConn, hubPairing)
                        }
                    },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        openComputers(model)

        settled { model.store.hosts.value.count { it.online && it.snapshot != null } == 4 }
        compose.waitForIdle()

        for (id in listOf(hubId, "host-false", "host-omitted")) {
            compose.onNodeWithTag("settings-computer-$id").performClick()
            compose.onNodeWithTag("connect-directly-$id").assertDoesNotExist()
            compose.onNodeWithTag("settings-back").performClick()
        }
        compose.onNodeWithTag("settings-computer-host-true").performClick()
        compose.onNodeWithTag("connect-directly-host-true").assertIsDisplayed()
    }

    @Test
    fun rejectsReplyHostMismatchParsedHostMismatchAndNonIrohLinkBeforeDialing() {
        // Verify DirectPairOffer redacts link in toString().
        val offerString = DirectPairOffer(validPeerLinkText, peerId).toString()
        assertFalse(offerString.contains(secretCode))
        assertFalse(offerString.contains("river-pilot://"))

        PairingPreferences(app).saveAll(listOf(hubPairing))
        val peerDials = AtomicInteger(0)
        var nextReplyHost = "host-other"
        var nextParsedLink = validPeerLink
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true)),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = nextReplyHost, link = validPeerLinkText)
                },
            )
        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    else -> {
                                        peerDials.incrementAndGet()
                                        error("must never dial mismatched or non-Iroh link")
                                    }
                                }
                        }
                    },
                    parseLink = { nextParsedLink },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        openComputers(model)
        settled { model.store.host(peerId)?.snapshot?.capabilities?.directPair == true }
        compose.onNodeWithTag("settings-computer-$peerId").performClick()

        // (a) reply.host != targetHostId rejected before dialing.
        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { model.directPairingHost == null && model.directPairErrors[peerId] != null }
        assertEquals(0, peerDials.get())
        assertEquals(listOf(hubPairing), model.pairings)
        assertFalse(model.directPairErrors[peerId]!!.contains(secretCode))
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertNull(model.notice)
        assertNull(model.store.error.value)
        compose.onNodeWithTag("connect-directly-error-$peerId").assertIsDisplayed()

        // (b) reply.host == target, but parsed.host != target rejected BEFORE dialing.
        nextReplyHost = peerId
        nextParsedLink = PairingLink(epPeer, secretCode, "host-spoofed", "Spoofed VM")
        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { model.directPairingHost == null && model.directPairErrors[peerId] != null }
        assertEquals(0, peerDials.get())
        assertEquals(listOf(hubPairing), model.pairings)
        assertFalse(model.directPairErrors[peerId]!!.contains(secretCode))
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertNull(model.notice)
        assertNull(model.store.error.value)

        // (c) Non-Iroh (v=1 pinned wss://) link rejected BEFORE dialing.
        nextParsedLink =
            PairingLink(
                RiverPilotAddress.Pinned("wss://192.0.2.9:7842/client", ByteArray(32) { 3 }),
                secretCode,
                peerId,
                "Build VM",
            )
        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { model.directPairingHost == null && model.directPairErrors[peerId] != null }
        assertEquals(0, peerDials.get())
        assertEquals(listOf(hubPairing), model.pairings)
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertNull(model.notice)
        assertNull(model.store.error.value)

        // (d) Iroh endpoint colliding with an already-paired computer rejected BEFORE dialing.
        nextParsedLink = PairingLink(epHub, secretCode, peerId, "Build VM")
        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { model.directPairingHost == null && model.directPairErrors[peerId] != null }
        assertEquals(0, peerDials.get())
        assertEquals(listOf(hubPairing), model.pairings)
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertNull(model.notice)
        assertNull(model.store.error.value)

        // Hub proxy stays alive and serving the proxied host.
        assertFalse(hubConn.closed)
        assertTrue(model.store.host(peerId)?.online == true)
    }

    @Test
    fun rejectsWelcomeHostIdMismatchBeforeSavingAndKeepsHubProxyIntact() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val peerDials = AtomicInteger(0)
        // Malicious peer tries to impersonate the hub itself (host-hub) to clobber the hub slot.
        val spoofedConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Evil Hub"),
                snapshots = mapOf(hubId to snap(null)),
            )
        val spoofedPairing = DirectPairing(null, epPeer, hubId, "Evil Hub", "dev-evil")
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true)),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epPeer -> {
                                        peerDials.incrementAndGet()
                                        Admission(spoofedConn, spoofedPairing)
                                    }
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        openComputers(model)
        settled { model.store.host(peerId)?.snapshot?.capabilities?.directPair == true }
        compose.onNodeWithTag("settings-computer-$peerId").performClick()

        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { model.directPairingHost == null && model.directPairErrors[peerId] != null }
        compose.waitForIdle()

        assertTrue(spoofedConn.closed)
        assertEquals(1, peerDials.get())
        assertEquals(listOf(hubPairing), model.pairings)
        assertEquals(listOf(hubPairing), PairingPreferences(app).loadAll())
        assertFalse(model.isDirectlyPaired(peerId))
        assertFalse(hubConn.closed)
        assertTrue(model.store.host(peerId)?.online == true)
        assertNull(model.store.error.value)
        assertNull(model.notice)
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        compose.onNodeWithTag("connect-directly-error-$peerId").assertIsDisplayed()
    }

    @Test
    fun rejectsUnexpectedAwaitingApprovalCancelsDialAndKeepsHubProxy() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val dialCancelled = AtomicBoolean(false)
        val peerDials = AtomicInteger(0)
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true)),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epPeer -> {
                                        peerDials.incrementAndGet()
                                        confirm("654321")
                                        try {
                                            awaitCancellation()
                                        } catch (e: CancellationException) {
                                            dialCancelled.set(true)
                                            throw e
                                        }
                                    }
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        openComputers(model)
        settled { model.store.host(peerId)?.snapshot?.capabilities?.directPair == true }
        compose.onNodeWithTag("settings-computer-$peerId").performClick()

        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled {
            dialCancelled.get() &&
                model.directPairingHost == null &&
                model.directPairErrors[peerId] != null
        }

        assertEquals(1, peerDials.get())
        assertEquals(listOf(hubPairing), model.pairings)
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertNull(model.notice)
        assertNull(model.store.error.value)
        assertFalse(hubConn.closed)
        assertTrue(model.store.host(peerId)?.online == true)
    }

    @Test
    fun directPairRpcErrorAndTimeoutKeepProxyWithoutStoreErrorOrRetries() {
        val hubWss = RiverPilotAddress.Pinned("wss://hub.example:7842/client", ByteArray(32) { 1 })
        val hubWssPairing = DirectPairing(hubWss, null, hubId, "Hub Desktop", "dev-hub")
        val hubMovedPairing = DirectPairing(hubWss, epHub, hubId, "Hub Desktop", "dev-hub")
        PairingPreferences(app).saveAll(listOf(hubWssPairing))
        val peerDials = AtomicInteger(0)
        val timeoutRpcSent = CompletableDeferred<Unit>()
        val replacementReady = CompletableDeferred<Unit>()
        val hubIrohAdmitted = AtomicBoolean(false)
        var mode = "error"
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true)),
                onDirectPair = { host, id, _ ->
                    when (mode) {
                        "error" -> directPairError(host, id, "Phones are turned off on Build VM")
                        "timeout" -> {
                            timeoutRpcSent.complete(Unit)
                            null
                        }
                        else ->
                            directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                    }
                },
            )
        val hubConn2 =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true)),
            )
        val fastTimeoutTiming =
            RelayTiming(
                connectTimeout = 300,
                firstBackoff = 20,
                maxBackoff = 50,
                pingEvery = 60_000,
                pongTimeout = 10_000,
                stableConnection = 60_000,
            )
        val model =
            track(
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
                                    hubWss ->
                                        Admission(hubConn, hubWssPairing, IrohOffer.Offered(epHub))
                                    epHub -> {
                                        replacementReady.await()
                                        hubIrohAdmitted.set(true)
                                        Admission(hubConn2, hubMovedPairing)
                                    }
                                    else -> {
                                        peerDials.incrementAndGet()
                                        error("must not dial on RPC error/timeout")
                                    }
                                }
                        }
                    },
                    timing = fastTimeoutTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        openComputers(model)
        settled { model.store.host(peerId)?.snapshot?.capabilities?.directPair == true }
        compose.onNodeWithTag("settings-computer-$peerId").performClick()

        // (a) RPC error (e.g. phones off / revoked) shows inline error, never store.error, zero
        // retries.
        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { model.directPairingHost == null && model.directPairErrors[peerId] != null }
        compose.waitForIdle()

        assertEquals("Phones are turned off on Build VM", model.directPairErrors[peerId])
        compose.onNodeWithTag("connect-directly-error-$peerId").assertIsDisplayed()
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertNull(model.store.error.value)
        assertNull(model.notice)
        assertEquals(0, peerDials.get())
        assertEquals(1, synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.size })
        assertFalse(hubConn.closed)
        assertTrue(model.store.host(peerId)?.online == true)

        // (b) RPC timeout cleans up pending WITHOUT a late reply so a ready transport replacement
        // (wss:// -> Iroh move) completes via swapIfIdle(), shows inline error, and leaves
        // store.error / QR state clean.
        mode = "timeout"
        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { timeoutRpcSent.isCompleted && model.directPairingHost == peerId }
        replacementReady.complete(Unit)
        settled { hubIrohAdmitted.get() }
        assertFalse(hubConn.closed)
        ShadowLooper.idleMainLooper(350, TimeUnit.MILLISECONDS)
        settled { model.directPairingHost == null && model.directPairErrors[peerId] != null }
        settled { hubConn.closed && model.pairings.single().irohFirst }
        settled { model.store.host(peerId)?.online == true }
        assertNotNull(model.directPairErrors[peerId])
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertNull(model.notice)
        assertNull(model.store.error.value)
        assertEquals(0, peerDials.get())
        assertEquals(2, synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.size })
        assertFalse(hubConn2.closed)
    }

    @Test
    fun dialFailureShowsInlineErrorWithoutMutatingQrPairingNoticeOrStoreError() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val peerDials = AtomicInteger(0)
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true)),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epPeer -> {
                                        peerDials.incrementAndGet()
                                        throw RelayError.NoPath("no direct route")
                                    }
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        openComputers(model)
        settled { model.store.host(peerId)?.snapshot?.capabilities?.directPair == true }
        compose.onNodeWithTag("settings-computer-$peerId").performClick()

        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { model.directPairingHost == null && model.directPairErrors[peerId] != null }
        compose.waitForIdle()

        assertEquals(1, peerDials.get())
        assertEquals(listOf(hubPairing), model.pairings)
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertNull(model.notice)
        assertNull(model.store.error.value)
        assertFalse(hubConn.closed)
        assertTrue(model.store.host(peerId)?.online == true)
        compose.onNodeWithTag("connect-directly-error-$peerId").assertIsDisplayed()
    }

    @Test
    fun refusesConnectDirectlyWhileManualQrPairingActiveAndClearsErrorOnQrPairAndForget() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val allowQr = CompletableDeferred<Admission>()
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true)),
                onDirectPair = { host, id, _ ->
                    directPairError(host, id, "Direct pair temporarily unavailable")
                },
            )
        val peerConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epPeer -> {
                                        if (claim != null) {
                                            confirm("777888")
                                            allowQr.await()
                                        } else {
                                            Admission(peerConn, peerPairing)
                                        }
                                    }
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        openComputers(model)
        settled { model.store.host(peerId)?.snapshot?.capabilities?.directPair == true }
        compose.onNodeWithTag("settings-computer-$peerId").performClick()

        // First trigger a direct-pair error on peerId.
        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { model.directPairingHost == null && model.directPairErrors[peerId] != null }
        assertEquals(1, synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.size })

        // Start a manual QR pairing attempt: connectDirectly must be disabled and refused without
        // cancelling the active QR attempt.
        compose.runOnIdle { model.pair(validPeerLink) }
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "777888" }
        compose.waitForIdle()
        compose.onNodeWithTag("connect-directly-$peerId").assertIsNotEnabled()

        compose.runOnIdle { model.connectDirectly(peerId) }
        compose.waitForIdle()
        assertNull(model.directPairingHost)
        assertEquals(1, synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.size })
        assertEquals(AppModel.PairingState.Pairing("Build VM", "777888"), model.pairingState)

        // Completing the manual QR pairing clears the prior directPairError for peerId.
        allowQr.complete(Admission(peerConn, peerPairing))
        settled {
            model.isDirectlyPaired(peerId) && model.pairingState == AppModel.PairingState.Idle
        }
        assertNull(model.directPairErrors[peerId])

        // Forgetting a computer also clears any directPairError entry for it.
        compose.runOnIdle {
            model.directPairErrors[peerId] = "stale error"
            model.forget(peerId)
        }
        settled { !model.isDirectlyPaired(peerId) }
        assertNull(model.directPairErrors[peerId])
    }

    @Test
    fun delayedDirectPairRpcAfterBackgroundedDoesNotCancelBackgroundPause() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val hubConnections = mutableListOf<ScriptedConnection>()
        val rpcRequestId = CompletableDeferred<Long>()
        val dialStarted = CompletableDeferred<Unit>()
        val dialCancelled = AtomicBoolean(false)
        val peerDials = AtomicInteger(0)
        var hubMode = "hold"
        val model =
            track(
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
                                    epHub -> {
                                        val conn =
                                            ScriptedConnection(
                                                advertisedHosts =
                                                    listOf(
                                                        hubId to "Hub Desktop",
                                                        peerId to "Build VM",
                                                    ),
                                                snapshots =
                                                    mapOf(
                                                        hubId to snap(null),
                                                        peerId to snap(true),
                                                    ),
                                                onDirectPair = { host, id, _ ->
                                                    if (hubMode == "hold") {
                                                        rpcRequestId.complete(id)
                                                        null
                                                    } else {
                                                        directPairResult(
                                                            host,
                                                            id,
                                                            replyHost = peerId,
                                                            link = validPeerLinkText,
                                                        )
                                                    }
                                                },
                                            )
                                        synchronized(hubConnections) { hubConnections.add(conn) }
                                        Admission(conn, hubPairing)
                                    }
                                    epPeer -> {
                                        peerDials.incrementAndGet()
                                        dialStarted.complete(Unit)
                                        try {
                                            awaitCancellation()
                                        } catch (e: CancellationException) {
                                            dialCancelled.set(true)
                                            throw e
                                        }
                                    }
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    backgroundPauseDelayMillis = 100L,
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        openComputers(model)
        settled { model.store.host(peerId)?.snapshot?.capabilities?.directPair == true }
        compose.onNodeWithTag("settings-computer-$peerId").performClick()
        val firstHub = synchronized(hubConnections) { hubConnections.single() }

        // (a) Background while direct_pair RPC is pending, then deliver a delayed reply before the
        // grace window expires: must never dial or cancel pauseJob, and pause must still fire.
        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { rpcRequestId.isCompleted && model.directPairingHost == peerId }
        val pendingId = runBlocking { rpcRequestId.await() }

        compose.runOnUiThread { model.backgrounded() }
        assertNull(model.directPairingHost)
        assertFalse(firstHub.closed)

        firstHub.incoming.trySend(
            directPairResult(peerId, pendingId, replyHost = peerId, link = validPeerLinkText)
        )
        ShadowLooper.idleMainLooper(150, TimeUnit.MILLISECONDS)
        settled { firstHub.closed }
        assertEquals(0, peerDials.get())
        assertFalse(model.isDirectlyPaired(peerId))
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertNull(model.notice)
        assertNull(model.store.error.value)
        assertNull(model.directPairErrors[peerId])

        // (b) Foreground, resume, enter the direct-pair dial phase, then background: cancels the
        // direct-pair dial and still pauses the hub connection after the grace window.
        hubMode = "reply"
        compose.runOnUiThread { model.foregrounded() }
        settled {
            // The cached snapshot still advertises direct pairing before the hub reconnects.
            synchronized(hubConnections) { hubConnections.size >= 2 } &&
                model.store.host(peerId)?.let {
                    it.hasCurrentSnapshot && model.canConnectDirectly(it)
                } == true
        }
        val secondHub = synchronized(hubConnections) { hubConnections.last() }

        compose.onNodeWithTag("connect-directly-$peerId").performClick()
        settled { dialStarted.isCompleted && model.directPairingHost == peerId }
        compose.runOnUiThread { model.backgrounded() }
        ShadowLooper.idleMainLooper(150, TimeUnit.MILLISECONDS)
        settled { dialCancelled.get() && secondHub.closed }
        assertNull(model.directPairingHost)
        assertEquals(1, peerDials.get())
        assertFalse(model.isDirectlyPaired(peerId))
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertNull(model.notice)
        assertNull(model.store.error.value)
    }

    @Test
    fun sleepingDesktopStillOrdersAllComputersWhileTheVmServesTheThreads() {
        PairingPreferences(app).saveAll(listOf(hubPairing, peerPairing))
        val model = track(AppModel(app, autoDirectPair = false))
        val warps = listOf(Warp("a", "A", 0), Warp("b", "B", 1))
        val desktop =
            listOf("b2" to "b", "loose" to null, "a" to "a", "b1" to "b").mapIndexed { i, (id, warp)
                ->
                SidebarThread(
                    id,
                    peerId,
                    id,
                    Placement.Active,
                    i,
                    warp,
                    status = ThreadStatus.Idle,
                    unread = false,
                )
            }
        val owner =
            desktop
                .sortedBy { it.id }
                .mapIndexed { i, row -> row.copy(position = i, status = ThreadStatus.Running) }
        val stale = desktop.first().copy(id = "removed", warp = "a", position = -1)
        val hub =
            HostState(
                hubId,
                "Desktop",
                false,
                0,
                snap(null).copy(sidebarThreads = desktop + stale),
                warps,
            )
        val vm =
            HostState(
                peerId,
                "VM",
                true,
                0,
                snap(null).copy(threads = owner.map { it.thread }, sidebarThreads = owner),
                warps,
                syncGeneration = 1,
            )
        val hosts = listOf(vm, hub)
        val preferred = model.unifiedOrderingHost(hosts)
        val sections = ThreadTriage.sections(hosts, null, Placement.Active, preferred)
        assertEquals(
            listOf(listOf("b2", "b1"), listOf("loose"), listOf("a")),
            sections.map { it.rows.map { r -> r.thread.id } },
        )
        assertTrue(
            sections
                .flatMap { it.rows }
                .all { it.hostOnline && it.thread.status == ThreadStatus.Running }
        )
        assertEquals(peerId, model.selectedHost(hosts)?.id)
        assertEquals(
            listOf("a", "b", null),
            ThreadTriage.sections(hosts, peerId, Placement.Active, preferred).map { it.warpId },
        )
    }

    @Test
    fun directUpgradeFromSingleHubSwitchesDefaultOrderingToAllComputersAndSurvivesHubOffline() {
        // 1. Single paired hub with default orderingHost == hubId: upgrading linked VM switches to
        // ALL_HOSTS so closing the hub keeps header, sidebar, and New Message working on the VM.
        PairingPreferences(app).saveAll(listOf(hubPairing))
        app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)
            .edit()
            .putString("sidebarOrderingHost", hubId)
            .commit()
        val vmThread =
            RiverPilotThread(
                id = "t-vm-live",
                title = "VM task created while laptop closed",
                cwd = "/vm",
                model = "m",
                placement = Placement.Active,
                position = 0,
                status = ThreadStatus.Idle,
                unread = false,
            )
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true)),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val peerConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots =
                    mapOf(
                        peerId to
                            Snapshot(
                                threads = listOf(vmThread),
                                items = emptyList(),
                                queued = emptyList(),
                                alerts = emptyMap(),
                                capabilities = Capabilities(newThreads = true),
                            )
                    ),
            )
        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epPeer -> Admission(peerConn, peerPairing)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled { model.store.host(peerId)?.snapshot?.capabilities?.directPair == true }
        assertEquals(hubId, model.orderingHost)

        compose.runOnUiThread { model.connectDirectly(peerId) }
        settled { model.isDirectlyPaired(peerId) && model.directPairingHost == null }
        settled { model.store.host(peerId)?.thread("t-vm-live") != null }

        assertEquals(ThreadGrouping.ALL_HOSTS, model.orderingHost)
        assertEquals(
            ThreadGrouping.ALL_HOSTS,
            app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)
                .getString("sidebarOrderingHost", null),
        )

        // Hub closes: root header tracks All computers (null), VM thread stays visible in unified
        // sections, and unifiedOrderingHost resolves to online Build VM.
        hubConn.close()
        settled { model.store.host(hubId)?.online == false }
        val hosts = model.store.hosts.value
        assertNull(resolveRootHostId(model.orderingHost, hosts, model.pairings))
        assertEquals(peerId, model.unifiedOrderingHost(hosts))
        val sections =
            ThreadTriage.sections(
                hosts,
                null,
                Placement.Active,
                model.unifiedOrderingHost(hosts),
                model.pairings.associate { it.hostId to it.hostName },
            )
        assertTrue(sections.flatMap { it.rows }.any { it.thread.id == "t-vm-live" })
    }

    @Test
    fun directUpgradeFromMultiplePairingsPreservesExplicitHubFilter() {
        val epThird =
            RiverPilotAddress.Iroh(
                "c".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.3:7842"),
            )
        val thirdId = "host-third"
        val thirdPairing = DirectPairing(null, epThird, thirdId, "Second Mac", "dev-third")
        PairingPreferences(app).saveAll(listOf(hubPairing, thirdPairing))
        app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)
            .edit()
            .putString("sidebarOrderingHost", hubId)
            .commit()
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true)),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val thirdConn =
            ScriptedConnection(
                advertisedHosts = listOf(thirdId to "Second Mac"),
                snapshots = mapOf(thirdId to snap(null)),
            )
        val peerConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epThird -> Admission(thirdConn, thirdPairing)
                                    epPeer -> Admission(peerConn, peerPairing)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled { model.store.host(peerId)?.snapshot?.capabilities?.directPair == true }
        assertEquals(hubId, model.orderingHost)

        compose.runOnUiThread { model.connectDirectly(peerId) }
        settled { model.isDirectlyPaired(peerId) && model.directPairingHost == null }
        assertEquals(hubId, model.orderingHost)
    }

    @Test
    fun directUpgradeFromSingleHubPreservesOtherProxiedHostFilter() {
        val otherId = "host-other"
        PairingPreferences(app).saveAll(listOf(hubPairing))
        app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)
            .edit()
            .putString("sidebarOrderingHost", otherId)
            .commit()
        val hubConn =
            ScriptedConnection(
                advertisedHosts =
                    listOf(hubId to "Hub Desktop", peerId to "Build VM", otherId to "Other VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true), otherId to snap(null)),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val peerConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epPeer -> Admission(peerConn, peerPairing)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled {
            model.store.host(peerId)?.snapshot?.capabilities?.directPair == true &&
                model.store.host(otherId) != null
        }
        assertEquals(otherId, model.orderingHost)

        compose.runOnUiThread { model.connectDirectly(peerId) }
        settled { model.isDirectlyPaired(peerId) && model.directPairingHost == null }
        assertEquals(otherId, model.orderingHost)
    }

    @Test
    fun directUpgradeFromSingleHubSwitchesEmptyOrderingToAllComputers() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)
            .edit()
            .remove("sidebarOrderingHost")
            .commit()
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to snap(true)),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val peerConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epPeer -> Admission(peerConn, peerPairing)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled { model.store.host(peerId)?.snapshot?.capabilities?.directPair == true }
        assertEquals("", model.orderingHost)

        compose.runOnUiThread { model.connectDirectly(peerId) }
        settled { model.isDirectlyPaired(peerId) && model.directPairingHost == null }
        assertEquals(ThreadGrouping.ALL_HOSTS, model.orderingHost)
    }

    @Test
    fun autoDirectPairEndToEndFailoverWhenLaptopOfflineKeepsVmInteractiveAndCalmBanner() {
        // 1. Phone paired ONLY with laptop hub, default orderingHost == hubId, autoDirectPair =
        // true (default).
        PairingPreferences(app).saveAll(listOf(hubPairing))
        app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)
            .edit()
            .putString("sidebarOrderingHost", hubId)
            .commit()
        val vmThread =
            RiverPilotThread(
                id = "t-vm-live",
                title = "VM build running independently",
                cwd = "/vm",
                model = "m",
                placement = Placement.Active,
                position = 0,
                status = ThreadStatus.Running,
                unread = false,
            )
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to autoSnap()),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val peerConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots =
                    mapOf(
                        peerId to
                            Snapshot(
                                threads = listOf(vmThread),
                                items = emptyList(),
                                queued = emptyList(),
                                alerts = emptyMap(),
                                capabilities = Capabilities(newThreads = true),
                            )
                    ),
            )
        val hubDialCount = AtomicInteger(0)
        val holdHubRetry = CompletableDeferred<Unit>()
        val model =
            track(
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
                                    epHub -> {
                                        val attempt = hubDialCount.incrementAndGet()
                                        if (attempt == 1) Admission(hubConn, hubPairing)
                                        else {
                                            holdHubRetry.await()
                                            throw RelayError.NoPath("laptop asleep")
                                        }
                                    }
                                    epPeer -> Admission(peerConn, peerPairing)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                )
            )
        val completionsBefore = model.pairingCompletions
        compose.runOnUiThread { model.store.start() }

        // 2. Phone automatically direct-pairs with VM silently (zero taps) and switches to
        // All computers.
        settled { model.isDirectlyPaired(peerId) && model.directPairingHost == null }
        settled { model.store.host(peerId)?.thread("t-vm-live") != null }
        assertEquals(listOf(hubPairing, peerPairing), model.pairings)
        assertEquals(ThreadGrouping.ALL_HOSTS, model.orderingHost)
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertEquals(completionsBefore, model.pairingCompletions)
        assertNull(model.notice)
        assertNull(model.store.error.value)
        assertTrue(model.directPairErrors.isEmpty())

        // 3. Laptop hub closes and enters automatic background retry
        // (retrying == true, state == Connecting).
        hubConn.close()
        settled {
            model.store.host(hubId)?.online == false &&
                hubDialCount.get() >= 2 &&
                model.pairingStatuses.value[hubId]?.let {
                    it.retrying && it.state == ConnectionState.Connecting
                } == true
        }

        // 4. Header stays All computers (connected), VM live thread renders, retrying laptop shows
        // calm offline banner (no spinner).
        val hosts = model.store.hosts.value
        assertNull(resolveRootHostId(model.orderingHost, hosts, model.pairings))
        assertEquals(peerId, model.unifiedOrderingHost(hosts))
        val sections =
            ThreadTriage.sections(
                hosts,
                null,
                Placement.Active,
                model.unifiedOrderingHost(hosts),
                model.pairings.associate { it.hostId to it.hostName },
            )
        assertTrue(sections.flatMap { it.rows }.any { it.thread.id == "t-vm-live" })
        val emptyState =
            resolveThreadListEmptyState(
                hosts,
                model.store.connection.value,
                model.store.hostConnections.value,
                model.pairingStatuses.value,
                hasPairings = model.pairings.isNotEmpty(),
                fallbackHostId = null,
            )
        val banner =
            resolveSyncBannerState(
                hosts,
                model.store.connection.value,
                model.store.hostConnections.value,
                model.pairingStatuses.value,
                hasRows = true,
                emptyState = emptyState,
            )
        assertEquals(
            SyncBannerState.HostStatus(SyncBannerState.Kind.Offline, "Hub Desktop", 1),
            banner,
        )
        assertFalse(banner!!.isBusy)

        // 5. Phone stays directly connected to VM and can send, steer, and create_thread directly
        // on VM.
        compose.runOnUiThread {
            model.store.send(
                peerId,
                "t-vm-live",
                "queued follow-up",
                request = "req-send",
                delivery = Delivery.Queue,
            )
            model.store.send(
                peerId,
                "t-vm-live",
                "urgent steer",
                request = "req-steer",
                delivery = Delivery.Steer,
            )
        }
        val createdKey = runBlocking {
            model.store.startThread(peerId, "t-vm-new", "req-new", "Start task while laptop closed")
        }
        assertEquals(peerId, createdKey.host)
        settled {
            synchronized(peerConn.calls) {
                peerConn.calls.count { it.first == peerId && it.second == "act" } >= 2 &&
                    peerConn.calls.any { it.first == peerId && it.second == "create_thread" }
            }
        }
        val peerActs =
            synchronized(peerConn.calls) {
                peerConn.calls
                    .filter { it.first == peerId && it.second == "act" }
                    .map { it.third.toString() }
            }
        assertTrue(peerActs.any { it.contains("req-send") })
        assertTrue(peerActs.any { it.contains("req-steer") })
        assertFalse(
            synchronized(hubConn.calls) {
                hubConn.calls.any {
                    it.first == peerId && (it.second == "act" || it.second == "create_thread")
                }
            }
        )
        holdHubRetry.complete(Unit)
    }

    @Test
    fun autoDirectPairSerializesMultipleVmsInSortedOrderAndContinuesAfterQuietFailure() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val epA =
            RiverPilotAddress.Iroh(
                "c".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.3:7842"),
            )
        val epB =
            RiverPilotAddress.Iroh(
                "d".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.4:7842"),
            )
        val epGate =
            RiverPilotAddress.Iroh(
                "e".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.5:7842"),
            )
        val vmA = "host-vm-a"
        val vmB = "host-vm-b"
        val linkA = PairingLink(epA, secretCode, vmA, "VM A")
        val linkB = PairingLink(epB, secretCode, vmB, "VM B")
        val linkGate = PairingLink(epGate, secretCode, "host-gate", "Gate")
        val pairingB = DirectPairing(null, epB, vmB, "VM B", "dev-b")
        val snapGate = CompletableDeferred<Unit>()
        val rpcGateA = CompletableDeferred<Unit>()
        val rpcStartedA = CompletableDeferred<Unit>()
        val hubConn =
            ScriptedConnection(
                // Advertise B before A to prove deterministic sorted ID order when both
                // are eligible.
                advertisedHosts = listOf(hubId to "Hub Desktop", vmB to "VM B", vmA to "VM A"),
                snapshots = mapOf(hubId to snap(null), vmA to autoSnap(), vmB to autoSnap()),
                onSnapshot = { host ->
                    if (host == vmA || host == vmB) snapGate.await()
                    if (host == hubId) snap(null) else autoSnap()
                },
                onDirectPair = { host, id, _ ->
                    when (host) {
                        vmA -> {
                            rpcStartedA.complete(Unit)
                            rpcGateA.await()
                            directPairError(host, id, "VM A temporarily busy")
                        }
                        vmB -> directPairResult(host, id, replyHost = vmB, link = "link-b")
                        else -> error("unexpected host $host")
                    }
                },
            )
        val connB =
            ScriptedConnection(
                advertisedHosts = listOf(vmB to "VM B"),
                snapshots = mapOf(vmB to snap(null)),
            )
        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epB -> Admission(connB, pairingB)
                                    epGate -> awaitCancellation()
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { if (it == "link-a") linkA else linkB },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled { model.store.host(hubId)?.syncGeneration == 1 }
        // Hold auto scheduling with an active manual pairing while both VM snapshots land so
        // scheduleAutoDirectPair sees both current snapshots together.
        compose.runOnUiThread { model.pair(linkGate) }
        settled { model.pairingState is AppModel.PairingState.Pairing }
        snapGate.complete(Unit)
        settled {
            model.store.host(vmA)?.hasCurrentSnapshot == true &&
                model.store.host(vmB)?.hasCurrentSnapshot == true
        }
        assertTrue(synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.isEmpty() })

        // Cancelling the manual pairing runs scheduleAutoDirectPair:
        // vmA first (sorted ID), serialized.
        compose.runOnUiThread { model.cancelPairing() }
        settled {
            rpcStartedA.isCompleted && model.directPairingHost == vmA && model.directPairIsAutomatic
        }
        assertEquals(
            listOf(vmA),
            synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.map { it.first } },
        )

        // Quiet failure on vmA leaves zero errors and automatically proceeds to vmB.
        rpcGateA.complete(Unit)
        settled { model.isDirectlyPaired(vmB) && model.directPairingHost == null }
        assertEquals(
            listOf(vmA, vmB),
            synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.map { it.first } },
        )
        assertFalse(model.isDirectlyPaired(vmA))
        assertTrue(model.directPairErrors.isEmpty())
        assertNull(model.store.error.value)
        assertNull(model.notice)
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
    }

    @Test
    fun autoDirectPairSkipsUnsupportedAndDiskCachedSnapshotsUntilLiveSync() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        // Step 1: Populate disk-cached sidebar with peerId having directPair +
        // directPairRecoverable = true.
        val seedHub =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to autoSnap()),
            )
        val first =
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
                            ): Admission = Admission(seedHub, hubPairing)
                        }
                    },
                    timing = fastRelayTiming,
                    autoDirectPair = false,
                )
            )
        compose.runOnUiThread { first.store.start() }
        settled { first.store.host(peerId)?.hasCurrentSnapshot == true }
        val storageRoot = File(app.noBackupFilesDir, "river-pilot-mobile")
        settled {
            ShadowLooper.idleMainLooper(600, TimeUnit.MILLISECONDS)
            storageRoot.walkTopDown().any {
                it.isFile && it.parentFile?.name == "sidebar" && it.length() > 0L
            }
        }
        runBlocking { first.close() }
        models.remove(first)

        // Step 2: Restart with default autoDirectPair = true, holding peerId's live snapshot
        // behind a gate, alongside hosts that must NOT auto-pair (directPair false/omitted,
        // directPairRecoverable missing/false, or directPair false with
        // directPairRecoverable true).
        val epRecoverOmitted =
            RiverPilotAddress.Iroh(
                "c".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.3:7842"),
            )
        val epRecoverFalse =
            RiverPilotAddress.Iroh(
                "d".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.4:7842"),
            )
        val recoverOmittedId = "host-recover-omitted"
        val recoverFalseId = "host-recover-false"
        val recoverOmittedLink =
            PairingLink(epRecoverOmitted, secretCode, recoverOmittedId, "Older VM")
        val recoverFalseLink =
            PairingLink(epRecoverFalse, secretCode, recoverFalseId, "No-Reissue VM")
        val recoverOmittedPairing =
            DirectPairing(null, epRecoverOmitted, recoverOmittedId, "Older VM", "dev-ro")
        val recoverFalsePairing =
            DirectPairing(null, epRecoverFalse, recoverFalseId, "No-Reissue VM", "dev-rf")
        val liveSnapGate = CompletableDeferred<Unit>()
        val hubConn =
            ScriptedConnection(
                advertisedHosts =
                    listOf(
                        hubId to "Hub Desktop",
                        "host-false" to "False VM",
                        "host-omitted" to "Legacy VM",
                        "host-pair-false" to "Pair-False VM",
                        recoverOmittedId to "Older VM",
                        recoverFalseId to "No-Reissue VM",
                        peerId to "Build VM",
                    ),
                snapshots =
                    mapOf(
                        hubId to snap(null),
                        "host-false" to snap(false),
                        "host-omitted" to snap(null),
                        "host-pair-false" to snap(directPair = false, recoverable = true),
                        recoverOmittedId to snap(directPair = true, recoverable = null),
                        recoverFalseId to snap(directPair = true, recoverable = false),
                        peerId to autoSnap(),
                    ),
                onSnapshot = { host ->
                    if (host == peerId) liveSnapGate.await()
                    when (host) {
                        "host-false" -> snap(false)
                        "host-pair-false" -> snap(directPair = false, recoverable = true)
                        recoverOmittedId -> snap(directPair = true, recoverable = null)
                        recoverFalseId -> snap(directPair = true, recoverable = false)
                        peerId -> autoSnap()
                        else -> snap(null)
                    }
                },
                onDirectPair = { host, id, _ ->
                    when (host) {
                        peerId ->
                            directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                        recoverOmittedId ->
                            directPairResult(
                                host,
                                id,
                                replyHost = recoverOmittedId,
                                link = "link-ro",
                            )
                        recoverFalseId ->
                            directPairResult(host, id, replyHost = recoverFalseId, link = "link-rf")
                        else -> error("unexpected direct_pair for $host")
                    }
                },
            )
        val peerConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val roConn =
            ScriptedConnection(
                advertisedHosts = listOf(recoverOmittedId to "Older VM"),
                snapshots = mapOf(recoverOmittedId to snap(null)),
            )
        val rfConn =
            ScriptedConnection(
                advertisedHosts = listOf(recoverFalseId to "No-Reissue VM"),
                snapshots = mapOf(recoverFalseId to snap(null)),
            )
        val second =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epPeer -> Admission(peerConn, peerPairing)
                                    epRecoverOmitted -> Admission(roConn, recoverOmittedPairing)
                                    epRecoverFalse -> Admission(rfConn, recoverFalsePairing)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = {
                        when (it) {
                            "link-ro" -> recoverOmittedLink
                            "link-rf" -> recoverFalseLink
                            else -> validPeerLink
                        }
                    },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { second.store.start() }
        settled {
            second.store.host(hubId)?.syncGeneration == 1 &&
                second.store.host("host-false")?.syncGeneration == 1 &&
                second.store.host("host-omitted")?.syncGeneration == 1 &&
                second.store.host("host-pair-false")?.syncGeneration == 1 &&
                second.store.host(recoverOmittedId)?.syncGeneration == 1 &&
                second.store.host(recoverFalseId)?.syncGeneration == 1 &&
                second.store.host(peerId)?.let {
                    it.online &&
                        it.syncGeneration == 0 &&
                        it.snapshot?.capabilities?.directPair == true &&
                        it.snapshot?.capabilities?.directPairRecoverable == true
                } == true
        }
        // Disk-cached capabilities (syncGeneration == 0) and hosts missing
        // directPairRecoverable == true must trigger ZERO auto calls, even across foregrounded().
        val hubGenBefore = second.store.host(hubId)!!.syncGeneration
        compose.runOnUiThread {
            second.foregrounded()
            second.store.resync()
        }
        settled { (second.store.host(hubId)?.syncGeneration ?: 0) > hubGenBefore }
        runBlocking { second.store.call(recoverOmittedId, "ping") }
        assertNull(second.directPairingHost)
        assertTrue(synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.isEmpty() })

        // Release live snapshot for peerId -> syncGeneration > 0 triggers auto direct-pair for
        // peerId ONLY.
        liveSnapGate.complete(Unit)
        settled { second.isDirectlyPaired(peerId) && second.directPairingHost == null }
        assertEquals(
            listOf(peerId),
            synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.map { it.first } },
        )

        // Manual "Connect directly" stays gated on directPair == true alone and still succeeds on
        // hosts whose directPairRecoverable is missing or false.
        assertTrue(second.canConnectDirectly(second.store.host(recoverOmittedId)!!))
        assertTrue(second.canConnectDirectly(second.store.host(recoverFalseId)!!))
        compose.runOnUiThread { second.connectDirectly(recoverOmittedId) }
        settled { second.isDirectlyPaired(recoverOmittedId) && second.directPairingHost == null }
        compose.runOnUiThread { second.connectDirectly(recoverFalseId) }
        settled { second.isDirectlyPaired(recoverFalseId) && second.directPairingHost == null }
        assertEquals(
            listOf(peerId, recoverOmittedId, recoverFalseId),
            synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.map { it.first } },
        )
    }

    @Test
    fun autoDirectPairForgetHardStopSurvivesRestartAndClearsOnlyOnManualSuccess() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        var rpcMode = "ok"
        fun makeHub() =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to autoSnap()),
                onDirectPair = { host, id, _ ->
                    if (rpcMode == "error") directPairError(host, id, "Manual attempt failed")
                    else directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val hub1 = makeHub()
        val peer1 =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val first =
            track(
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
                                    epHub -> Admission(hub1, hubPairing)
                                    epPeer -> Admission(peer1, peerPairing)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { first.store.start() }
        settled { first.isDirectlyPaired(peerId) && first.directPairingHost == null }
        assertEquals(1, synchronized(hub1.directPairCalls) { hub1.directPairCalls.size })

        // User forgets VM -> hard stop in same session even when hub resyncs VM.
        compose.runOnUiThread { first.forget(peerId) }
        settled { !first.isDirectlyPaired(peerId) }
        settled { first.store.host(peerId)?.let { it.online && it.syncGeneration > 0 } == true }
        val genBefore = first.store.host(peerId)!!.syncGeneration
        compose.runOnUiThread { first.store.resync() }
        settled { (first.store.host(peerId)?.syncGeneration ?: 0) > genBefore }
        assertNull(first.directPairingHost)
        assertEquals(1, synchronized(hub1.directPairCalls) { hub1.directPairCalls.size })
        assertFalse(first.isDirectlyPaired(peerId))
        runBlocking { first.close() }
        models.remove(first)

        // Simulate app restart (new AppModel with same SharedPreferences) ->
        // STILL never auto-re-paired.
        val hub2 = makeHub()
        val peer2 =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val second =
            track(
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
                                    epHub -> Admission(hub2, hubPairing)
                                    epPeer -> Admission(peer2, peerPairing)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { second.store.start() }
        settled { second.store.host(peerId)?.syncGeneration == 1 }
        assertNull(second.directPairingHost)
        assertTrue(synchronized(hub2.directPairCalls) { hub2.directPairCalls.isEmpty() })
        assertFalse(second.isDirectlyPaired(peerId))

        // Manual "Connect directly" failure keeps opt-out intact.
        rpcMode = "error"
        compose.runOnUiThread { second.connectDirectly(peerId) }
        settled { second.directPairingHost == null && second.directPairErrors[peerId] != null }
        val prefs = app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)
        assertTrue(peerId in prefs.getStringSet("directPairOptOut", emptySet()).orEmpty())

        // Manual "Connect directly" success clears persisted opt-out.
        rpcMode = "ok"
        compose.runOnUiThread { second.connectDirectly(peerId) }
        settled { second.isDirectlyPaired(peerId) && second.directPairingHost == null }
        assertFalse(peerId in prefs.getStringSet("directPairOptOut", emptySet()).orEmpty())

        // Forget again, then verify manual QR pairing success also clears persisted opt-out.
        compose.runOnUiThread { second.forget(peerId) }
        settled { !second.isDirectlyPaired(peerId) }
        assertTrue(peerId in prefs.getStringSet("directPairOptOut", emptySet()).orEmpty())
        compose.runOnUiThread { second.pair(validPeerLink) }
        settled {
            second.isDirectlyPaired(peerId) && second.pairingState == AppModel.PairingState.Idle
        }
        assertFalse(peerId in prefs.getStringSet("directPairOptOut", emptySet()).orEmpty())
    }

    @Test
    fun autoDirectPairDaemon4001LiveRemovalAndHandshakeRefusalSurviveRestart() {
        // (a) Live 4001 removal on a directly paired VM persists opt-out across restart.
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val hub1 =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to autoSnap()),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val peer1 =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val first =
            track(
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
                                    epHub -> Admission(hub1, hubPairing)
                                    epPeer -> Admission(peer1, peerPairing)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { first.store.start() }
        settled {
            first.isDirectlyPaired(peerId) &&
                first.store.host(peerId)?.syncGeneration?.let { it >= 1 } == true
        }
        settled { synchronized(peer1.snapshotCalls) { peerId in peer1.snapshotCalls } }

        peer1.closeWith(DirectRefusal(Direct.CLOSE_NOT_PAIRED, "Removed."))
        settled { !first.isDirectlyPaired(peerId) && first.notice != null }
        assertEquals(1, synchronized(hub1.directPairCalls) { hub1.directPairCalls.size })
        runBlocking { first.close() }
        models.remove(first)

        // Restart: live-revoked VM is NOT auto-re-paired.
        val hub2 =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to autoSnap()),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val second =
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
                            ): Admission = Admission(hub2, hubPairing)
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { second.store.start() }
        settled { second.store.host(peerId)?.syncGeneration == 1 }
        assertNull(second.directPairingHost)
        assertTrue(synchronized(hub2.directPairCalls) { hub2.directPairCalls.isEmpty() })
        runBlocking { second.close() }
        models.remove(second)

        // (b) 4001 refusal during direct_pair Iroh handshake persists opt-out silently
        // across restart.
        app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE).edit().clear().commit()
        val peerDials = AtomicInteger(0)
        val hub3 =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to autoSnap()),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val third =
            track(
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
                                    epHub -> Admission(hub3, hubPairing)
                                    epPeer -> {
                                        peerDials.incrementAndGet()
                                        throw DirectRefusal(Direct.CLOSE_NOT_PAIRED, "revoked")
                                    }
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { third.store.start() }
        settled { peerDials.get() == 1 && third.directPairingHost == null }
        assertFalse(third.isDirectlyPaired(peerId))
        assertNull(third.directPairErrors[peerId])
        assertNull(third.store.error.value)
        assertNull(third.notice)
        runBlocking { third.close() }
        models.remove(third)

        // Restart: 4001 handshake refusal persisted opt-out -> zero direct_pair calls on restart.
        val hub4 =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to autoSnap()),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val fourth =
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
                            ): Admission = Admission(hub4, hubPairing)
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { fourth.store.start() }
        settled { fourth.store.host(peerId)?.syncGeneration == 1 }
        assertNull(fourth.directPairingHost)
        assertTrue(synchronized(hub4.directPairCalls) { hub4.directPairCalls.isEmpty() })
    }

    @Test
    fun autoDirectPairSkipsHostWithPendingRemovalMark() {
        // (a) Pre-seed a pending removal mark left by an earlier app version
        // (empty directPairOptOut): while unpair fails (peer offline), the mark stays and blocks
        // auto direct-pairing.
        PairingPreferences(app).saveAll(listOf(hubPairing))
        PairingPreferences(app).removing.save(listOf(peerPairing))
        var peerReachable = false
        val hubConn =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to autoSnap()),
                onDirectPair = { host, id, _ ->
                    directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                },
            )
        val peerUnpairConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val model =
            track(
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
                                    epHub -> Admission(hubConn, hubPairing)
                                    epPeer ->
                                        if (peerReachable) Admission(peerUnpairConn, peerPairing)
                                        else throw RelayError.NoPath("peer offline")
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled { model.store.host(peerId)?.syncGeneration == 1 }
        assertNull(model.directPairingHost)
        assertTrue(synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.isEmpty() })
        assertFalse(model.isDirectlyPaired(peerId))

        // (b) Once the peer comes back and pending-removal unpair succeeds, the mark is dropped and
        // directPairOptOut is persisted so subsequent live resyncs never auto-re-pair it.
        peerReachable = true
        val genBefore = model.store.host(peerId)!!.syncGeneration
        compose.runOnUiThread { model.foregrounded() }
        settled {
            PairingPreferences(app).removing.load().isEmpty() &&
                peerId in
                    app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)
                        .getStringSet("directPairOptOut", emptySet())
                        .orEmpty()
        }
        compose.runOnUiThread { model.store.resync() }
        settled { (model.store.host(peerId)?.syncGeneration ?: 0) > genBefore }
        runBlocking { model.store.call(peerId, "ping") }
        assertNull(model.directPairingHost)
        assertTrue(synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.isEmpty() })
        assertFalse(model.isDirectlyPaired(peerId))
    }

    @Test
    fun autoDirectPairFailuresStayQuietKeepProxyAndDoNotRetryOnResyncOrForeground() {
        // Test RPC error, RPC timeout, and Iroh NoPath: each fails quietly, keeps proxy, and never
        // retries on snapshot resync or foregrounded().
        val fastTimeoutTiming =
            RelayTiming(
                connectTimeout = 200,
                firstBackoff = 20,
                maxBackoff = 50,
                pingEvery = 60_000,
                pongTimeout = 10_000,
                stableConnection = 60_000,
            )
        for (mode in listOf("rpc_error", "rpc_timeout", "iroh_no_path")) {
            app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE).edit().clear().commit()
            PairingPreferences(app).saveAll(listOf(hubPairing))
            val peerDials = AtomicInteger(0)
            val rpcCalled = CompletableDeferred<Unit>()
            val hubConn =
                ScriptedConnection(
                    advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                    snapshots = mapOf(hubId to snap(null), peerId to autoSnap()),
                    onDirectPair = { host, id, _ ->
                        rpcCalled.complete(Unit)
                        when (mode) {
                            "rpc_error" -> directPairError(host, id, "Phones are turned off")
                            "rpc_timeout" -> null
                            else ->
                                directPairResult(
                                    host,
                                    id,
                                    replyHost = peerId,
                                    link = validPeerLinkText,
                                )
                        }
                    },
                )
            val model =
                track(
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
                                        epHub -> Admission(hubConn, hubPairing)
                                        epPeer -> {
                                            peerDials.incrementAndGet()
                                            throw RelayError.NoPath("no route")
                                        }
                                        else -> error("unexpected $addr")
                                    }
                            }
                        },
                        parseLink = { validPeerLink },
                        timing = fastTimeoutTiming,
                    )
                )
            compose.runOnUiThread { model.store.start() }
            settled { rpcCalled.isCompleted }
            if (mode == "rpc_timeout") {
                ShadowLooper.idleMainLooper(250, TimeUnit.MILLISECONDS)
            }
            settled {
                model.directPairingHost == null && (mode != "iroh_no_path" || peerDials.get() == 1)
            }

            assertFalse(mode, model.isDirectlyPaired(peerId))
            assertNull(mode, model.directPairErrors[peerId])
            assertNull(mode, model.store.error.value)
            assertNull(mode, model.notice)
            assertEquals(mode, AppModel.PairingState.Idle, model.pairingState)
            assertFalse(mode, hubConn.closed)
            assertTrue(mode, model.store.host(peerId)?.online == true)
            assertEquals(
                mode,
                1,
                synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.size },
            )

            // Resync and foregrounded() must NOT retry the already-attempted host in this session.
            val genBefore = model.store.host(peerId)!!.syncGeneration
            compose.runOnUiThread {
                model.foregrounded()
                model.store.resync()
            }
            settled { (model.store.host(peerId)?.syncGeneration ?: 0) > genBefore }
            runBlocking { model.store.call(peerId, "ping") }
            assertNull(mode, model.directPairingHost)
            assertEquals(
                mode,
                1,
                synchronized(hubConn.directPairCalls) { hubConn.directPairCalls.size },
            )

            runBlocking { model.close() }
            models.remove(model)
        }
    }

    @Test
    fun autoDirectPairBackgroundCancelsCleanlyAllowsPauseAndForegroundCompletes() {
        val events = mutableListOf<UsageEvent>()
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val hubConnections = mutableListOf<ScriptedConnection>()
        val dialStarted = CompletableDeferred<Unit>()
        val dialCancelled = AtomicBoolean(false)
        val allowPeer = AtomicBoolean(false)
        val peerConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val model =
            track(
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
                                    epHub -> {
                                        val conn =
                                            ScriptedConnection(
                                                advertisedHosts =
                                                    listOf(
                                                        hubId to "Hub Desktop",
                                                        peerId to "Build VM",
                                                    ),
                                                snapshots =
                                                    mapOf(
                                                        hubId to snap(null),
                                                        peerId to autoSnap(),
                                                    ),
                                                onDirectPair = { host, id, _ ->
                                                    directPairResult(
                                                        host,
                                                        id,
                                                        replyHost = peerId,
                                                        link = validPeerLinkText,
                                                    )
                                                },
                                            )
                                        synchronized(hubConnections) { hubConnections.add(conn) }
                                        Admission(conn, hubPairing)
                                    }
                                    epPeer -> {
                                        if (!allowPeer.get()) {
                                            dialStarted.complete(Unit)
                                            try {
                                                awaitCancellation()
                                            } catch (e: CancellationException) {
                                                dialCancelled.set(true)
                                                throw e
                                            }
                                        }
                                        Admission(peerConn, peerPairing)
                                    }
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    backgroundPauseDelayMillis = 100L,
                    timing = fastRelayTiming,
                    createUsage = { UsageSink { events.add(it) } },
                )
            )
        compose.runOnUiThread {
            model.store.start()
            model.foregrounded()
        }
        settled {
            dialStarted.isCompleted &&
                model.directPairingHost == peerId &&
                model.directPairIsAutomatic
        }
        val firstHub = synchronized(hubConnections) { hubConnections.single() }

        // Backgrounding mid-auto cancels cleanly, leaves zero errors, and lets pause() close hub.
        compose.runOnUiThread { model.backgrounded() }
        assertNull(model.directPairingHost)
        assertFalse(model.directPairIsAutomatic)
        ShadowLooper.idleMainLooper(150, TimeUnit.MILLISECONDS)
        settled { dialCancelled.get() && firstHub.closed }
        assertTrue(model.directPairErrors.isEmpty())
        assertNull(model.notice)
        assertNull(model.store.error.value)
        assertFalse(model.isDirectlyPaired(peerId))

        assertEquals(listOf(UsageEvent.AppOpened), events)
        // Foregrounding resumes hub and completes the auto-upgrade for the previously
        // interrupted host.
        allowPeer.set(true)
        compose.runOnUiThread { model.foregrounded() }
        settled { model.isDirectlyPaired(peerId) && model.directPairingHost == null }
        assertTrue(model.directPairErrors.isEmpty())
        assertNull(model.notice)
        assertEquals(
            listOf(
                UsageEvent.AppOpened,
                UsageEvent.AppForegrounded,
                UsageEvent.ComputerPaired(true),
            ),
            events,
        )
    }

    @Test
    fun autoDirectPairManualPriorityPromotesSameHostSupersedesOtherAndQrQuietly() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val epA =
            RiverPilotAddress.Iroh(
                "c".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.3:7842"),
            )
        val epB =
            RiverPilotAddress.Iroh(
                "d".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.4:7842"),
            )
        val epQr =
            RiverPilotAddress.Iroh(
                "e".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.5:7842"),
            )
        val vmA = "host-vm-a"
        val vmB = "host-vm-b"
        val qrId = "host-qr"
        val linkA = PairingLink(epA, secretCode, vmA, "VM A")
        val linkB = PairingLink(epB, secretCode, vmB, "VM B")
        val linkQr = PairingLink(epQr, secretCode, qrId, "QR Mac")
        val pairingA = DirectPairing(null, epA, vmA, "VM A", "dev-a")
        val pairingB = DirectPairing(null, epB, vmB, "VM B", "dev-b")
        val pairingQr = DirectPairing(null, epQr, qrId, "QR Mac", "dev-qr")

        // (a) Manual "Connect directly" on SAME host promotes in-flight auto without
        // re-sending RPC.
        val rpcStartedA1 = CompletableDeferred<Unit>()
        val rpcGateA1 = CompletableDeferred<Unit>()
        val hub1 =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", vmA to "VM A"),
                snapshots = mapOf(hubId to snap(null), vmA to autoSnap()),
                onDirectPair = { host, id, _ ->
                    rpcStartedA1.complete(Unit)
                    rpcGateA1.await()
                    directPairResult(host, id, replyHost = vmA, link = "link-a")
                },
            )
        val connA1 =
            ScriptedConnection(
                advertisedHosts = listOf(vmA to "VM A"),
                snapshots = mapOf(vmA to snap(null)),
            )
        val model1 =
            track(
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
                                    epHub -> Admission(hub1, hubPairing)
                                    epA -> Admission(connA1, pairingA)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { linkA },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { model1.store.start() }
        openComputers(model1)
        settled {
            rpcStartedA1.isCompleted &&
                model1.directPairingHost == vmA &&
                model1.directPairIsAutomatic
        }
        compose.waitForIdle()
        compose.onNodeWithTag("settings-computer-$vmA").performClick()
        // Background auto does NOT disable or turn the manual button into a spinner.
        compose.onNodeWithTag("connect-directly-$vmA").assertIsEnabled()
        compose.onNodeWithText("Connect directly").assertIsDisplayed()

        // Tapping manual button on same host promotes in-flight auto to manual with zero
        // extra RPCs.
        compose.onNodeWithTag("connect-directly-$vmA").performClick()
        settled { model1.directPairingHost == vmA && !model1.directPairIsAutomatic }
        compose.waitForIdle()
        compose.onNodeWithText("Connecting…").assertIsDisplayed()
        compose.onNodeWithTag("connect-directly-$vmA").assertIsNotEnabled()
        assertEquals(1, synchronized(hub1.directPairCalls) { hub1.directPairCalls.size })
        rpcGateA1.complete(Unit)
        settled { model1.isDirectlyPaired(vmA) && model1.directPairingHost == null }
        assertEquals(1, synchronized(hub1.directPairCalls) { hub1.directPairCalls.size })
        runBlocking { model1.close() }
        models.remove(model1)

        // (b) Manual "Connect directly" on DIFFERENT host supersedes auto quietly and resumes
        // auto afterward, and (c) manual QR pairing supersedes auto quietly (zero error text) and
        // resumes auto afterward.
        app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE).edit().clear().commit()
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val snapGateB2 = CompletableDeferred<Unit>()
        val rpcStartedA2 = CompletableDeferred<Unit>()
        val rpcStartedA2Second = CompletableDeferred<Unit>()
        val rpcCountA2 = AtomicInteger(0)
        val allowQr = CompletableDeferred<Admission>()
        val hub2 =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", vmA to "VM A", vmB to "VM B"),
                snapshots = mapOf(hubId to snap(null), vmA to autoSnap(), vmB to autoSnap()),
                onSnapshot = { host ->
                    if (host == vmB) snapGateB2.await()
                    if (host == hubId) snap(null) else autoSnap()
                },
                onDirectPair = { host, id, _ ->
                    when (host) {
                        vmA -> {
                            when (rpcCountA2.incrementAndGet()) {
                                1 -> {
                                    rpcStartedA2.complete(Unit)
                                    null
                                }
                                2 -> {
                                    rpcStartedA2Second.complete(Unit)
                                    null
                                }
                                else -> directPairResult(host, id, replyHost = vmA, link = "link-a")
                            }
                        }
                        vmB -> directPairResult(host, id, replyHost = vmB, link = "link-b")
                        else -> error("unexpected $host")
                    }
                },
            )
        val connA2 =
            ScriptedConnection(
                advertisedHosts = listOf(vmA to "VM A"),
                snapshots = mapOf(vmA to snap(null)),
            )
        val connB2 =
            ScriptedConnection(
                advertisedHosts = listOf(vmB to "VM B"),
                snapshots = mapOf(vmB to snap(null)),
            )
        val connQr =
            ScriptedConnection(
                advertisedHosts = listOf(qrId to "QR Mac"),
                snapshots = mapOf(qrId to snap(null)),
            )
        val model2 =
            track(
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
                                    epHub -> Admission(hub2, hubPairing)
                                    epA -> Admission(connA2, pairingA)
                                    epB -> Admission(connB2, pairingB)
                                    epQr ->
                                        if (claim != null) allowQr.await()
                                        else Admission(connQr, pairingQr)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { if (it == "link-a") linkA else linkB },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { model2.store.start() }
        settled {
            rpcStartedA2.isCompleted &&
                model2.directPairingHost == vmA &&
                model2.directPairIsAutomatic
        }
        snapGateB2.complete(Unit)
        settled { model2.store.host(vmB)?.hasCurrentSnapshot == true }

        // Supersede auto vmA with manual connectDirectly(vmB).
        compose.runOnUiThread { model2.connectDirectly(vmB) }
        settled { model2.isDirectlyPaired(vmB) }
        assertNull(model2.directPairErrors[vmA])
        // After vmB finishes, auto resumes vmA (held open on call #2).
        settled {
            rpcStartedA2Second.isCompleted &&
                model2.directPairingHost == vmA &&
                model2.directPairIsAutomatic
        }

        // Supersede auto vmA with manual QR pair(linkQr): must cancel vmA quietly (zero error) and
        // resume after QR!
        compose.runOnUiThread { model2.pair(linkQr) }
        settled {
            model2.directPairingHost == null && model2.pairingState is AppModel.PairingState.Pairing
        }
        assertNull(model2.directPairErrors[vmA])
        allowQr.complete(Admission(connQr, pairingQr))
        settled {
            model2.isDirectlyPaired(qrId) &&
                model2.isDirectlyPaired(vmA) &&
                model2.directPairingHost == null
        }
        assertTrue(model2.directPairErrors.isEmpty())
        assertNull(model2.store.error.value)
        assertNull(model2.notice)

        // (d) Manual failure on an unattempted host must not trigger an immediate
        // silent auto-retry.
        runBlocking { model2.close() }
        models.remove(model2)
        app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE).edit().clear().commit()
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val snapGate3 = CompletableDeferred<Unit>()
        val rpcStartedZ = CompletableDeferred<Unit>()
        val vmZ = "host-vm-z"
        val hub3 =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", vmA to "VM A", vmZ to "VM Z"),
                snapshots = mapOf(hubId to snap(null), vmA to autoSnap(), vmZ to autoSnap()),
                onSnapshot = { host ->
                    if (host == vmA) snapGate3.await()
                    if (host == hubId) snap(null) else autoSnap()
                },
                onDirectPair = { host, id, _ ->
                    when (host) {
                        vmZ -> {
                            rpcStartedZ.complete(Unit)
                            null
                        }
                        vmA -> directPairError(host, id, "VM A manual error")
                        else -> error("unexpected $host")
                    }
                },
            )
        val model3 =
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
                            ): Admission = Admission(hub3, hubPairing)
                        }
                    },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { model3.store.start() }
        settled {
            rpcStartedZ.isCompleted &&
                model3.directPairingHost == vmZ &&
                model3.directPairIsAutomatic
        }
        snapGate3.complete(Unit)
        settled { model3.store.host(vmA)?.syncGeneration == 1 }
        // User taps manual "Connect directly" on vmA (which sorts before vmZ) and it fails:
        // vmA stays errored and is NOT silently auto-retried; auto resumes vmZ instead.
        compose.runOnUiThread { model3.connectDirectly(vmA) }
        settled {
            model3.directPairErrors[vmA] == "VM A manual error" &&
                model3.directPairingHost == vmZ &&
                model3.directPairIsAutomatic
        }
        assertEquals(
            1,
            synchronized(hub3.directPairCalls) { hub3.directPairCalls.count { it.first == vmA } },
        )
    }

    @Test
    fun autoDirectPairCancelsWhenIssuingHubForgottenOrRevokedAndRejectsDelayedWelcome() {
        for (revokeHub in listOf(false, true)) {
            app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE).edit().clear().commit()
            PairingPreferences(app).saveAll(listOf(hubPairing))
            val dialStarted = CompletableDeferred<Unit>()
            val dialCancelled = AtomicBoolean(false)
            val hubConn =
                ScriptedConnection(
                    advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                    snapshots = mapOf(hubId to snap(null), peerId to autoSnap()),
                    onDirectPair = { host, id, _ ->
                        directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                    },
                )
            val model =
                track(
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
                                        epHub -> Admission(hubConn, hubPairing)
                                        epPeer -> {
                                            dialStarted.complete(Unit)
                                            try {
                                                awaitCancellation()
                                            } catch (e: CancellationException) {
                                                dialCancelled.set(true)
                                                throw e
                                            }
                                        }
                                        else -> error("unexpected $addr")
                                    }
                            }
                        },
                        parseLink = { validPeerLink },
                        timing = fastRelayTiming,
                    )
                )
            compose.runOnUiThread { model.store.start() }
            settled {
                dialStarted.isCompleted &&
                    model.directPairingHost == peerId &&
                    model.directPairIsAutomatic
            }

            if (revokeHub) {
                hubConn.closeWith(DirectRefusal(Direct.CLOSE_NOT_PAIRED, "Removed."))
            } else {
                compose.runOnUiThread { model.forget(hubId) }
            }
            settled {
                model.pairings.isEmpty() && model.directPairingHost == null && dialCancelled.get()
            }
            assertFalse(model.isDirectlyPaired(peerId))
            assertTrue(PairingPreferences(app).loadAll().isEmpty())
            runBlocking { model.close() }
            models.remove(model)
        }
    }

    @Test
    fun autoDirectPairRetriesWithFreshOfferAfterCancelAndHandlesOlderDaemonRefusalQuietly() {
        // (a) Updated daemon: after backgrounded() cancels an auto dial whose key the daemon
        // already persisted, foregrounded() requests a fresh direct_pair offer and completes
        // direct pairing idempotently.
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val freshCode = ByteArray(32) { 7 }.base64Url()
        val freshLinkText = "river-pilot://pair?v=2&code=$freshCode&host=$peerId"
        val freshLink = PairingLink(epPeer, freshCode, peerId, "Build VM")
        val daemonCommitted = AtomicBoolean(false)
        val dialStarted = CompletableDeferred<Unit>()
        val dialCancelled = AtomicBoolean(false)
        val offerCount = AtomicInteger(0)
        val peerConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val hubConnections = mutableListOf<ScriptedConnection>()
        val model =
            track(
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
                                    epHub -> {
                                        val conn =
                                            ScriptedConnection(
                                                advertisedHosts =
                                                    listOf(
                                                        hubId to "Hub Desktop",
                                                        peerId to "Build VM",
                                                    ),
                                                snapshots =
                                                    mapOf(
                                                        hubId to snap(null),
                                                        peerId to autoSnap(),
                                                    ),
                                                onDirectPair = { host, id, _ ->
                                                    val link =
                                                        if (offerCount.incrementAndGet() == 1)
                                                            validPeerLinkText
                                                        else freshLinkText
                                                    directPairResult(
                                                        host,
                                                        id,
                                                        replyHost = peerId,
                                                        link = link,
                                                    )
                                                },
                                            )
                                        synchronized(hubConnections) { hubConnections.add(conn) }
                                        Admission(conn, hubPairing)
                                    }
                                    epPeer -> {
                                        if (claim?.code == secretCode) {
                                            daemonCommitted.set(true)
                                            dialStarted.complete(Unit)
                                            try {
                                                awaitCancellation()
                                            } catch (e: CancellationException) {
                                                dialCancelled.set(true)
                                                throw e
                                            }
                                        }
                                        assertEquals(freshCode, claim?.code)
                                        assertTrue(daemonCommitted.get())
                                        Admission(peerConn, peerPairing)
                                    }
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { if (it == freshLinkText) freshLink else validPeerLink },
                    backgroundPauseDelayMillis = 100L,
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled {
            dialStarted.isCompleted && daemonCommitted.get() && model.directPairingHost == peerId
        }

        compose.runOnUiThread { model.backgrounded() }
        ShadowLooper.idleMainLooper(150, TimeUnit.MILLISECONDS)
        settled {
            dialCancelled.get() && synchronized(hubConnections) { hubConnections.first().closed }
        }
        assertFalse(model.isDirectlyPaired(peerId))
        assertNull(model.directPairingHost)

        compose.runOnUiThread { model.foregrounded() }
        settled { model.isDirectlyPaired(peerId) && model.directPairingHost == null }
        assertEquals(2, offerCount.get())
        assertTrue(model.directPairErrors.isEmpty())
        assertNull(model.store.error.value)
        assertNull(model.notice)
        runBlocking { model.close() }
        models.remove(model)

        // (b) Older daemon: if direct_pair rejects a second offer for an already-paired device key,
        // stay quietly on the desktop proxy (no error, no notice, no retry loop
        // on resync/foreground).
        app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE).edit().clear().commit()
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val olderCommitted = AtomicBoolean(false)
        val olderDialStarted = CompletableDeferred<Unit>()
        val olderDialCancelled = AtomicBoolean(false)
        val olderOffers = AtomicInteger(0)
        val hubConn2 =
            ScriptedConnection(
                advertisedHosts = listOf(hubId to "Hub Desktop", peerId to "Build VM"),
                snapshots = mapOf(hubId to snap(null), peerId to autoSnap()),
                onDirectPair = { host, id, _ ->
                    olderOffers.incrementAndGet()
                    if (olderCommitted.get()) {
                        directPairError(
                            host,
                            id,
                            "This phone is already paired directly with Build VM",
                        )
                    } else {
                        directPairResult(host, id, replyHost = peerId, link = validPeerLinkText)
                    }
                },
            )
        val model2 =
            track(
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
                                    epHub -> Admission(hubConn2, hubPairing)
                                    epPeer -> {
                                        olderCommitted.set(true)
                                        olderDialStarted.complete(Unit)
                                        try {
                                            awaitCancellation()
                                        } catch (e: CancellationException) {
                                            olderDialCancelled.set(true)
                                            throw e
                                        }
                                    }
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    backgroundPauseDelayMillis = 60_000L,
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { model2.store.start() }
        settled {
            olderDialStarted.isCompleted &&
                olderCommitted.get() &&
                model2.directPairingHost == peerId
        }
        compose.runOnUiThread { model2.backgrounded() }
        settled { olderDialCancelled.get() && model2.directPairingHost == null }

        compose.runOnUiThread { model2.foregrounded() }
        settled { olderOffers.get() == 2 && model2.directPairingHost == null }
        assertFalse(model2.isDirectlyPaired(peerId))
        assertTrue(model2.directPairErrors.isEmpty())
        assertNull(model2.store.error.value)
        assertNull(model2.notice)
        assertEquals(AppModel.PairingState.Idle, model2.pairingState)
        assertFalse(hubConn2.closed)
        assertTrue(model2.store.host(peerId)?.online == true)

        val genBefore = model2.store.host(peerId)!!.syncGeneration
        compose.runOnUiThread {
            model2.foregrounded()
            model2.store.resync()
        }
        settled { (model2.store.host(peerId)?.syncGeneration ?: 0) > genBefore }
        runBlocking { model2.store.call(peerId, "ping") }
        assertNull(model2.directPairingHost)
        assertEquals(2, olderOffers.get())
    }

    @Test
    fun autoDirectPairWaitsForCurrentSnapshotOnReconnectAfterRollback() {
        PairingPreferences(app).saveAll(listOf(hubPairing))
        val dialStarted = CompletableDeferred<Unit>()
        val dialCancelled = AtomicBoolean(false)
        val reconnectSnapGate = CompletableDeferred<Unit>()
        val reconnectPeerSnapStarted = CompletableDeferred<Unit>()
        val hubConnections = mutableListOf<ScriptedConnection>()
        val peerConn =
            ScriptedConnection(
                advertisedHosts = listOf(peerId to "Build VM"),
                snapshots = mapOf(peerId to snap(null)),
            )
        val hubNumber = AtomicInteger(0)
        val model =
            track(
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
                                    epHub -> {
                                        val connIndex = hubNumber.incrementAndGet()
                                        val conn =
                                            ScriptedConnection(
                                                advertisedHosts =
                                                    listOf(
                                                        hubId to "Hub Desktop",
                                                        peerId to "Build VM",
                                                    ),
                                                snapshots =
                                                    mapOf(
                                                        hubId to snap(null),
                                                        peerId to
                                                            if (connIndex == 1) autoSnap()
                                                            else
                                                                snap(
                                                                    directPair = true,
                                                                    recoverable = null,
                                                                ),
                                                    ),
                                                onSnapshot = { host ->
                                                    if (connIndex >= 2 && host == peerId) {
                                                        reconnectPeerSnapStarted.complete(Unit)
                                                        reconnectSnapGate.await()
                                                        snap(directPair = true, recoverable = null)
                                                    } else if (host == peerId) {
                                                        autoSnap()
                                                    } else {
                                                        snap(null)
                                                    }
                                                },
                                                onDirectPair = { host, id, _ ->
                                                    directPairResult(
                                                        host,
                                                        id,
                                                        replyHost = peerId,
                                                        link = validPeerLinkText,
                                                    )
                                                },
                                            )
                                        synchronized(hubConnections) { hubConnections.add(conn) }
                                        Admission(conn, hubPairing)
                                    }
                                    epPeer -> {
                                        if (!dialStarted.isCompleted) {
                                            dialStarted.complete(Unit)
                                            try {
                                                awaitCancellation()
                                            } catch (e: CancellationException) {
                                                dialCancelled.set(true)
                                                throw e
                                            }
                                        }
                                        Admission(peerConn, peerPairing)
                                    }
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    parseLink = { validPeerLink },
                    backgroundPauseDelayMillis = 100L,
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled {
            dialStarted.isCompleted &&
                model.directPairingHost == peerId &&
                model.directPairIsAutomatic
        }

        // Background cancels the auto dial and pauses the hub; peer retains stale
        // syncGeneration == 1 and stale directPairRecoverable == true from the closed connection.
        compose.runOnUiThread { model.backgrounded() }
        ShadowLooper.idleMainLooper(150, TimeUnit.MILLISECONDS)
        settled {
            dialCancelled.get() && synchronized(hubConnections) { hubConnections.first().closed }
        }
        assertNull(model.directPairingHost)

        // Foreground reconnects hub: hub syncs immediately (firing onHostSynced ->
        // scheduleAutoDirectPair) while peer's fresh snapshot (now rolled back without
        // directPairRecoverable) is still delayed. Auto-pairing MUST NOT fire on the stale
        // pre-disconnect snapshot.
        compose.runOnUiThread { model.foregrounded() }
        settled {
            model.store.host(hubId)?.syncGeneration == 2 &&
                reconnectPeerSnapStarted.isCompleted &&
                model.store.host(peerId)?.let {
                    it.online &&
                        it.syncGeneration == 1 &&
                        !it.hasCurrentSnapshot &&
                        it.snapshot?.capabilities?.directPairRecoverable == true
                } == true
        }
        assertNull(model.directPairingHost)
        assertEquals(
            1,
            synchronized(hubConnections) { hubConnections.sumOf { it.directPairCalls.size } },
        )

        // Deliver the fresh rolled-back snapshot (directPair: true, directPairRecoverable: null):
        // auto-pairing stays off, while manual "Connect directly" still succeeds.
        reconnectSnapGate.complete(Unit)
        settled {
            model.store.host(peerId)?.let { it.syncGeneration == 2 && it.hasCurrentSnapshot } ==
                true
        }
        assertNull(model.directPairingHost)
        assertEquals(
            1,
            synchronized(hubConnections) { hubConnections.sumOf { it.directPairCalls.size } },
        )
        assertTrue(model.canConnectDirectly(model.store.host(peerId)!!))
        compose.runOnUiThread { model.connectDirectly(peerId) }
        settled { model.isDirectlyPaired(peerId) && model.directPairingHost == null }
        assertEquals(
            2,
            synchronized(hubConnections) { hubConnections.sumOf { it.directPairCalls.size } },
        )
    }
}
