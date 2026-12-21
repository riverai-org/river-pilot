package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.PairingPreferences
import ai.river.pilot.R
import ai.river.pilot.kit.AccountLimitWindow
import ai.river.pilot.kit.Admission
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.MovingRiverPilot
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.PlanCredits
import ai.river.pilot.kit.ProviderLimits
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.RelayTiming
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.WebSocketConnection
import ai.river.pilot.kit.base64Url
import android.app.Application
import android.graphics.Bitmap
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.test.assertHasClickAction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.hasAnyDescendant
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isRoot
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.io.IOException
import java.time.Instant
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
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
import org.robolectric.annotation.GraphicsMode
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

    private val sampleTime = Instant.now()
    private val sampleLimits =
        listOf(
            ProviderLimits(
                "Hosted",
                listOf(
                    AccountLimitWindow(
                        "5h",
                        72,
                        resetsAt = sampleTime.plusSeconds(9_000).toString(),
                    ),
                    AccountLimitWindow(
                        "7d",
                        38,
                        resetsAt = sampleTime.plusSeconds(244_800).toString(),
                    ),
                ),
            ),
            ProviderLimits(
                "ChatGPT",
                listOf(
                    AccountLimitWindow(
                        "5h",
                        86,
                        resetsAt = sampleTime.plusSeconds(11_700).toString(),
                    ),
                    AccountLimitWindow(
                        "7d",
                        54,
                        resetsAt = sampleTime.plusSeconds(429_300).toString(),
                    ),
                ),
                PlanCredits(true, false, "42.50"),
            ),
        )

    @Test
    @Config(qualifiers = "en-rUS-w402dp-h874dp-xhdpi")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun usageOpensBothProvidersInAnotherWindowWithoutMovingSettings() {
        val dark = mutableStateOf(false)
        val computer =
            SettingsComputer("studio", "Studio Mac", ConnectionState.Open, true, 0L, 7, true)
        var calls = 0
        compose.setContent {
            RiverPilotTheme(dark = dark.value) {
                PilotSheet(onDismiss = {}) {
                    SettingsScaffold(SettingsPage.Overview, {}) { modifier ->
                        Column(modifier.verticalScroll(rememberScrollState()).padding(20.dp)) {
                            ComputersContent(
                                hosts = listOf(computer),
                                now = 0L,
                                selected = computer.id,
                                connectingId = null,
                                busy = false,
                                onSelect = {},
                                onAddComputer = {},
                                onConnect = {},
                                onForget = {},
                                onReconnect = {},
                                openDetails = {},
                                limits = { _, host ->
                                    AccountLimitsRow(host.name, true) {
                                        calls++
                                        sampleLimits
                                    }
                                },
                            )
                        }
                    }
                }
            }
        }
        val add = compose.onNodeWithTag("add-computer")
        val original = add.getBoundsInRoot()
        val automation = InstrumentationRegistry.getInstrumentation().uiAutomation
        val directory = File("build/reports/settings").apply { mkdirs() }
        for (mode in listOf("light", "dark")) {
            compose.runOnIdle { dark.value = mode == "dark" }
            compose.onNodeWithContentDescription("Refresh").assertDoesNotExist()
            compose.onNodeWithText("Usage").performClick()
            compose
                .onNode(
                    isRoot() and
                        !hasAnyDescendant(hasText("Settings")) and
                        hasAnyDescendant(hasText("Usage")) and
                        hasAnyDescendant(hasText("Studio Mac")) and
                        hasAnyDescendant(hasText(sampleLimits.first().provider)) and
                        hasAnyDescendant(hasText(sampleLimits.last().provider))
                )
                .assertExists()
            assertEquals(original, add.getBoundsInRoot())
            val amounts =
                listOf("72% left", "38% left", "86% left", "54% left", "42.50").map {
                    compose
                        .onNodeWithText(it, useUnmergedTree = true)
                        .assertIsDisplayed()
                        .getBoundsInRoot()
                }
            assertEquals(1, amounts.map { it.right }.distinct().size)
            val image = checkNotNull(automation.takeScreenshot())
            directory.resolve("usage-$mode.png").outputStream().use {
                image.compress(Bitmap.CompressFormat.PNG, 100, it)
            }
            image.recycle()
            compose.onNodeWithText("Close").performClick()
            compose.onNodeWithText("42.50").assertDoesNotExist()
        }
        compose.runOnIdle { assertEquals(2, calls) }
    }

    @Test
    @Config(qualifiers = "w320dp-h667dp")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun usageScrollsAndKeepsSeparateTouchTargetsAtDoubleFontSize() {
        var requests = 0
        compose.setContent {
            CompositionLocalProvider(
                LocalDensity provides Density(LocalDensity.current.density, fontScale = 2f)
            ) {
                RiverPilotTheme {
                    AccountLimitsRow("Studio Mac", true) {
                        requests++
                        sampleLimits
                    }
                }
            }
        }
        val limits = compose.onNodeWithText(app.getString(R.string.settings_account_limits))
        val entry = limits.assertIsDisplayed().assertHasClickAction().getBoundsInRoot()
        assertTrue(entry.bottom - entry.top >= 48.dp)
        limits.performClick()
        val refresh =
            compose.onNodeWithContentDescription(app.getString(R.string.settings_limits_refresh))
        val close = compose.onNodeWithText("Close")
        val bounds =
            listOf(close, refresh).map { action ->
                val rect = action.assertIsDisplayed().assertHasClickAction().getBoundsInRoot()
                assertTrue(
                    "Target squeezed: $rect",
                    rect.right - rect.left >= 48.dp && rect.bottom - rect.top >= 48.dp,
                )
                assertTrue("Target clipped: $rect", rect.left >= 0.dp && rect.right <= 320.dp)
                rect
            }
        assertTrue(bounds[0].right <= bounds[1].left || bounds[0].bottom <= bounds[1].top)
        compose.onNodeWithText("Studio Mac").assertIsDisplayed()
        compose.onNodeWithText("42.50").performScrollTo().assertIsDisplayed()
        refresh.assertIsDisplayed().performClick()
        compose.runOnIdle { assertEquals(2, requests) }
        close.assertIsDisplayed().performClick()
        refresh.assertDoesNotExist()
        compose.onNodeWithText(sampleLimits.first().provider).assertDoesNotExist()
        limits.assertIsDisplayed()
    }

    @Test
    fun usageLoadsOnlyOnOpeningAndClearsOnRefreshAndDisconnect() {
        var requests = 0
        val online = mutableStateOf(true)
        val refresh = CompletableDeferred<List<ProviderLimits>?>()
        compose.setContent {
            AccountLimitsRow("Studio Mac", online.value) {
                when (++requests) {
                    1 ->
                        listOf(
                            ProviderLimits(
                                "Hosted",
                                listOf(
                                    AccountLimitWindow(
                                        "7d",
                                        72,
                                        "Pool 1",
                                        Instant.now().plusSeconds(30).toString(),
                                    )
                                ),
                            ),
                            ProviderLimits(
                                "ChatGPT",
                                emptyList(),
                                PlanCredits(true, false, "42.50"),
                            ),
                        )
                    2 -> refresh.await()
                    else -> listOf(ProviderLimits("Hosted", emptyList()))
                }
            }
        }
        compose.runOnIdle { assertEquals(0, requests) }
        compose.onNodeWithText("Usage").performClick()
        compose.onNodeWithText("Pool 1 · 7d").assertIsDisplayed()
        compose.onNodeWithText("ChatGPT").assertIsDisplayed()
        compose.onNodeWithText("42.50").assertIsDisplayed()
        compose.onNodeWithText("72% left").assertIsDisplayed()
        compose.onNodeWithText("Resets ", substring = true).assertIsDisplayed()
        compose.mainClock.advanceTimeBy(31_000)
        compose.onNodeWithText("72% left").assertDoesNotExist()
        compose.onNodeWithText("Resets ", substring = true).assertDoesNotExist()
        compose.onNodeWithText("Refresh to update").assertIsDisplayed()
        compose.onNodeWithText("42.50").assertIsDisplayed()
        compose.runOnIdle { assertEquals(1, requests) }
        val refreshAction = compose.onNodeWithContentDescription("Refresh")
        refreshAction.performClick()
        refreshAction.assertDoesNotExist()
        compose.onNodeWithContentDescription("Loading usage").assertIsDisplayed()
        compose.onNodeWithText("72% left").assertDoesNotExist()
        compose.onNodeWithText("42.50").assertDoesNotExist()
        compose.runOnIdle { refresh.complete(null) }
        compose.onNodeWithText("Usage unavailable").assertIsDisplayed()
        refreshAction.performClick()
        compose.onNodeWithText("No usage limits reported").assertIsDisplayed()
        compose.runOnIdle { online.value = false }
        compose.onNodeWithText("No usage limits reported").assertDoesNotExist()
        compose.onNodeWithText("Account limits unavailable").assertIsDisplayed()
        compose.runOnIdle { assertEquals(3, requests) }
    }

    @Test
    fun usageFollowsOnlyTheSelectedPairedComputer() {
        val computers =
            listOf("Alpha", "Beta", "Linked").map { name ->
                SettingsComputer(
                    name,
                    name,
                    ConnectionState.Open,
                    true,
                    0L,
                    null,
                    paired = name != "Linked",
                )
            }
        val selected = mutableStateOf("Alpha")
        val calls = mutableListOf<String>()
        compose.setContent {
            ComputersContent(
                hosts = computers,
                now = 0L,
                selected = selected.value,
                connectingId = null,
                busy = false,
                onSelect = { selected.value = it },
                onAddComputer = {},
                onConnect = {},
                onForget = {},
                onReconnect = null,
                limits = { _, host ->
                    AccountLimitsRow(host.name, true) {
                        calls += host.id
                        listOf(
                            ProviderLimits(
                                "Hosted",
                                listOf(AccountLimitWindow("5h", if (host.id == "Alpha") 75 else 12)),
                            )
                        )
                    }
                },
            )
        }
        compose.onNodeWithText("Usage").performClick()
        compose.onNodeWithText("75% left").assertIsDisplayed()
        compose.runOnIdle { selected.value = "Beta" }
        compose.onNodeWithText("75% left").assertDoesNotExist()
        compose.onNodeWithText("Usage").performClick()
        compose.onNodeWithText("12% left").assertIsDisplayed()
        compose.onNodeWithText("Close").performClick()
        compose.onNodeWithText("Linked").performClick()
        compose.onNodeWithText("Usage").assertDoesNotExist()
        compose.runOnIdle { assertEquals(listOf("Alpha", "Beta"), calls) }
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
    fun sustainedOutageOpensRecoveryThenSettingsReconnectsBeforeAutomaticRetry() {
        PairingPreferences(app).save(pairingA)
        val offline = AtomicBoolean(true)
        val route =
            object : DirectRoute {
                override val hasConnectDeadline = false

                override suspend fun admit(
                    request: RelayRequest,
                    claim: PairingClaim?,
                    confirm: (digits: String) -> Unit,
                ): Admission {
                    if (offline.get()) throw IOException("Computer unavailable")
                    return Admission(
                        FakeHostConnection(pairingA.hostId, pairingA.hostName),
                        pairingA,
                    )
                }
            }
        val model =
            track(
                AppModel(
                    app,
                    routes = { route },
                    timing = fastRelayTiming.copy(firstBackoff = 120_000, maxBackoff = 120_000),
                )
            )
        compose.runOnUiThread { model.store.start() }
        settled { model.pairingStatuses.value[pairingA.hostId]?.state is ConnectionState.Offline }
        val clock = AtomicLong(100_000L)
        compose.setContent {
            RiverPilotTheme {
                if (model.showSettings) SettingsScreen(model, onDone = {})
                else
                    ConnectionStatus(
                        model,
                        pairingA.hostId,
                        onSettings = { model.showSettings = true },
                        nowMillis = clock::get,
                    )
            }
        }
        val offlineTitle = app.getString(R.string.connection_host_offline, pairingA.hostName)
        clock.set(107_999L)
        compose.mainClock.advanceTimeBy(2_000)
        compose.onNodeWithText(offlineTitle).assertDoesNotExist()
        clock.set(108_000L)
        compose.mainClock.advanceTimeBy(2_000)
        compose.onNodeWithText(offlineTitle).performClick()
        compose
            .onNodeWithText(app.getString(R.string.offline_host_title, pairingA.hostName))
            .assertIsDisplayed()
        compose.onNodeWithText(app.getString(R.string.offline_retry)).assertIsDisplayed()
        compose.onNodeWithText(app.getString(R.string.settings_title)).performClick()
        compose.onNodeWithText(app.getString(R.string.offline_retry)).assertDoesNotExist()
        val row = compose.onNodeWithText(pairingA.hostName)
        row.assertTextContains(app.getString(R.string.connection_offline))
        compose.onNodeWithTag("settings-computers").performClick()
        offline.set(false)
        compose.onNodeWithTag("settings-reconnect").assertIsDisplayed().performClick()
        settled { model.store.host(pairingA.hostId)?.hasCurrentSnapshot == true }
        row.assertTextContains(app.getString(R.string.settings_online), substring = true)
        assertEquals(listOf(pairingA), model.pairings)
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
        compose.onNodeWithTag("forget-computer-host-a").assertDoesNotExist()
        compose.onNodeWithTag("settings-computers").performClick()
        compose.onNodeWithTag("forget-computer-host-a").performClick()
        compose.onNodeWithText("Forget Ada's Mac?").assertExists()
        compose.onNodeWithTag("forget-computer-confirm").performClick()
        settled { model.pairings == listOf(pairingB) }
        settled { model.store.hosts.value.map { it.id } == listOf("host-b") }
        // The model prunes the host immediately; the relay closes its socket on its dispatcher.
        settled { connA.closed }
        assertTrue(connA.closed)
        assertFalse(connB.closed)
        assertEquals("host-b", model.orderingHost)
    }
}
