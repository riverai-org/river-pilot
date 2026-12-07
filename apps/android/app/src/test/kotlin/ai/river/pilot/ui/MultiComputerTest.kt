package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.PairingPreferences
import ai.river.pilot.kit.Admission
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.Direct
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DirectRefusal
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.MovingRiverPilot
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.WebSocketConnection
import ai.river.pilot.kit.base64Url
import android.app.Application
import android.content.Context
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import java.io.IOException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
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
class MultiComputerTest {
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

    private class FakeConnection(private val hostId: String, private val hostName: String) :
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

    private fun settled(check: () -> Boolean) =
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            check()
        }

    @Test
    fun pairingPreferencesMigratesLegacySinglePairingAndPersistsMultiple() {
        val prefs = app.getSharedPreferences("river-pilot-direct", Context.MODE_PRIVATE)
        prefs.edit().putString("pairing", pairingA.json.toString()).commit()

        val store = PairingPreferences(app)
        assertEquals(listOf(pairingA), store.loadAll())

        store.saveAll(listOf(pairingA, pairingB))
        assertEquals(listOf(pairingA, pairingB), store.loadAll())

        // Re-saving same hostId updates in place without duplicating.
        val renamedA = pairingA.copy(hostName = "Ada's Pro")
        store.save(renamedA)
        assertEquals(listOf(pairingB, renamedA), store.loadAll())

        store.clear()
        assertEquals(emptyList<DirectPairing>(), store.loadAll())
    }

    @Test
    fun pairingPreferencesReconcilesLegacyClearAndReplacementAfterDowngrade() {
        val prefs = app.getSharedPreferences("river-pilot-direct", Context.MODE_PRIVATE)
        val store = PairingPreferences(app)
        val pairingC = DirectPairing(null, epC, "host-c", "Linux Box", "dev-c")

        // New build saves [A, B], then an older build clears legacy "pairing" during rollback.
        store.saveAll(listOf(pairingA, pairingB))
        prefs.edit().remove("pairing").commit()
        assertEquals(listOf(pairingB), store.loadAll())

        // Rollback clears the sole remaining pairing B -> re-upgrade must not resurrect B.
        prefs.edit().remove("pairing").commit()
        assertEquals(emptyList<DirectPairing>(), store.loadAll())

        // New build saves [A, B], older build replaces legacy "pairing" (A) with C -> re-upgrade
        // keeps [B, C].
        store.saveAll(listOf(pairingA, pairingB))
        prefs.edit().putString("pairing", pairingC.json.toString()).commit()
        assertEquals(listOf(pairingB, pairingC), store.loadAll())
    }

    @Test
    fun pairTwoComputersKeepBothConnectedCancelThirdAndForgetOne() {
        val connA = FakeConnection("host-a", "Ada's Mac")
        val connB = FakeConnection("host-b", "Fedora")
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

    @Test
    fun remoteRemovalOfOneComputerKeepsOtherConnected() {
        val connA = FakeConnection("host-a", "Ada's Mac")
        val connB = FakeConnection("host-b", "Fedora")
        val aRevoked = AtomicInteger(0)
        PairingPreferences(app).saveAll(listOf(pairingA, pairingB))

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
                                    epA ->
                                        if (aRevoked.get() > 0) {
                                            throw DirectRefusal(
                                                Direct.CLOSE_NOT_PAIRED,
                                                "",
                                                "revoked",
                                            )
                                        } else {
                                            Admission(connA, pairingA)
                                        }
                                    epB -> Admission(connB, pairingB)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled {
            model.store.hosts.value.filter { it.online }.map { it.id }.toSet() ==
                setOf("host-a", "host-b")
        }

        // Computer A drops and refuses reconnect as revoked.
        aRevoked.set(1)
        connA.close()

        settled { model.pairings == listOf(pairingB) }
        settled { model.store.hosts.value.map { it.id } == listOf("host-b") }
        assertEquals("Ada's Mac removed this phone. Pair again to reconnect.", model.notice)
        assertFalse(connB.closed)
        assertEquals(ConnectionState.Open, model.store.connection.value)
    }

    @Test
    fun backgroundGraceWindowPausesConnectionsAndForegroundResumes() {
        val connections = mutableListOf<FakeConnection>()
        PairingPreferences(app).saveAll(listOf(pairingA))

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
                            ): Admission {
                                val c = FakeConnection("host-a", "Ada's Mac")
                                synchronized(connections) { connections.add(c) }
                                return Admission(c, pairingA)
                            }
                        }
                    },
                    backgroundPauseDelayMillis = 100L,
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled { model.store.hosts.value.any { it.id == "host-a" && it.online } }
        val first = synchronized(connections) { connections.single() }

        // Brief background + foreground before grace window expires keeps the connection open.
        compose.runOnUiThread {
            model.backgrounded()
            model.foregrounded()
            ShadowLooper.idleMainLooper(150, TimeUnit.MILLISECONDS)
        }
        assertFalse(first.closed)

        // Staying backgrounded past the grace window pauses and closes the connection.
        compose.runOnUiThread {
            model.backgrounded()
            ShadowLooper.idleMainLooper(150, TimeUnit.MILLISECONDS)
        }
        settled { first.closed }
        assertEquals(listOf(pairingA), model.pairings)

        // Returning to the foreground resumes and reconnects.
        compose.runOnUiThread { model.foregrounded() }
        settled { synchronized(connections) { connections.size >= 2 } }
        settled { model.store.hosts.value.any { it.id == "host-a" && it.online } }
    }

    @Test
    fun switchingToOfflinePairedComputerTriggersReconnectAndSwitchingBackShowsOnline() {
        val aOffline = AtomicInteger(1)
        val aAttempts = AtomicInteger(0)
        val connA = FakeConnection("host-a", "Ada's Mac")
        val connB = FakeConnection("host-b", "Fedora")
        PairingPreferences(app).saveAll(listOf(pairingA, pairingB))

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
                                        aAttempts.incrementAndGet()
                                        if (aOffline.get() > 0) {
                                            throw IOException("host A unreachable")
                                        } else {
                                            Admission(connA, pairingA)
                                        }
                                    }
                                    epB -> Admission(connB, pairingB)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled { model.store.hosts.value.any { it.id == "host-b" && it.online } }
        settled { model.pairingStatuses.value["host-a"]?.state is ConnectionState.Offline }

        // Select offline computer A: switching kicks a fresh reconnect once A becomes reachable.
        val beforeSwitch = aAttempts.get()
        aOffline.set(0)
        compose.runOnUiThread { model.chooseOrderingHost("host-a") }
        settled { aAttempts.get() > beforeSwitch }
        settled { model.store.hosts.value.any { it.id == "host-a" && it.online } }
        assertEquals(ConnectionState.Open, model.pairingStatuses.value["host-a"]?.state)
        assertEquals(ConnectionState.Open, model.pairingStatuses.value["host-b"]?.state)
    }

    @Test
    fun staleOrderingHostIsReplacedOnceAllPairedComputersConnect() {
        val connA = FakeConnection("host-a", "Ada's Mac")
        PairingPreferences(app).saveAll(listOf(pairingA))
        app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)
            .edit()
            .putString("sidebarOrderingHost", "stale-host")
            .commit()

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
                            ): Admission = Admission(connA, pairingA)
                        }
                    },
                )
            )
        assertEquals("stale-host", model.orderingHost)
        compose.runOnUiThread { model.store.start() }
        settled { model.orderingHost == "host-a" }
    }

    @Test
    fun queuedAddressUpdateDoesNotResurrectForgottenPairing() {
        val connA = FakeConnection("host-a", "Ada's Mac")
        val connB = FakeConnection("host-b", "Fedora")
        PairingPreferences(app).saveAll(listOf(pairingA, pairingB))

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
                                    epA -> Admission(connA, pairingA)
                                    epB -> Admission(connB, pairingB)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled {
            model.store.hosts.value.filter { it.online }.map { it.id }.toSet() ==
                setOf("host-a", "host-b")
        }

        // Fire an address update from transport (queued onto Main) immediately before Forget runs
        // on Main.
        compose.runOnUiThread {
            connA.onMoved?.invoke(epA.copy(addrs = listOf("192.0.2.99:7842")))
            model.forget("host-a")
        }
        compose.waitForIdle()
        ShadowLooper.idleMainLooper()

        assertEquals(listOf(pairingB), model.pairings)
        assertEquals(listOf(pairingB), PairingPreferences(app).loadAll())
        assertTrue(
            "Pending removal mark for forgotten host-a must not be dropped by stale Updated",
            PairingPreferences(app).removing.load().any { it.hostId == "host-a" },
        )
    }

    @Test
    fun delayedRemovalFromReplacedSlotDoesNotDeleteReplacementPairingWithSameDeviceId() {
        val oldConn = FakeConnection("host-a", "Ada's Mac")
        val newConn = FakeConnection("host-a", "Ada's Mac")
        val allowNew = CompletableDeferred<Admission>()
        val oldRevocationQueued = CompletableDeferred<Unit>()
        val oldRevoked = AtomicInteger(0)
        // Re-pairing the same computer reuses the same device ID derived from the phone's public
        // key.
        val replacement = pairingA.copy(iroh = epA.copy(addrs = listOf("192.0.2.55:7842")))
        PairingPreferences(app).saveAll(listOf(pairingA))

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
                            ): Admission =
                                if (claim != null) {
                                    confirm("777777")
                                    allowNew.await()
                                } else if (oldRevoked.get() > 0) {
                                    oldRevocationQueued.complete(Unit)
                                    throw DirectRefusal(Direct.CLOSE_NOT_PAIRED, "", "revoked")
                                } else {
                                    Admission(oldConn, pairingA)
                                }
                        }
                    },
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled { model.store.hosts.value.any { it.id == "host-a" && it.online } }

        // Start re-pairing host-a, then force the old slot to close and emit 4001 Event.Removed
        // while keeping Main paused until BOTH Event.Removed (old slot) and replacement promotion
        // have happened — proving Main's slot-token guard rejects the delayed old Event.Removed.
        compose.runOnIdle { model.pair(linkA) }
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "777777" }
        oldRevoked.set(1)
        oldConn.close()
        runBlocking { oldRevocationQueued.await() }
        // Give DirectLink on the background dispatcher time to finish emitting Event.Removed onto
        // Main's queue (without idling Main), then promote the replacement slot before idling Main.
        val waitRevoked = System.currentTimeMillis() + 2_000
        while (
            model.pairingStatuses.value["host-a"]?.state !is ConnectionState.Offline &&
                System.currentTimeMillis() < waitRevoked
        ) {
            Thread.sleep(5)
        }
        allowNew.complete(Admission(newConn, replacement))
        val waitPromoted = System.currentTimeMillis() + 5_000
        while (
            model.pairingStatuses.value["host-a"]?.state is ConnectionState.Offline &&
                System.currentTimeMillis() < waitPromoted
        ) {
            Thread.sleep(5)
        }
        // Main still holds the pre-replacement pairing before draining queued callbacks.
        assertEquals(listOf(pairingA), model.pairings)
        settled { model.pairing == replacement }
        compose.waitForIdle()
        ShadowLooper.idleMainLooper()

        assertEquals(listOf(replacement), model.pairings)
        assertEquals(listOf(replacement), PairingPreferences(app).loadAll())
        assertFalse(newConn.closed)
    }

    @Test
    fun cancelRacingAfterPromotionStillPersistsPromotedPairing() {
        val connA = FakeConnection("host-a", "Ada's Mac")
        val allowA = CompletableDeferred<Admission>()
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
                            ): Admission {
                                confirm("888888")
                                return allowA.await()
                            }
                        }
                    },
                )
            )
        compose.runOnUiThread { model.store.start() }
        compose.runOnIdle { model.pair(linkA) }
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "888888" }

        // Complete pairing so MultiRelay promotes it on background dispatcher, and immediately run
        // cancelPairing() on Main BEFORE Main drains the queued Event.Paired callback.
        allowA.complete(Admission(connA, pairingA))
        val deadline = System.currentTimeMillis() + 5_000
        while (
            model.pairingStatuses.value["host-a"] == null && System.currentTimeMillis() < deadline
        ) {
            Thread.sleep(5)
        }
        assertNotNull(
            "Expected MultiRelay to promote host-a before Cancel",
            model.pairingStatuses.value["host-a"],
        )
        assertEquals(
            "Event.Paired must still be queued on Main before Cancel",
            emptyList<DirectPairing>(),
            model.pairings,
        )
        compose.runOnUiThread { model.cancelPairing() }
        settled { model.pairings == listOf(pairingA) }

        // Because the slot was already promoted and live, it must remain persisted and manageable.
        assertEquals(listOf(pairingA), model.pairings)
        assertEquals(listOf(pairingA), PairingPreferences(app).loadAll())
    }

    @Test
    fun staleCachedHostsArePrunedAfterDiskCacheRestores() {
        // First session caches host-b to disk.
        val connB = FakeConnection("host-b", "Old PC")
        PairingPreferences(app).saveAll(listOf(pairingB))
        val first =
            AppModel(
                app,
                routes = {
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission = Admission(connB, pairingB)
                    }
                },
            )
        compose.runOnUiThread { first.store.start() }
        settled { first.store.hosts.value.any { it.id == "host-b" && it.snapshot != null } }
        runBlocking { first.close() }

        // Next session is paired only with host-a (simulating a pre-upgrade pairing switch that
        // left
        // host-b's sidebar on disk). Once cache restores and host-a settles, host-b is pruned.
        val connA = FakeConnection("host-a", "Ada's Mac")
        PairingPreferences(app).saveAll(listOf(pairingA))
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
                            ): Admission = Admission(connA, pairingA)
                        }
                    },
                )
            )
        compose.runOnUiThread { second.store.start() }
        settled {
            second.store.cacheRestored.value &&
                second.store.hosts.value.map { it.id } == listOf("host-a")
        }
        assertFalse(second.store.hosts.value.any { it.id == "host-b" })
    }

    @Test
    fun oldRevocationBeforeReplacementWelcomePreservesEndpointAndCleansUpOnCancel() {
        val oldConn = FakeConnection("host-a", "Ada's Mac")
        val newConn = FakeConnection("host-a", "Ada's Mac")
        val allowNew = CompletableDeferred<Admission>()
        val oldRevoked = AtomicInteger(0)
        val forgottenEndpoints = mutableListOf<String>()
        val replacement = pairingA.copy(iroh = epA.copy(addrs = listOf("192.0.2.77:7842")))
        PairingPreferences(app).saveAll(listOf(pairingA))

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
                            ): Admission =
                                if (claim != null) {
                                    confirm("999999")
                                    allowNew.await()
                                } else if (oldRevoked.get() > 0) {
                                    throw DirectRefusal(Direct.CLOSE_NOT_PAIRED, "", "revoked")
                                } else {
                                    Admission(oldConn, pairingA)
                                }
                        }
                    },
                    onForgetTransportKey = { forgottenEndpoints.add(it) },
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled { model.store.hosts.value.any { it.id == "host-a" && it.online } }

        // Start replacement pairing on the same endpoint, then process the old slot's 4001
        // Event.Removed completely on Main BEFORE delivering the replacement welcome.
        compose.runOnIdle { model.pair(linkA) }
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "999999" }
        oldRevoked.set(1)
        oldConn.close()
        settled { model.pairings.isEmpty() }

        // Because a replacement pairing owns epA, its endpoint & transport key must NOT be
        // forgotten.
        assertEquals(emptyList<String>(), forgottenEndpoints)

        // Delivering the replacement welcome succeeds over the preserved endpoint.
        allowNew.complete(Admission(newConn, replacement))
        settled { model.pairings == listOf(replacement) }
        assertEquals(emptyList<String>(), forgottenEndpoints)

        // Second check: if a subsequent replacement attempt is cancelled after the old slot is
        // revoked on Main, deferred cleanup runs and forgets the endpoint once unused.
        runBlocking { model.close() }
        val oldConn2 = FakeConnection("host-a", "Ada's Mac")
        val allowCancelled = CompletableDeferred<Admission>()
        val model2 =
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
                            ): Admission =
                                if (claim != null) {
                                    confirm("123123")
                                    allowCancelled.await()
                                } else if (oldRevoked.get() > 1) {
                                    throw DirectRefusal(Direct.CLOSE_NOT_PAIRED, "", "revoked")
                                } else {
                                    Admission(oldConn2, replacement)
                                }
                        }
                    },
                    onForgetTransportKey = { forgottenEndpoints.add(it) },
                )
            )
        compose.runOnUiThread { model2.store.start() }
        settled { model2.store.hosts.value.any { it.id == "host-a" && it.online } }
        compose.runOnIdle { model2.pair(linkA) }
        settled { (model2.pairingState as? AppModel.PairingState.Pairing)?.digits == "123123" }
        oldRevoked.set(2)
        oldConn2.close()
        settled { model2.pairings.isEmpty() }
        assertEquals(emptyList<String>(), forgottenEndpoints)

        compose.runOnIdle { model2.cancelPairing() }
        settled { forgottenEndpoints == listOf(epA.endpointId) }
    }

    @Test
    fun cancelDuringBlockedPromotionAfterDeferredRevocationPreservesEndpoint() {
        val releaseOldDrain = CompletableDeferred<Unit>()
        val oldDrainEntered = CompletableDeferred<Unit>()
        val allowNew = CompletableDeferred<Admission>()
        val revokedOldSlot = AtomicInteger(0)
        val forgottenEndpoints = mutableListOf<String>()
        val replacement = pairingA.copy(iroh = epA.copy(addrs = listOf("192.0.2.88:7842")))
        val priorOnSameEndpoint = DirectPairing(null, epA, "host-a-prior", "Old Mac", "dev-prior")
        PairingPreferences(app).saveAll(listOf(pairingA, priorOnSameEndpoint))

        val priorConn = FakeConnection("host-a-prior", "Old Mac")
        val oldConn =
            object : WebSocketConnection {
                val incoming = Channel<String>(Channel.UNLIMITED)
                @Volatile var sealed = false
                private var sentHosts = false

                override val keepsItselfAlive = true

                override suspend fun send(text: String) {
                    if (text.contains("\"call\":\"snapshot\"")) {
                        val id = Regex("\"id\":(\\d+)").find(text)?.groupValues?.get(1) ?: "1"
                        incoming.trySend(
                            """{"type":"result","host":"host-a","id":$id,"result":{"threads":[],"items":[],"queued":[],"alerts":{}}}"""
                        )
                    }
                }

                override suspend fun receive(): String {
                    if (!sentHosts) {
                        sentHosts = true
                        return """{"type":"hosts","hosts":[{"id":"host-a","name":"Ada's Mac","protocol":1,"version":"1.0"}]}"""
                    }
                    val next = incoming.receiveCatching().getOrNull()
                    if (next != null) return next
                    if (sealed) {
                        oldDrainEntered.complete(Unit)
                        releaseOldDrain.await()
                    }
                    throw java.io.IOException("closed")
                }

                override suspend fun ping() = Unit

                override fun seal() {
                    sealed = true
                    incoming.close()
                }

                override fun close() {
                    incoming.close()
                }
            }
        val newConn = FakeConnection("host-a", "Ada's Mac")
        val initialAdmits = AtomicInteger(0)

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
                            ): Admission =
                                if (claim != null) {
                                    confirm("654321")
                                    allowNew.await()
                                } else if (revokedOldSlot.get() > 0) {
                                    throw DirectRefusal(Direct.CLOSE_NOT_PAIRED, "", "revoked")
                                } else if (initialAdmits.getAndIncrement() == 0) {
                                    Admission(oldConn, pairingA)
                                } else {
                                    Admission(priorConn, priorOnSameEndpoint)
                                }
                        }
                    },
                    onForgetTransportKey = { forgottenEndpoints.add(it) },
                )
            )
        try {
            compose.runOnUiThread { model.store.start() }
            settled {
                model.store.hosts.value.filter { it.online }.map { it.id }.toSet() ==
                    setOf("host-a", "host-a-prior")
            }

            // Start replacement pairing on epA, then revoke priorOnSameEndpoint with 4001 so
            // epA is added to deferredForgottenEndpoints.
            compose.runOnIdle { model.pair(linkA) }
            settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "654321" }
            revokedOldSlot.set(1)
            priorConn.close()
            settled { model.pairings == listOf(pairingA) }
            assertEquals(emptyList<String>(), forgottenEndpoints)

            // Deliver replacement welcome: promotePairingLocked clears pairingSlot and suspends
            // inside oldConn's drainAndClose() while keeping epA in promotingEndpoints.
            allowNew.complete(Admission(newConn, replacement))
            runBlocking { withTimeout(5_000) { oldDrainEntered.await() } }

            // Cancel on Main while promotion is blocked AND deferredForgottenEndpoints holds epA:
            // ownsEndpoint(epA) MUST stay true so epA's endpoint/key is NOT deleted!
            compose.runOnIdle { model.cancelPairing() }
            compose.waitForIdle()
            ShadowLooper.idleMainLooper()
            assertEquals(emptyList<String>(), forgottenEndpoints)

            // Unblock old drain: replacement finishes promoting, reconciles into pairings, and
            // endpoint/key remains preserved.
            releaseOldDrain.complete(Unit)
            settled { model.pairings == listOf(replacement) }
            assertEquals(emptyList<String>(), forgottenEndpoints)
        } finally {
            releaseOldDrain.complete(Unit)
        }
    }
}
