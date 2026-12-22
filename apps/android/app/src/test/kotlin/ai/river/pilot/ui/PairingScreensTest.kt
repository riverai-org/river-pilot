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
import ai.river.pilot.kit.RelayError
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.WebSocketConnection
import ai.river.pilot.kit.base64Url
import android.app.Application
import android.content.ClipData
import android.content.ClipboardManager
import android.net.Uri
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.unit.dp
import androidx.core.graphics.ColorUtils
import java.io.IOException
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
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

/**
 * Pairing with a version 2 link: the phone shows the digits the computer shows beside its Allow,
 * and says how the attempt ended. The Iroh dial is a protocol fake that the test answers for the
 * computer.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class PairingScreensTest {
    @get:Rule val compose = createComposeRule()
    private val models = mutableListOf<AppModel>()
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    @After
    fun tearDown() {
        runBlocking { models.forEach { it.close() } }
        models.clear()
    }

    private fun track(model: AppModel): AppModel = model.also { models.add(it) }

    private val endpoint =
        RiverPilotAddress.Iroh(
            "b".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.7:7842"),
        )
    private val link = PairingLink(endpoint, ByteArray(32) { 3 }.base64Url(), "h1", "Ada's Mac")
    private val welcomed = DirectPairing(null, endpoint, "h1", "Ada's Mac", "d1")

    /** Each attempt shows the next digits, then waits for the test's answer for the computer. */
    private class FakeDial : DirectRoute {
        val digits = Channel<String>(Channel.UNLIMITED)
        var answer = CompletableDeferred<Admission>()
        val claims = mutableListOf<PairingClaim?>()
        val cancelled = AtomicInteger()

        override val hasConnectDeadline: Boolean
            get() = false

        override suspend fun admit(
            request: RelayRequest,
            claim: PairingClaim?,
            confirm: (digits: String) -> Unit,
        ): Admission {
            synchronized(claims) { claims.add(claim) }
            try {
                confirm(digits.receive())
                return answer.await()
            } catch (cancel: CancellationException) {
                cancelled.incrementAndGet()
                throw cancel
            }
        }
    }

    /** A connection that carries nothing until the test ends. */
    private class Quiet : WebSocketConnection {
        override suspend fun send(text: String) = Unit

        override suspend fun receive(): String = awaitCancellation()

        override suspend fun ping() = Unit

        override fun close() = Unit

        override val keepsItselfAlive: Boolean
            get() = true
    }

    private fun model(dial: DirectRoute) =
        track(
            AppModel(
                app,
                routes = { address ->
                    if (address is RiverPilotAddress.Iroh) dial else error("only Iroh here")
                },
            )
        )

    private fun settled(check: () -> Boolean) =
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            check()
        }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun pairingTitleContrastsWithThePageInBothThemes() {
        val model = model(FakeDial())
        val dark = mutableStateOf(false)
        compose.setContent { RiverPilotTheme(dark = dark.value) { PairingScreen(model) } }
        for (night in listOf(false, true)) {
            compose.runOnIdle { dark.value = night }
            val title = compose.onNodeWithTag("pairing-welcome").captureToImage().asAndroidBitmap()
            val page = title.getPixel(0, 0)
            val hasVisibleText =
                (0 until title.height).any { y ->
                    (0 until title.width).any { x ->
                        ColorUtils.calculateContrast(title.getPixel(x, y), page) >= 4.5
                    }
                }
            assertTrue("Pairing title blends into the page (dark=$night)", hasVisibleText)
        }
    }

    @Test
    fun theDigitsShowWhileTheComputerAsksToAllowAndADenialSaysWhoRefused() {
        val dial = FakeDial()
        val model = model(dial)
        compose.setContent { RiverPilotTheme { PairingScreen(model) } }
        compose.runOnIdle { model.pair(link) }
        settled { model.pairingState == AppModel.PairingState.Pairing("Ada's Mac") }
        compose.onNodeWithText("Connecting to Ada's Mac…").assertExists()

        dial.digits.trySend("418207")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "418207" }
        compose
            .onNodeWithText(
                "Ada's Mac should show these digits. Choose Allow there only if they match."
            )
            .assertExists()
        compose.onNodeWithTag("pairing-digits").assertTextEquals("418 207")
        val spoken =
            compose
                .onNodeWithTag("pairing-digits")
                .fetchSemanticsNode()
                .config[SemanticsProperties.ContentDescription]
        assertEquals(listOf("4 1 8 2 0 7"), spoken)
        compose.onNodeWithText("Connecting to Ada's Mac…").assertDoesNotExist()

        dial.answer.completeExceptionally(DirectRefusal(Direct.CLOSE_DENIED, "", "denied"))
        settled { model.pairingState is AppModel.PairingState.Failed }
        compose.onNodeWithTag("pairing-error").assertTextEquals("Refused on Ada's Mac.")
        compose.onNodeWithTag("pairing-digits").assertDoesNotExist()
        assertEquals(null, model.pairing)
    }

    /**
     * A computer that allows the phone, drops the connection, and answers its reconnect as one that
     * removed it (4001 `revoked`). Later pairing attempts show the next digits, then wait for the
     * test's answer, as [FakeDial] does.
     */
    private class RemovingDial : DirectRoute {
        val digits = Channel<String>(Channel.UNLIMITED)
        var answer = CompletableDeferred<Admission>()

        override val hasConnectDeadline: Boolean
            get() = false

        override suspend fun admit(
            request: RelayRequest,
            claim: PairingClaim?,
            confirm: (digits: String) -> Unit,
        ): Admission {
            if (claim == null) throw DirectRefusal(Direct.CLOSE_NOT_PAIRED, "", "revoked")
            confirm(digits.receive())
            return answer.await()
        }
    }

    /** A connection the computer drops at once. */
    private class Dropped : WebSocketConnection {
        override suspend fun send(text: String) = Unit

        override suspend fun receive(): String = throw java.io.IOException("connection reset")

        override suspend fun ping() = Unit

        override fun close() = Unit

        override val keepsItselfAlive: Boolean
            get() = true
    }

    private val removed = "Ada's Mac removed this phone. Pair again to reconnect."

    /** A phone paired with Ada's Mac, which then removed it: the pairing screen says so. */
    private fun removedPhone(): Pair<AppModel, RemovingDial> {
        val dial = RemovingDial()
        val model =
            track(
                AppModel(
                    app,
                    routes = { address ->
                        if (address is RiverPilotAddress.Iroh) dial else error("only Iroh here")
                    },
                )
            )
        compose.setContent { RiverPilotTheme { PairingScreen(model) } }
        compose.runOnIdle { model.pair(link) }
        dial.digits.trySend("418207")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "418207" }
        dial.answer.complete(Admission(Dropped(), welcomed))
        settled { model.notice == removed }
        compose.onNodeWithTag("pairing-notice").assertTextEquals(removed)
        dial.answer = CompletableDeferred()
        return model to dial
    }

    @Test
    fun aNewPairingShowsOnlyItsOwnOutcomeNotThatTheLastComputerRemovedThePhone() {
        val (model, dial) = removedPhone()
        compose.runOnIdle { model.pair(link) }
        settled { model.pairingState == AppModel.PairingState.Pairing("Ada's Mac") }
        compose.onNodeWithTag("pairing-notice").assertDoesNotExist()
        dial.digits.trySend("905114")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "905114" }
        dial.answer.completeExceptionally(DirectRefusal(Direct.CLOSE_DENIED, "", "denied"))
        settled { model.pairingState is AppModel.PairingState.Failed }
        compose.onNodeWithTag("pairing-error").assertTextEquals("Refused on Ada's Mac.")
        compose.onNodeWithTag("pairing-notice").assertDoesNotExist()
    }

    @Test
    fun aPastedLinkThatDoesNotReadShowsOnlyThatNotTheEarlierRemoval() {
        val (model, _) = removedPhone()
        compose.runOnIdle { model.pair("river-pilot://pair?v=9") }
        settled { model.pairingState is AppModel.PairingState.Failed }
        compose.onNodeWithTag("pairing-notice").assertDoesNotExist()
    }

    @Test
    fun anOpenedLinkThatDoesNotReadShowsOnlyThatNotTheEarlierRemoval() {
        val (model, _) = removedPhone()
        compose.runOnIdle { model.offer("river-pilot://pair?v=9") }
        settled { model.pairingState is AppModel.PairingState.Failed }
        compose.onNodeWithTag("pairing-notice").assertDoesNotExist()
    }

    @Test
    fun cancelWhileTheComputerAsksEndsTheDialAndPairsNothing() {
        val dial = FakeDial()
        val model = model(dial)
        compose.setContent { RiverPilotTheme { PairingScreen(model) } }
        compose.runOnIdle { model.pair(link) }
        dial.digits.trySend("418207")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "418207" }

        compose.onNodeWithTag("pairing-cancel").performClick()
        settled { dial.cancelled.get() == 1 }
        settled { model.pairingState == AppModel.PairingState.Idle }
        compose.onNodeWithTag("pairing-confirm").assertDoesNotExist()
        assertEquals(null, model.pairing)
    }

    @Test
    fun allowedOnTheComputerThePhoneSavesItsIrohPairing() {
        val dial = FakeDial()
        val model = model(dial)
        compose.setContent { RiverPilotTheme { PairingScreen(model) } }
        compose.runOnIdle { model.pair(link) }
        dial.digits.trySend("418207")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "418207" }

        dial.answer.complete(Admission(Quiet(), welcomed))
        settled { model.pairing == welcomed }
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        assertEquals(welcomed, PairingPreferences(app).load())
        assertEquals(link.code, dial.claims.single()?.code)
        assertTrue(dial.claims.single()?.name.orEmpty().isNotEmpty())
    }

    private fun pairedPhone(dial: FakeDial, host: MobileFixtureHost? = null): AppModel {
        val saved =
            DirectPairing(
                null,
                endpoint.copy(endpointId = "c".repeat(64)),
                host?.id ?: "h0",
                "Old Mac",
                "d0",
            )
        PairingPreferences(app).save(saved)
        val model =
            track(
                AppModel(
                    app,
                    routes = { address ->
                        if (address == saved.iroh) {
                            object : DirectRoute {
                                override val hasConnectDeadline = false

                                override suspend fun admit(
                                    request: RelayRequest,
                                    claim: PairingClaim?,
                                    confirm: (digits: String) -> Unit,
                                ) = Admission(host ?: Quiet(), saved)
                            }
                        } else {
                            dial
                        }
                    },
                )
            )
        assertTrue(model.connects)
        return model
    }

    @Test
    fun acceptedExternalLinkShowsApprovalAboveSettingsAndReturnsOnCancel() {
        val dial = FakeDial()
        val model = pairedPhone(dial)
        model.showSettings = true
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        acceptAndCancelAboveSheet(model, dial)
        compose.onNodeWithTag("add-computer").assertIsDisplayed()
        assertTrue(model.showSettings)
    }

    @Test
    fun acceptedExternalLinkReturnsToLocallyOwnedDocumentsSheet() {
        val dial = FakeDial()
        val host = MobileFixtureHost(true, null)
        val model = pairedPhone(dial, host)
        model.store.start()
        compose.setContent { RiverPilotTheme { RootScreen(model) } }
        settled { model.store.host(host.id)?.snapshot != null }
        compose.runOnIdle { model.open(ThreadKey(host.id, host.runningThread)) }
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithTag("menu-documents").performClick()
        val close = compose.onNodeWithTag("close-thread-documents").assertIsDisplayed()
        acceptAndCancelAboveSheet(model, dial)
        close.assertIsDisplayed().performClick()
        close.assertDoesNotExist()
    }

    private fun acceptAndCancelAboveSheet(model: AppModel, dial: FakeDial) {
        compose.runOnIdle { model.offeredLink = link }
        compose.onNodeWithTag("offered-pair").performClick()
        dial.digits.trySend("905113")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "905113" }
        compose
            .onNodeWithTag("pairing-digits")
            .assert(hasAnyAncestor(isDialog()))
            .assertTextEquals("905 113")
            .assertIsDisplayed()
        compose.onNodeWithTag("pairing-cancel").assertIsDisplayed().performClick()
        settled { model.pairingState == AppModel.PairingState.Idle }
    }

    @Test
    fun aPhonePairedWithAnotherComputerShowsTheDigitsInTheProgressDialog() {
        val dial = FakeDial()
        val model = pairedPhone(dial)
        val saved = model.pairing
        compose.setContent { RiverPilotTheme { PairingBanner(model) } }
        compose.runOnIdle { model.pair(link) }
        dial.digits.trySend("905113")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "905113" }
        compose.onNodeWithText("Confirm on Ada's Mac. It should show").assertExists()
        compose.onNodeWithTag("pairing-digits").assertTextEquals("905 113")
        compose.onNodeWithText("Cancel").performClick()
        settled { model.pairingState == AppModel.PairingState.Idle }
        assertEquals(saved, model.pairing)
    }

    @Test
    fun aSecondExternalLinkIsIgnoredWhileAConfirmationPromptIsShowing() {
        val firstLink = link
        val secondLink =
            PairingLink(
                endpoint.copy(endpointId = "c".repeat(64)),
                ByteArray(32) { 9 }.base64Url(),
                "h2",
                "Intruder Mac",
            )
        val parsed = mapOf("link-1" to firstLink, "link-2" to secondLink)
        val dial = FakeDial()
        val model =
            track(
                AppModel(
                    app,
                    routes = { address ->
                        if (address is RiverPilotAddress.Iroh) dial else error("only Iroh here")
                    },
                    parseLink = { text ->
                        parsed[text] ?: throw ai.river.pilot.kit.PairingLinkProblem("bad link")
                    },
                )
            )
        compose.setContent {
            RiverPilotTheme {
                model.offeredLink?.let { offered -> OfferedLinkDialog(model, offered) }
            }
        }
        compose.runOnIdle { model.offer("link-1") }
        settled { model.offeredLink == firstLink }
        compose.onNodeWithText("Pair with Ada's Mac?").assertExists()

        // A second intent (valid or malformed) arriving while the prompt is open is ignored.
        compose.runOnIdle {
            model.offer("link-2")
            model.offer("bad-link")
        }
        compose.waitForIdle()
        assertEquals(firstLink, model.offeredLink)
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
        compose.onNodeWithText("Pair with Ada's Mac?").assertExists()
        compose.onNodeWithText("Pair with Intruder Mac?").assertDoesNotExist()

        // Confirming pairs the first link and clears offeredLink; a later offer can then appear.
        compose.onNodeWithTag("offered-pair").performClick()
        settled { model.offeredLink == null }
        settled { dial.claims.size == 1 }
        assertEquals(firstLink.code, dial.claims.single()?.code)

        compose.runOnIdle { model.offer("link-2") }
        settled { model.offeredLink == secondLink }
        compose.onNodeWithText("Pair with Intruder Mac?").assertExists()
    }

    @Test
    fun externalPairingPromptStripsControlAndBidiCharactersFromTheName() {
        val spoofedLink =
            link.copy(name = "Ada\u202EcaM\u202C\u202D\u2066\u2069\u0000\n\r\t\u001B\u2028 Mac")
        val invisibleNameLink = link.copy(name = "\u202E\u202D\u0000\n\t ")
        val parsed = mapOf("spoofed" to spoofedLink, "invisible" to invisibleNameLink)
        val dial = FakeDial()
        val model =
            track(
                AppModel(
                    app,
                    routes = { address ->
                        if (address is RiverPilotAddress.Iroh) dial else error("only Iroh here")
                    },
                    parseLink = { text -> parsed.getValue(text) },
                )
            )
        compose.setContent {
            RiverPilotTheme {
                model.offeredLink?.let { offered -> OfferedLinkDialog(model, offered) }
            }
        }

        compose.runOnIdle { model.offer("spoofed") }
        settled { model.offeredLink == spoofedLink }
        compose.onNodeWithText("Pair with AdacaM Mac?").assertExists()
        assertPairingDetails()
        compose.onNodeWithTag("offered-pair").performClick()
        settled { model.pairingState == AppModel.PairingState.Pairing("AdacaM Mac") }

        compose.runOnIdle { model.offer("invisible") }
        settled { model.offeredLink == invisibleNameLink }
        compose.onNodeWithText("Pair with this River Pilot?").assertExists()
        assertPairingDetails()
    }

    private fun assertPairingDetails() {
        compose.onNodeWithText("Endpoint ${endpoint.endpointId.take(12)}…").assertIsDisplayed()
        compose
            .onNodeWithText(
                "This computer will receive what you type. Only pair if you just created this code on your own computer in"
            )
            .assertIsDisplayed()
        compose.onNodeWithText("River Pilot → Settings → Phones.").assertIsDisplayed()
    }

    /**
     * A dial whose attempts are driven step-by-step from the test: throwing an [IOException] (and
     * staying offline while [offlineReason] is set) or delivering six confirmation digits.
     */
    private class SteppedDial : DirectRoute {
        @Volatile var offlineReason: String? = null
        val steps = Channel<Any>(Channel.UNLIMITED)
        var answer = CompletableDeferred<Admission>()

        override val hasConnectDeadline: Boolean
            get() = false

        override suspend fun admit(
            request: RelayRequest,
            claim: PairingClaim?,
            confirm: (digits: String) -> Unit,
        ): Admission {
            offlineReason?.let { throw IOException(it) }
            when (val next = steps.receive()) {
                is Throwable -> throw next
                is String -> confirm(next)
                else -> error("unexpected step: $next")
            }
            return answer.await()
        }
    }

    private fun assertFitsInViewport(tag: String, viewportHeightPx: Float) {
        val bounds = compose.onNodeWithTag(tag).fetchSemanticsNode().boundsInRoot
        assertTrue(
            "$tag must sit strictly within [0, $viewportHeightPx] with positive size: $bounds",
            bounds.top >= 0f &&
                bounds.width > 0f &&
                bounds.height > 0f &&
                bounds.bottom <= viewportHeightPx + 1f,
        )
    }

    @Test
    fun pairingStatusApprovalOfflineAndErrorRenderAboveTheFoldWithIntactChildTags() {
        val dial = SteppedDial()
        val model = model(dial)
        compose.runOnUiThread { model.store.start() }
        try {
            compose.setContent { RiverPilotTheme { PairingScreen(model) } }
            val screenNode = compose.onNodeWithTag("pairing-screen").fetchSemanticsNode()
            val density = screenNode.layoutInfo.density
            val viewportHeightPx = screenNode.boundsInRoot.height
            assertTrue(
                "unexpectedly tiny test viewport: $viewportHeightPx px",
                viewportHeightPx >= with(density) { 667.dp.toPx() },
            )

            // 1. Connecting progress (offline = null): progress + Cancel fit on screen.
            compose.runOnIdle { model.pair(link) }
            settled { model.pairingState == AppModel.PairingState.Pairing("Ada's Mac") }
            compose.waitForIdle()
            compose.onNodeWithText("Connecting to Ada's Mac…").assertExists()
            assertFitsInViewport("pairing-progress", viewportHeightPx)
            assertFitsInViewport("pairing-cancel", viewportHeightPx)

            // 2. Offline retry while pairing: progress + offline + Cancel all keep distinct tags.
            compose.runOnIdle { model.cancelPairing() }
            settled { model.pairingState == AppModel.PairingState.Idle }
            dial.offlineReason = "No route"
            compose.runOnIdle { model.pair(link) }
            settled {
                model.pairingState == AppModel.PairingState.Pairing("Ada's Mac") &&
                    model.store.connection.value is ConnectionState.Offline
            }
            compose.waitForIdle()
            compose
                .onNodeWithTag("pairing-offline")
                .assertTextEquals(
                    "Not reached yet: No route. Still trying; check that this phone is on a network that reaches the computer."
                )
            assertFitsInViewport("pairing-progress", viewportHeightPx)
            assertFitsInViewport("pairing-offline", viewportHeightPx)
            assertFitsInViewport("pairing-cancel", viewportHeightPx)

            // 3. Awaiting 6-digit approval: prompt, digits, and Cancel fit on screen.
            dial.offlineReason = null
            compose.runOnIdle { model.store.reconnectNow(fresh = true) }
            dial.steps.trySend("418207")
            settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "418207" }
            compose.waitForIdle()
            assertFitsInViewport("pairing-confirm", viewportHeightPx)
            assertFitsInViewport("pairing-approval", viewportHeightPx)
            assertFitsInViewport("pairing-digits", viewportHeightPx)
            assertFitsInViewport("pairing-cancel", viewportHeightPx)

            // 4. Failure routes to the Scan/Paste step and keeps error visible on screen.
            compose.runOnIdle {
                model.cancelPairing()
                model.pair("river-pilot://pair?v=9")
            }
            settled { model.pairingState is AppModel.PairingState.Failed }
            compose.waitForIdle()
            assertFitsInViewport("pairing-error", viewportHeightPx)
        } finally {
            compose.runOnIdle { model.cancelPairing() }
        }
    }

    @Test
    @Config(qualifiers = "w360dp-h340dp")
    fun pairingScreenPreservesPastedLinkAcrossCancelAndShowsStatusInCompactViewport() {
        val dial = SteppedDial()
        val model =
            track(
                AppModel(
                    app,
                    routes = { address ->
                        if (address is RiverPilotAddress.Iroh) dial else error("only Iroh here")
                    },
                    parseLink = { text ->
                        if (text == "valid") link
                        else throw ai.river.pilot.kit.PairingLinkProblem("Not a pairing link.")
                    },
                )
            )
        val clipboard = app.getSystemService(ClipboardManager::class.java)!!
        compose.runOnUiThread { model.store.start() }
        try {
            compose.setContent {
                RiverPilotTheme { PairingScreen(model, initialPage = PairingPage.Scan) }
            }
            val viewportHeightPx =
                compose.onNodeWithTag("pairing-screen").fetchSemanticsNode().boundsInRoot.height

            // Paste -> Connect -> PairingProgress takes the scan step's place -> Cancel returns to
            // Scan/Paste with the pasted link preserved for retry.
            clipboard.setPrimaryClip(ClipData.newPlainText("link", "valid"))
            compose.onNodeWithTag("pairing-paste").performClick()
            compose.onNodeWithTag("pairing-link").assertTextContains("valid")
            compose.onNodeWithTag("pairing-connect").performClick()
            settled { model.pairingState == AppModel.PairingState.Pairing("Ada's Mac") }
            compose.waitForIdle()
            assertFitsInViewport("pairing-progress", viewportHeightPx)
            compose.onNodeWithTag("pairing-cancel").performClick()
            settled { model.pairingState == AppModel.PairingState.Idle }
            compose.waitForIdle()
            compose.onNodeWithTag("pairing-link").assertTextContains("valid")
            compose.onNodeWithTag("pairing-connect").assertIsEnabled()

            // Pasting a bad link and tapping Connect shows the error on the Scan step.
            clipboard.setPrimaryClip(ClipData.newPlainText("link", "bad-1"))
            compose.onNodeWithTag("pairing-paste").performClick()
            compose.onNodeWithTag("pairing-connect").performClick()
            settled { model.pairingState == AppModel.PairingState.Failed("Not a pairing link.") }
            compose.waitForIdle()
            compose.onNodeWithTag("pairing-error").assertTextEquals("Not a pairing link.")

            // Offline error and 6-digit confirmation stay visible in the compact viewport.
            compose.runOnIdle { model.pair("valid") }
            settled { model.pairingState == AppModel.PairingState.Pairing("Ada's Mac") }
            dial.offlineReason = "No route"
            dial.steps.trySend(IOException("No route"))
            settled { model.store.connection.value is ConnectionState.Offline }
            compose.waitForIdle()
            assertFitsInViewport("pairing-offline", viewportHeightPx)

            dial.offlineReason = null
            compose.runOnIdle { model.store.reconnectNow(fresh = true) }
            dial.steps.trySend("418207")
            settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "418207" }
            compose.waitForIdle()
            assertFitsInViewport("pairing-digits", viewportHeightPx)
            assertFitsInViewport("pairing-cancel", viewportHeightPx)
        } finally {
            compose.runOnIdle { model.cancelPairing() }
        }
    }

    /**
     * A connection that stays open until [close] ends its reader, and can emit live Iroh address
     * updates through [MovingRiverPilot].
     */
    private class ClosableQuiet : WebSocketConnection, MovingRiverPilot {
        private val closed = CompletableDeferred<Unit>()
        @Volatile var moved: ((RiverPilotAddress.Iroh) -> Unit)? = null

        override suspend fun send(text: String) = Unit

        override suspend fun receive(): String {
            closed.await()
            throw RelayError.SocketClosed(1000, "")
        }

        override suspend fun ping() = Unit

        override fun close() {
            closed.complete(Unit)
        }

        override fun follow(moved: (RiverPilotAddress.Iroh) -> Unit) {
            this.moved = moved
        }

        override val keepsItselfAlive: Boolean
            get() = true
    }

    @Test
    fun pastePopulatesTheLinkKeepsItOnFailureOrCancelAndClearsItOncePaired() {
        val secondEndpoint = endpoint.copy(endpointId = "c".repeat(64))
        val secondLink =
            PairingLink(secondEndpoint, ByteArray(32) { 4 }.base64Url(), "h2", "Grace's Mac")
        val secondWelcomed = DirectPairing(null, secondEndpoint, "h2", "Grace's Mac", "d2")
        val dial = FakeDial()
        val opened = mutableListOf<ClosableQuiet>()
        fun quiet() = ClosableQuiet().also { synchronized(opened) { opened.add(it) } }
        val parsed = mapOf("link-1" to link, "link-2" to secondLink)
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
                            ): Admission =
                                if (claim == null) {
                                    Admission(
                                        quiet(),
                                        if (address.endpointId == secondEndpoint.endpointId)
                                            secondWelcomed
                                        else welcomed,
                                    )
                                } else {
                                    dial.admit(request, claim, confirm)
                                }
                        }
                    },
                    parseLink = { text ->
                        parsed[text]
                            ?: throw ai.river.pilot.kit.PairingLinkProblem(
                                "Malformed pairing link."
                            )
                    },
                )
            )
        val clipboard = app.getSystemService(ClipboardManager::class.java)!!
        try {
            compose.setContent {
                RiverPilotTheme {
                    if (!model.connects) {
                        PairingScreen(model)
                    } else {
                        SettingsScreen(model, onDone = {})
                    }
                }
            }

            // Walk Welcome -> Computer -> Scan/Paste.
            compose.onNodeWithTag("pairing-start").performClick()
            compose.onNodeWithTag("pairing-next").performClick()

            // A non-text URI clip leaves existing typed input untouched.
            compose.onNodeWithTag("pairing-link").performTextInput("typed-draft")
            clipboard.setPrimaryClip(ClipData.newRawUri("uri", Uri.parse("content://example/clip")))
            compose.onNodeWithTag("pairing-paste").performClick()
            compose.onNodeWithTag("pairing-link").assertTextContains("typed-draft")

            // Pasting a malformed link and tapping Connect keeps the link in the field on failure.
            clipboard.setPrimaryClip(ClipData.newPlainText("link", "bad-link"))
            compose.onNodeWithTag("pairing-paste").performClick()
            compose.onNodeWithTag("pairing-link").assertTextContains("bad-link")
            compose.onNodeWithTag("pairing-connect").assertIsEnabled().performClick()
            settled {
                model.pairingState == AppModel.PairingState.Failed("Malformed pairing link.")
            }
            compose.onNodeWithTag("pairing-error").assertTextEquals("Malformed pairing link.")
            compose.onNodeWithTag("pairing-link").assertTextContains("bad-link")

            // Pasting a valid link replaces the scan step with PairingProgress while pairing, and
            // keeps the link if cancelled.
            clipboard.setPrimaryClip(ClipData.newPlainText("link", "link-1"))
            compose.onNodeWithTag("pairing-paste").performClick()
            compose.onNodeWithTag("pairing-link").assertTextContains("link-1")
            compose.onNodeWithTag("pairing-connect").performClick()
            dial.digits.trySend("418207")
            settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "418207" }
            compose.onNodeWithTag("pairing-link").assertDoesNotExist()
            compose.onNodeWithTag("pairing-cancel").performClick()
            settled { model.pairingState == AppModel.PairingState.Idle }
            compose.onNodeWithTag("pairing-link").assertTextContains("link-1")

            // Completing pairing transitions to AddComputerScreen; pairing there clears the field
            // on welcome, including when re-pairing back to the initial computer.
            compose.onNodeWithTag("pairing-connect").performClick()
            dial.digits.trySend("418208")
            settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "418208" }
            dial.answer.complete(Admission(quiet(), welcomed))
            settled { model.pairing == welcomed }
            dial.answer = CompletableDeferred()

            compose.onNodeWithTag("add-computer").assertTextContains("Add computer").performClick()
            compose.onNodeWithTag("pairing-next").performClick()

            // A background Event.Updated (address change on the current pairing) does not wipe an
            // unsubmitted draft in AddComputerScreen.
            compose.onNodeWithTag("pairing-link").performTextInput("draft-during-update")
            val activeSocket = synchronized(opened) { opened.last() }
            val movedAddress = endpoint.copy(addrs = listOf("192.0.2.99:7842"))
            activeSocket.moved?.invoke(movedAddress)
            settled { model.pairing?.iroh?.addrs == listOf("192.0.2.99:7842") }
            compose.onNodeWithTag("pairing-link").assertTextContains("draft-during-update")

            // Pairing with a different computer auto-dismisses AddComputerScreen and clears
            // the field.
            clipboard.setPrimaryClip(ClipData.newPlainText("link", "link-2"))
            compose.onNodeWithTag("pairing-paste").performClick()
            compose.onNodeWithTag("pairing-link").assertTextContains("link-2")
            compose.onNodeWithTag("pairing-connect").performClick()
            dial.digits.trySend("519201")
            settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "519201" }
            dial.answer.complete(Admission(quiet(), secondWelcomed))
            settled { model.pairingFor(secondWelcomed.hostId) == secondWelcomed }
            compose.waitForIdle()
            assertEquals(welcomed.hostId, model.orderingHost)
            compose.runOnIdle { model.chooseOrderingHost(welcomed.hostId) }
            compose.onNodeWithTag("add-computer").assertExists().performClick()
            compose.onNodeWithTag("pairing-next").performClick()
            assertEquals(
                "",
                compose
                    .onNodeWithTag("pairing-link")
                    .fetchSemanticsNode()
                    .config[SemanticsProperties.EditableText]
                    .text,
            )

            // Re-pairing the EXACT SAME computer (secondWelcomed -> secondWelcomed, where
            // DirectPairing is equal so model.pairing does not change) auto-dismisses and clears
            // the consumed link.
            val completionsBefore = model.pairingCompletions
            dial.answer = CompletableDeferred()
            clipboard.setPrimaryClip(ClipData.newPlainText("link", "link-2"))
            compose.onNodeWithTag("pairing-paste").performClick()
            compose.onNodeWithTag("pairing-link").assertTextContains("link-2")
            compose.onNodeWithTag("pairing-connect").performClick()
            dial.digits.trySend("519202")
            settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "519202" }
            dial.answer.complete(Admission(quiet(), secondWelcomed))
            settled { model.pairingCompletions == completionsBefore + 1 }
            compose.waitForIdle()
            assertEquals(secondWelcomed, model.pairingFor(secondWelcomed.hostId))
            assertEquals(welcomed.hostId, model.orderingHost)
            assertEquals(
                welcomed.hostId,
                resolveRootHostId(model.orderingHost, model.store.hosts.value, model.pairings),
            )
            assertEquals(
                welcomed.hostId,
                app.getSharedPreferences("river-pilot", android.content.Context.MODE_PRIVATE)
                    .getString("sidebarOrderingHost", null),
            )
            compose.onNodeWithTag("add-computer").assertExists().performClick()
            compose.onNodeWithTag("pairing-next").performClick()
            assertEquals(
                "",
                compose
                    .onNodeWithTag("pairing-link")
                    .fetchSemanticsNode()
                    .config[SemanticsProperties.EditableText]
                    .text,
            )
        } finally {
            compose.runOnIdle {
                model.cancelPairing()
                synchronized(opened) { opened.toList() }.forEach { it.close() }
            }
        }
    }
}
