package ai.river.pilot.kit

import java.io.IOException
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put

/**
 * The Iroh side of `river-pilot-mobile-ffi`'s dial as `DirectLink` sees it: each attempt follows the next
 * script, showing digits, waiting for the test to answer for the computer, and then being welcomed,
 * refused or dropped.
 */
class FakeIrohRoute : DirectRoute {
    sealed interface Step {
        data class Digits(val digits: String) : Step

        /** Waits for the computer: the test completes it. */
        data class Await(val answer: CompletableDeferred<Unit> = CompletableDeferred()) : Step

        data class Welcome(
            val pairing: DirectPairing,
            val socket: ScriptedSocket = ScriptedSocket(),
        ) : Step

        data class Fail(val error: Exception) : Step
    }

    val scripts = ArrayDeque<List<Step>>()
    val claims = ArrayList<PairingClaim?>()
    var cancelled = 0

    override val hasConnectDeadline: Boolean
        get() = false

    override suspend fun admit(
        request: RelayRequest,
        claim: PairingClaim?,
        confirm: (digits: String) -> Unit,
    ): Admission {
        claims.add(claim)
        val script =
            scripts.removeFirstOrNull()
                ?: throw IOException("Unreachable: no route to the endpoint")
        try {
            for (step in script) {
                when (step) {
                    is Step.Digits -> confirm(step.digits)
                    is Step.Await -> step.answer.await()
                    is Step.Welcome -> return Admission(step.socket, step.pairing)
                    is Step.Fail -> throw step.error
                }
            }
        } catch (cancel: CancellationException) {
            cancelled += 1
            throw cancel
        }
        error("a script ends with a welcome or a failure")
    }
}

class DirectRoutesTest {
    private val iroh =
        RiverPilotAddress.Iroh(
            "a".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.7:7842"),
        )
    private val welcomed =
        DirectPairing(
            null,
            iroh.copy(relays = listOf("https://euc1-1.relay.example/")),
            "h1",
            "Ada's Mac",
            "d1",
        )
    private val link = PairingLink(iroh, ByteArray(32) { 7 }.base64Url(), "h1", "Ada's Mac")
    private val timing = RelayTiming()

    private fun TestScope.client(link: DirectLink) =
        RelayClient(
            "wss://river-pilot.invalid/client",
            link,
            StandardTestDispatcher(testScheduler),
            timing,
            now = { testScheduler.currentTime },
            jitter = { 1.0 },
        )

    /**
     * Runs `body` with a client on `link`, closed however the test ends, so its pinger never
     * outlives it.
     */
    private suspend fun TestScope.running(link: DirectLink, body: suspend (RelayClient) -> Unit) {
        val relay = client(link)
        try {
            body(relay)
        } finally {
            relay.close()
        }
    }

    private fun RelayClient.states(): List<ConnectionState> =
        generateSequence { updates.tryReceive().getOrNull() }
            .filterIsInstance<RelayUpdate.State>()
            .map { it.state }
            .toList()

    private fun linked(
        route: DirectRoute,
        saved: DirectPairing? = null,
        pinned: (RiverPilotAddress.Pinned) -> DirectRoute = { error("no pinned route in this test") },
    ): Pair<DirectLink, MutableList<DirectLink.Event>> {
        val events = mutableListOf<DirectLink.Event>()
        val link =
            DirectLink(
                saved,
                { address ->
                    when (address) {
                        is RiverPilotAddress.Iroh -> route
                        is RiverPilotAddress.Pinned -> pinned(address)
                    }
                },
                events = { synchronized(events) { events.add(it) } },
            )
        return link to events
    }

    @Test
    fun anIrohPairingWaitsForAllowWithNoDeadlineAndThenPairs() = runTest {
        val route = FakeIrohRoute()
        val allow = FakeIrohRoute.Step.Await()
        route.scripts.add(
            listOf(FakeIrohRoute.Step.Digits("418207"), allow, FakeIrohRoute.Step.Welcome(welcomed))
        )
        val (direct, events) = linked(route)
        running(direct) { relay ->
            direct.pair(link, "Pixel 9")
            relay.start()
            runCurrent()
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Confirm("418207")), events)

            // The user walks to the computer: ten minutes, and no deadline of the app's own ends
            // it.
            advanceTimeBy(10 * 60_000)
            runCurrent()
            assertEquals(1, route.claims.size)
            assertTrue(relay.states().none { it is ConnectionState.Offline })

            allow.answer.complete(Unit)
            runCurrent()
            assertEquals(DirectLink.Event.Paired(welcomed), events.last())
            assertEquals(ConnectionState.Open, relay.states().last())
            assertFalse(direct.pairing)
            assertEquals(
                welcomed,
                direct.snapshot().settled,
                "the relays its welcome named, not the link's hints",
            )
            assertEquals("Pixel 9", route.claims.single()?.name)
        }
    }

    @Test
    fun aDropWhileWaitingForAllowReattachesWithTheSameCodeAndNewDigits() = runTest {
        val route = FakeIrohRoute()
        route.scripts.add(
            listOf(
                FakeIrohRoute.Step.Digits("111111"),
                FakeIrohRoute.Step.Fail(IOException("Unreachable: connection lost")),
            )
        )
        route.scripts.add(
            listOf(FakeIrohRoute.Step.Digits("222222"), FakeIrohRoute.Step.Welcome(welcomed))
        )
        val (direct, events) = linked(route)
        running(direct) { relay ->
            direct.pair(link, "Pixel 9")
            relay.start()
            runCurrent()
            assertEquals(
                listOf<DirectLink.Event>(
                    DirectLink.Event.Confirm("111111"),
                    DirectLink.Event.Confirm(null),
                ),
                events,
                "the first connection's digits are gone with it",
            )
            assertTrue(
                direct.pairing,
                "a drop is not a refusal: the code waits for the next attempt",
            )

            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(
                listOf(DirectLink.Event.Confirm("222222"), DirectLink.Event.Paired(welcomed)),
                events.drop(2),
            )
            assertEquals(2, route.claims.size)
            assertEquals(route.claims[0], route.claims[1], "the same code and name, reattaching")
        }
    }

    @Test
    fun eachRefusalAtAllowSaysWhatHappenedAndPairsNothing() = runTest {
        val cases =
            listOf(
                DirectRefusal(Direct.CLOSE_DENIED, "", "denied") to "Refused on Ada's Mac.",
                DirectRefusal(Direct.CLOSE_DENIED, "", "leaked") to
                    "Someone else used this code. Make a new one in River Pilot’s Settings → Phones.",
                DirectRefusal(Direct.CLOSE_CODE_REFUSED, "", "expired") to
                    "This code expired. Make a new one in River Pilot’s Settings → Phones.",
                DirectRefusal(Direct.CLOSE_CODE_REFUSED, "", "used") to
                    "This code was already used. Make a new one in River Pilot’s Settings → Phones.",
                DirectRefusal(Direct.CLOSE_OFF, "", null) to "Phones were turned off on this River Pilot.",
            )
        for ((refusal, said) in cases) {
            val route = FakeIrohRoute()
            route.scripts.add(
                listOf(FakeIrohRoute.Step.Digits("418207"), FakeIrohRoute.Step.Fail(refusal))
            )
            val (direct, events) = linked(route)
            direct.pair(link, "Pixel 9")
            val thrown =
                runCatching {
                        direct.open(
                            RelayRequest("wss://river-pilot.invalid/client", timing.connectTimeout)
                        )
                    }
                    .exceptionOrNull()
            assertEquals(refusal, thrown, said)
            assertEquals(
                listOf(
                    DirectLink.Event.Confirm("418207"),
                    DirectLink.Event.PairingFailed(said, restored = false),
                ),
                events,
                "a refusal, not a drop: no Confirm(null), and the attempt ends",
            )
            assertFalse(direct.pairing)
            assertNull(direct.snapshot().settled)
        }
    }

    @Test
    fun aCancelWhileWaitingForAllowEndsTheDialAndPairsNothing() = runTest {
        val saved =
            DirectPairing(
                "wss://old.example:8722/client",
                ByteArray(32) { 9 },
                "old",
                "Old Mac",
                "d0",
            )
        val route = FakeIrohRoute()
        route.scripts.add(
            listOf(
                FakeIrohRoute.Step.Digits("418207"),
                FakeIrohRoute.Step.Await(),
                FakeIrohRoute.Step.Welcome(welcomed),
            )
        )
        val oldSocket = ScriptedSocket()
        val (direct, events) =
            linked(route, saved) { address ->
                object : DirectRoute {
                    override val hasConnectDeadline = true

                    override suspend fun admit(
                        request: RelayRequest,
                        claim: PairingClaim?,
                        confirm: (digits: String) -> Unit,
                    ) = Admission(oldSocket, DirectPairing(address, null, "old", "Old Mac", "d0"))
                }
            }
        running(direct) { relay ->
            direct.pair(link, "Pixel 9")
            relay.start()
            runCurrent()
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Confirm("418207")), events)

            direct.cancelPairing()
            relay.reconnectNow(fresh = true)
            runCurrent()
            assertEquals(
                1,
                route.cancelled,
                "the dial was cancelled, so the computer's prompt ends",
            )
            assertTrue(events.none { it is DirectLink.Event.Paired })
            assertEquals(saved, direct.snapshot().settled, "back to the River Pilot paired before")
            assertEquals(
                ConnectionState.Open,
                relay.states().last(),
                "on the old River Pilot's connection",
            )
        }
    }

    @Test
    fun digitsFromAnAttemptThatIsNoLongerUnderWayAreNotShown() = runTest {
        val route = FakeIrohRoute()
        val late = CompletableDeferred<Unit>()
        route.scripts.add(
            listOf(
                FakeIrohRoute.Step.Await(late),
                FakeIrohRoute.Step.Digits("418207"),
                FakeIrohRoute.Step.Await(),
            )
        )
        val (direct, events) = linked(route)
        running(direct) { relay ->
            direct.pair(link, "Pixel 9")
            relay.start()
            runCurrent()
            // The user started over with another link before this connection asked for Allow.
            direct.pair(link.copy(code = ByteArray(32) { 8 }.base64Url()), "Pixel 9")
            late.complete(Unit)
            runCurrent()
            assertTrue(
                events.none { it is DirectLink.Event.Confirm },
                "the replaced attempt's digits never show",
            )

            // And a Confirm applied after the link changed is dropped by the projection.
            val emitted = direct.epoch
            direct.cancelPairing()
            val outcome =
                PairingProjection.apply(
                    DirectLink.Event.Confirm("418207"),
                    emitted,
                    direct.snapshot(),
                )
            assertFalse(outcome.confirms)
        }
    }

    @Test
    fun aPinnedRouteKeepsTheConnectDeadline() = runTest {
        val saved =
            DirectPairing(
                "wss://ada-mac.example:8722/client",
                ByteArray(32) { 9 },
                "h1",
                "Ada's Mac",
                "d1",
            )
        val stalled = ScriptedOpener(ScriptedSocket()).also { it.stall = true }
        val events = mutableListOf<DirectLink.Event>()
        val direct = DirectLink(saved, { SoftwareDeviceKey() }, { stalled }, { events.add(it) })
        running(direct) { relay ->
            relay.start()
            runCurrent()
            advanceTimeBy(timing.connectTimeout)
            runCurrent()
            assertEquals(
                listOf<ConnectionState>(
                    ConnectionState.Offline("Connecting to River Pilot timed out after 15 seconds")
                ),
                relay.states(),
            )
            assertEquals("wss://ada-mac.example:8722/client", stalled.requests.single().url)
        }
    }

    @Test
    fun anIrohSessionThatTheRiverPilotClosesAsRevokedForgetsThePairing() = runTest {
        val route = FakeIrohRoute()
        val session = ScriptedSocket().also { it.alive = true }
        route.scripts.add(listOf(FakeIrohRoute.Step.Welcome(welcomed, session)))
        val (direct, events) = linked(route, welcomed)
        running(direct) { relay ->
            relay.start()
            runCurrent()
            assertEquals(ConnectionState.Open, relay.states().last())
            assertEquals(
                listOf<PairingClaim?>(null),
                route.claims,
                "a paired phone dials with its key alone",
            )

            session.end(DirectRefusal(Direct.CLOSE_NOT_PAIRED, "", "reset"))
            runCurrent()
            assertEquals(
                listOf<DirectLink.Event>(DirectLink.Event.Removed(welcomed, keyReset = true)),
                events,
            )
            assertNull(direct.snapshot().settled)
            val notice =
                PairingProjection.apply(events.single(), direct.epoch, direct.snapshot()).notice
            assertEquals("Ada's Mac reset its connection key. Pair again to reconnect.", notice)
            advanceTimeBy(timing.maxBackoff * 3)
            runCurrent()
            assertEquals(1, route.claims.size, "a removed phone does not knock again by itself")
        }
    }

    @Test
    fun aPairingSavesTheFallbackARollbackWouldServeAndAnOlderSaveHasNone() {
        val iroh =
            RiverPilotAddress.Iroh("a".repeat(64), emptyList(), Lookup.None, listOf("192.0.2.7:7842"))
        val fallback =
            RiverPilotAddress.Pinned("wss://ada-mac.tail0123.ts.net:7842/client", ByteArray(32) { 5 })
        val pairing = DirectPairing(null, iroh, "h1", "Ada's Mac", "d1", fallback = fallback)
        assertEquals(pairing, DirectPairing.from(pairing.json))
        val older = JsonObject(pairing.json - "fallback")
        assertEquals(
            pairing.copy(fallback = null),
            DirectPairing.from(older),
            "saved before the fallback",
        )
        // One that does not read is dropped, never the pairing: it is only ever a last resort.
        for (unreadable in
            listOf(
                buildJsonObject {
                    put("url", "http://ada-mac.example/client")
                    put("pin", ByteArray(32).base64Url())
                },
                buildJsonObject {
                    put("url", fallback.url)
                    put("pin", ByteArray(31).base64Url())
                },
                // Neither a string: an object or an array where one is read.
                buildJsonObject {
                    put("url", buildJsonObject { put("wss", fallback.url) })
                    put("pin", fallback.pin.base64Url())
                },
                buildJsonObject {
                    put("url", fallback.url)
                    put("pin", JsonArray(listOf(JsonPrimitive(fallback.pin.base64Url()))))
                },
            )) {
            val saved = JsonObject(pairing.json + ("fallback" to unreadable))
            assertEquals(pairing.copy(fallback = null), DirectPairing.from(saved), "$unreadable")
        }
    }

    @Test
    fun aPairingSavesItsIrohEndpointBesideThePinnedAddressAnOlderAppReads() {
        val pinnedOnly =
            DirectPairing(
                "wss://ada-mac.example:8722/client",
                ByteArray(32) { 9 },
                "h1",
                "Ada's Mac",
                "d1",
            )
        // Exactly what this app wrote before Iroh, key for key and in order.
        assertEquals(
            """{"url":"wss://ada-mac.example:8722/client","pin":"${ByteArray(32) { 9 }.base64Url()}","hostId":"h1","hostName":"Ada's Mac","device":"d1"}""",
            pinnedOnly.json.toString(),
        )
        assertEquals(pinnedOnly, DirectPairing.from(pinnedOnly.json))

        val both =
            pinnedOnly.copy(
                iroh = iroh.copy(lookup = Lookup.Custom("https://dns.example/pkarr")),
                irohFirst = true,
            )
        val saved = both.json
        assertEquals(both, DirectPairing.from(saved))
        assertEquals<RiverPilotAddress?>(
            both.iroh,
            both.address,
            "Iroh is dialled first once the pairing moved there",
        )
        assertEquals<Set<String>>(
            setOf("url", "pin", "iroh", "irohFirst", "hostId", "hostName", "device"),
            saved.keys,
            "url and pin stay where an older app reads them",
        )
        // Offered but not moved yet, or rolled back: wss:// first, the endpoint kept.
        val notYet = both.copy(irohFirst = false)
        assertEquals(notYet, DirectPairing.from(notYet.json))
        assertEquals<RiverPilotAddress?>(notYet.pinned, notYet.address)
        // Saved before `irohFirst` was: a pairing with an endpoint had moved there.
        val earlier = JsonObject(saved - "irohFirst")
        assertEquals(both, DirectPairing.from(earlier))

        val irohOnly = welcomed
        assertEquals(irohOnly, DirectPairing.from(irohOnly.json))
        assertFalse("url" in irohOnly.json.keys)

        // Unreadable: neither address, a pin of another length, or an Iroh part that is not one.
        val noAddress =
            RiverPilotJson.parseToJsonElement("""{"hostId":"h1","hostName":"Ada's Mac","device":"d1"}""")
                .jsonObject
        assertNull(DirectPairing.from(noAddress))
        val shortPin =
            RiverPilotJson.parseToJsonElement(
                    pinnedOnly.json.toString().replace(ByteArray(32) { 9 }.base64Url(), "AAAA")
                )
                .jsonObject
        assertNull(DirectPairing.from(shortPin))
        val badIroh =
            RiverPilotJson.parseToJsonElement(
                    """{"iroh":{"relays":[]},"hostId":"h1","hostName":"Ada's Mac","device":"d1"}"""
                )
                .jsonObject
        assertNull(DirectPairing.from(badIroh))
    }

    @Test
    fun aLoggedLinkOrConfirmLeavesTheCodeAndDigitsOut() {
        assertFalse(link.toString().contains(link.code))
        assertFalse(DirectLink.Event.Confirm("418207").toString().contains("418207"))
    }

    @Test
    fun displayPairingNameStripsControlAndBidiCharactersAndPreservesPrintableText() {
        val spoofed =
            "Ada\u202EcaM\u202C\u202D\u2066\u2067\u2068\u2069\u200E\u200F\u0000\u0007\n\r\t\u001B\u007F\u0085\u2028\u2029\uDB40\uDC01 Mac"
        assertEquals("AdacaM Mac", displayPairingName(spoofed))
        assertEquals("AdacaM Mac", link.copy(name = spoofed).displayName("this River Pilot"))
        assertEquals(
            "\uD83D\uDEA2 Desk",
            link.copy(name = " \uD83D\uDEA2 Desk\u202E ").displayName("this River Pilot"),
            "supplementary emoji stay intact while bidi controls go",
        )
        assertEquals(
            "this River Pilot",
            link.copy(name = "\u202E\u202D\u0000\n\t ").displayName("this River Pilot"),
            "only control/bidi/whitespace falls back to the generic label",
        )
    }
}
