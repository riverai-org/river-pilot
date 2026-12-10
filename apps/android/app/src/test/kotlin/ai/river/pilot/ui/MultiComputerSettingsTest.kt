package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.kit.Admission
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.MovingRiverPilot
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.RelayTiming
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.WebSocketConnection
import ai.river.pilot.kit.base64Url
import android.app.Application
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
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

internal val fastRelayTiming =
    RelayTiming(
        connectTimeout = 2_000,
        firstBackoff = 10,
        maxBackoff = 50,
        pingEvery = 60_000,
        pongTimeout = 10_000,
        stableConnection = 60_000,
    )

internal class FakeHostConnection(private val hostId: String, private val hostName: String) :
    WebSocketConnection, MovingRiverPilot {
    val incoming = Channel<String>(Channel.UNLIMITED)
    @Volatile var closed = false
    @Volatile var onMoved: ((RiverPilotAddress.Iroh) -> Unit)? = null

    override fun follow(moved: (RiverPilotAddress.Iroh) -> Unit) {
        onMoved = moved
    }

    init {
        incoming.trySend(
            """{"type":"hosts","hosts":[{"id":"$hostId","name":"$hostName","protocol":1,"version":"1.0"}]}"""
        )
    }

    override suspend fun send(text: String) {
        if (text.contains("\"call\":\"snapshot\"")) {
            val id = Regex("\"id\":(\\d+)").find(text)?.groupValues?.get(1) ?: "1"
            incoming.trySend(
                """{"type":"result","host":"$hostId","id":$id,"result":{"threads":[],"items":[],"queued":[],"alerts":{}}}"""
            )
        }
    }

    override suspend fun receive(): String =
        incoming.receiveCatching().getOrNull() ?: throw IOException("closed")

    override suspend fun ping() = Unit

    override fun close() {
        closed = true
        incoming.close()
    }

    override val keepsItselfAlive: Boolean
        get() = true
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class MultiComputerSettingsTest {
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
    private val epB =
        RiverPilotAddress.Iroh(
            "b".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.2:7842"),
        )
    private val epC =
        RiverPilotAddress.Iroh(
            "c".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.3:7842"),
        )
    private val pairingA = DirectPairing(null, epA, "host-a", "Ada's Mac", "dev-a")
    private val pairingB = DirectPairing(null, epB, "host-b", "Fedora", "dev-b")
    private val linkA = PairingLink(epA, ByteArray(32) { 1 }.base64Url(), "host-a", "Ada's Mac")
    private val linkB = PairingLink(epB, ByteArray(32) { 2 }.base64Url(), "host-b", "Fedora")
    private val linkC = PairingLink(epC, ByteArray(32) { 3 }.base64Url(), "host-c", "Linux Box")

    private fun settled(check: () -> Boolean) =
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            check()
        }

    @Test
    fun pairTwoComputersKeepBothConnectedCancelThirdAndForgetOne() {
        val connA = FakeHostConnection("host-a", "Ada's Mac")
        val connB = FakeHostConnection("host-b", "Fedora")
        val allowA = CompletableDeferred<Admission>()
        val allowB = CompletableDeferred<Admission>()
        val allowC = CompletableDeferred<Admission>()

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
                                    epA -> {
                                        if (claim != null) {
                                            confirm("111111")
                                            allowA.await()
                                        } else {
                                            Admission(connA, pairingA)
                                        }
                                    }
                                    epB -> {
                                        if (claim != null) {
                                            confirm("222222")
                                            allowB.await()
                                        } else {
                                            Admission(connB, pairingB)
                                        }
                                    }
                                    epC -> {
                                        confirm("333333")
                                        allowC.await()
                                    }
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    timing = fastRelayTiming,
                )
            )
        compose.runOnUiThread { model.store.start() }
        compose.setContent { RiverPilotTheme { SettingsScreen(model, onDone = {}) } }

        // Pair first computer A.
        compose.runOnIdle { model.pair(linkA) }
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "111111" }
        allowA.complete(Admission(connA, pairingA))
        settled { model.pairings == listOf(pairingA) }
        settled { model.store.hosts.value.any { it.id == "host-a" && it.online } }

        // Add second computer B: A stays connected, both appear in Computers.
        compose.runOnIdle { model.pair(linkB) }
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "222222" }
        allowB.complete(Admission(connB, pairingB))
        settled { model.pairings == listOf(pairingA, pairingB) }
        settled {
            val online = model.store.hosts.value.filter { it.online }.map { it.id }.toSet()
            online == setOf("host-a", "host-b")
        }
        assertFalse(connA.closed)
        assertFalse(connB.closed)

        // Start and cancel a third pairing C: both A and B stay connected.
        compose.runOnIdle { model.pair(linkC) }
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "333333" }
        compose.runOnIdle { model.cancelPairing() }
        settled { model.pairingState == AppModel.PairingState.Idle }
        assertEquals(listOf(pairingA, pairingB), model.pairings)
        assertFalse(connA.closed)
        assertFalse(connB.closed)

        // Forget computer A from Settings: B stays connected and A is pruned from hosts.
        compose.onNodeWithTag("forget-computer-host-a").performClick()
        compose.onNodeWithText("Forget Ada's Mac?").assertExists()
        compose.onNodeWithTag("forget-computer-confirm").performClick()
        settled { model.pairings == listOf(pairingB) }
        settled { model.store.hosts.value.map { it.id } == listOf("host-b") }
        assertTrue(connA.closed)
        assertFalse(connB.closed)
        assertEquals("host-b", model.orderingHost)
    }
}
