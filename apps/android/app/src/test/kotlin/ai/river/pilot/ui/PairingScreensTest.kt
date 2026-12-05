package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.PairingPreferences
import ai.river.pilot.kit.Admission
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.Direct
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DirectRefusal
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.WebSocketConnection
import ai.river.pilot.kit.base64Url
import android.app.Application
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.channels.Channel
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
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
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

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

    private fun model(dial: FakeDial) =
        AppModel(
            app,
            routes = { address ->
                if (address is RiverPilotAddress.Iroh) dial else error("only Iroh here")
            },
        )

    private fun settled(check: () -> Boolean) =
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            check()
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
        compose.onNodeWithText("Confirm on Ada's Mac. It should show").assertExists()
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
            AppModel(
                app,
                routes = { address ->
                    if (address is RiverPilotAddress.Iroh) dial else error("only Iroh here")
                },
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

    @Test
    fun aPhonePairedWithAnotherComputerShowsTheDigitsInTheProgressDialog() {
        val saved =
            DirectPairing(null, endpoint.copy(endpointId = "c".repeat(64)), "h0", "Old Mac", "d0")
        PairingPreferences(app).save(saved)
        val dial = FakeDial()
        // The computer paired before answers on a connection that carries nothing.
        val model =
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
                            ) = Admission(Quiet(), saved)
                        }
                    } else {
                        dial
                    }
                },
            )
        assertTrue(model.connects)
        compose.setContent { RiverPilotTheme { PairingProgressDialog(model) } }
        compose.runOnIdle { model.pair(link) }
        dial.digits.trySend("905113")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "905113" }
        compose.onNodeWithText("Pairing with Ada's Mac").assertExists()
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
            AppModel(
                app,
                routes = { address ->
                    if (address is RiverPilotAddress.Iroh) dial else error("only Iroh here")
                },
                parseLink = { text ->
                    parsed[text] ?: throw ai.river.pilot.kit.PairingLinkProblem("bad link")
                },
            )
        compose.setContent {
            RiverPilotTheme { model.offeredLink?.let { offered -> OfferedLinkDialog(model, offered) } }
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
            AppModel(
                app,
                routes = { address ->
                    if (address is RiverPilotAddress.Iroh) dial else error("only Iroh here")
                },
                parseLink = { text -> parsed.getValue(text) },
            )
        compose.setContent {
            RiverPilotTheme { model.offeredLink?.let { offered -> OfferedLinkDialog(model, offered) } }
        }

        compose.runOnIdle { model.offer("spoofed") }
        settled { model.offeredLink == spoofedLink }
        compose.onNodeWithText("Pair with AdacaM Mac?").assertExists()
        compose
            .onNodeWithText(
                "This phone will connect to AdacaM Mac (endpoint ${endpoint.endpointId.take(12)}…) and send it what you type. Pair only with a code you just made in River Pilot’s Settings → Phones on your own computer."
            )
            .assertExists()
        compose.onNodeWithTag("offered-pair").performClick()
        settled { model.pairingState == AppModel.PairingState.Pairing("AdacaM Mac") }

        compose.runOnIdle { model.offer("invisible") }
        settled { model.offeredLink == invisibleNameLink }
        compose.onNodeWithText("Pair with this River Pilot?").assertExists()
        compose
            .onNodeWithText(
                "This phone will connect to this River Pilot (endpoint ${endpoint.endpointId.take(12)}…) and send it what you type. Pair only with a code you just made in River Pilot’s Settings → Phones on your own computer."
            )
            .assertExists()
    }
}
