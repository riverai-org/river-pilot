package ai.river.pilot.kit

import java.io.IOException
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.currentTime
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/**
 * Today's `wss://` path as `DirectLink` sees it: each attempt admits the phone as scripted, or
 * fails.
 */
class FakeWssRoute : DirectRoute {
    val scripts = ArrayDeque<() -> Admission>()
    var attempts = 0

    override val hasConnectDeadline: Boolean
        get() = true

    override suspend fun admit(
        request: RelayRequest,
        claim: PairingClaim?,
        confirm: (digits: String) -> Unit,
    ): Admission {
        attempts += 1
        val next = scripts.removeFirstOrNull() ?: throw IOException("cannot connect")
        return next()
    }
}

/**
 * The move of a pairing made before Iroh: `wss://` keeps working while the phone dials Iroh beside
 * it, and the phone swaps once no call is in flight; a moved pairing goes back to `wss://` only
 * when Iroh cannot get through, and a computer rolled back makes it `wss://`-first again.
 */
class MoveTest {
    private val pin = ByteArray(32) { 7 }
    private val wss = RiverPilotAddress.Pinned("wss://ada-mac.example:8722/client", pin)
    private val iroh =
        RiverPilotAddress.Iroh(
            ENDPOINT,
            listOf("https://relay.example/"),
            Lookup.None,
            listOf("192.0.2.7:7842"),
        )
    private val v1 = DirectPairing(wss, null, "h1", "Ada's Mac", "d1")
    /** Offered Iroh, not moved yet (or rolled back): `wss://` first, the endpoint kept. */
    private val offered = v1.copy(iroh = iroh, irohFirst = false)
    private val moved = v1.copy(iroh = iroh, irohFirst = true)
    /** Another endpoint, which an offer may name but this pairing never takes. */
    private val elsewhere =
        iroh.copy(endpointId = OTHER_ENDPOINT, addrs = listOf("203.0.113.9:7842"))
    /** Every Iroh endpoint the link dialled, in order. */
    private val dialled = mutableListOf<String>()

    /** Every `wss://` address the link dialled, in order. */
    private val wssDialled = mutableListOf<String>()

    /** The same, with the pin each was dialled with. */
    private val pinnedDialled = mutableListOf<RiverPilotAddress.Pinned>()

    /**
     * The `wss://` path a build of this River Pilot from before Iroh would serve after a rollback.
     */
    private val rollbackPath =
        RiverPilotAddress.Pinned("wss://ada-mac.tail0123.ts.net:7842/client", ByteArray(32) { 5 })

    /** Paired over Iroh, with no `wss://` path served now: only the one a rollback would serve. */
    private val irohOnly =
        DirectPairing(null, iroh, "h1", "Ada's Mac", "d1", fallback = rollbackPath)

    /** Every Iroh endpoint the link said the phone has no use for now, in order. */
    private val idle = mutableListOf<String>()
    private val timing = RelayTiming()
    private val wssRoute = FakeWssRoute()
    private val irohRoute = FakeIrohRoute()
    private val events = mutableListOf<DirectLink.Event>()

    private fun wssWelcome(
        offer: IrohOffer,
        socket: ScriptedSocket = ScriptedSocket(),
    ): () -> Admission = {
        Admission(socket, DirectPairing(wss, null, "h1", "Ada's Mac", "d1"), offer)
    }

    /**
     * What Iroh's welcome says: the endpoint's latest details, plus any `wss://` details while
     * River Pilot serves them.
     */
    private fun irohWelcome(
        socket: ScriptedSocket = ScriptedSocket(),
        wssDetails: RiverPilotAddress.Pinned? = wss,
        addrs: List<String> = iroh.addrs,
    ) =
        FakeIrohRoute.Step.Welcome(
            DirectPairing(wssDetails, iroh.copy(addrs = addrs), "h1", "Ada's Mac", "d1"),
            socket.also { it.alive = true },
        )

    private fun linked(saved: DirectPairing, moves: Boolean = true) =
        DirectLink(
            saved,
            { address ->
                when (address) {
                    is RiverPilotAddress.Iroh -> irohRoute.also { dialled += address.endpointId }
                    is RiverPilotAddress.Pinned ->
                        wssRoute.also {
                            wssDialled += address.url
                            pinnedDialled += address
                        }
                }
            },
            moves,
            irohIdle = { idle += it },
            events = { synchronized(events) { events.add(it) } },
        )

    /** What the Iroh endpoints heard of the phone's network, as the app tells them. */
    private var endpointChanges = 0

    /**
     * The phone's network, as the app follows it (`AppModel.networkChanges`): the link hears every
     * change, the endpoints too, and a switch has the client replace what cannot follow the phone.
     */
    private fun TestScope.following(relay: RelayClient, link: DirectLink) =
        NetworkFollower { launch { relay.networkSwitched() } }
            .also {
                it.subscribe { link.networkChanged() }
                it.subscribeEndpoint { endpointChanges += 1 }
                // The network the app started on.
                it.changed(NetworkChange.Available("wifi"), suspended = false)
            }

    /**
     * The phone switches from Wi-Fi to cellular, as Android reports it: the new default network,
     * then its capabilities and its addresses.
     */
    private fun TestScope.switchNetwork(follower: NetworkFollower) {
        follower.changed(NetworkChange.Available("cell"), suspended = false)
        follower.changed(NetworkChange.CapabilitiesChanged("cell", vpn = false), suspended = false)
        follower.changed(NetworkChange.PropertiesChanged("cell"), suspended = false)
        runCurrent()
    }

    private fun TestScope.switchNetwork(relay: RelayClient, link: DirectLink) =
        switchNetwork(following(relay, link))

    private suspend fun TestScope.running(link: DirectLink, body: suspend (RelayClient) -> Unit) {
        val relay =
            RelayClient(
                "wss://river-pilot.invalid/client",
                link,
                StandardTestDispatcher(testScheduler),
                timing,
                now = { testScheduler.currentTime },
                jitter = { 1.0 },
            )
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

    private fun ScriptedSocket.answer(call: String) =
        deliver(FakeHost.result(calls(call).last(), JsonObject(emptyMap())))

    @Test
    fun aPairingMadeBeforeIrohMovesOnceTheCallInFlightSettlesWithNothingFailedOrReplayed() =
        runTest {
            val onWss = ScriptedSocket()
            wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
            val allowed = CompletableDeferred<Unit>()
            val onIroh = ScriptedSocket()
            val newPin =
                RiverPilotAddress.Pinned("wss://ada-mac.example:8722/client", ByteArray(32) { 8 })
            irohRoute.scripts +=
                listOf(
                    FakeIrohRoute.Step.Await(allowed),
                    irohWelcome(onIroh, newPin, listOf("100.64.0.9:7842")),
                )
            running(linked(v1)) { relay ->
                relay.start()
                runCurrent()
                assertEquals(ConnectionState.Open, relay.states().last())
                assertEquals(
                    listOf<PairingClaim?>(null),
                    irohRoute.claims,
                    "beside wss://, with the key alone",
                )

                val inFlight = async { relay.call("h1", "snapshot") }
                runCurrent()
                // Iroh welcomes the phone while a call is in flight: wss:// stays until it settles.
                allowed.complete(Unit)
                runCurrent()
                assertFalse(onWss.closed)
                assertEquals(emptyList(), relay.states())
                assertEquals(
                    listOf<DirectLink.Event>(DirectLink.Event.Updated(offered)),
                    events,
                    "before the move, the offered endpoint is saved, wss:// first",
                )

                onWss.answer("snapshot")
                runCurrent()
                assertIs<JsonObject>(inFlight.await(), "the call in flight settled on wss://")
                assertTrue(onWss.closed, "then wss:// closes")
                assertEquals(
                    listOf(ConnectionState.Connecting, ConnectionState.Open),
                    relay.states(),
                )
                // The v2 pairing: Iroh's latest details, and the wss:// details Iroh's welcome
                // gave.
                assertEquals(
                    listOf<DirectLink.Event>(
                        DirectLink.Event.Updated(offered),
                        DirectLink.Event.Updated(
                            moved.copy(
                                pinned = newPin,
                                iroh = iroh.copy(addrs = listOf("100.64.0.9:7842")),
                            )
                        ),
                    ),
                    events,
                )

                val next = async { runCatching { relay.call("h1", "snapshot") } }
                runCurrent()
                assertEquals(1, onIroh.calls("snapshot").size, "later calls go over Iroh")
                assertEquals(1, onWss.calls("snapshot").size, "and nothing was sent twice")
                next.cancel()
            }
        }

    @Test
    fun theFinalUploadAckSucceedsEvenWhenItImmediatelyTriggersTheSwap() = runTest {
        val onWss = ScriptedSocket()
        onWss.responder = { frame ->
            when (frame.getValue("call").jsonPrimitive.content) {
                "snapshot" -> FakeHost.result(frame, Fixtures.snapshotJson())
                "save_attachment" -> null
                else -> FakeHost.responder()(frame)
            }
        }
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
        val allowed = CompletableDeferred<Unit>()
        val onIroh = ScriptedSocket()
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Await(allowed), irohWelcome(onIroh))
        running(linked(v1)) { relay ->
            val store =
                ThreadStore(
                    relay,
                    backgroundScope,
                    StandardTestDispatcher(testScheduler),
                    prefetchLimit = 0,
                )
            store.start()
            onWss.deliver(FakeHost.hostsFrame)
            runCurrent()
            val file = Attachment("/data/file", "file", "text/plain")
            val saved = async {
                store.saveAttachment(Fixtures.MAC, "file", "text/plain", byteArrayOf(1))
            }
            runCurrent()
            val upload = onWss.calls("save_attachment").single()
            allowed.complete(Unit)
            runCurrent()
            assertFalse(onWss.closed)
            onWss.deliver(FakeHost.result(upload, file.toJson()))
            runCurrent()
            assertTrue(onWss.closed)
            assertEquals(file, saved.await())
            assertTrue(onIroh.calls("save_attachment").isEmpty())
        }
    }

    @Test
    fun aCallMadeWhileThePhoneSwapsWaitsForIrohAndIsNeverTurnedAway() = runTest {
        val onWss = ScriptedSocket().also { it.drainHeld = CompletableDeferred() }
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
        val allowed = CompletableDeferred<Unit>()
        val onIroh = ScriptedSocket()
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Await(allowed), irohWelcome(onIroh))
        running(linked(v1)) { relay ->
            relay.start()
            runCurrent()
            relay.states()
            // Iroh welcomes the phone with no call in flight: wss:// retires at once, and drains.
            allowed.complete(Unit)
            runCurrent()
            assertTrue(onWss.closed, "wss:// is retiring")

            val during = async { relay.call("h1", "snapshot") }
            runCurrent()
            assertTrue(during.isActive, "a call made during the swap waits for it")
            assertTrue(onWss.calls("snapshot").isEmpty(), "and is not sent on the retiring socket")

            onWss.drainHeld?.complete(Unit)
            runCurrent()
            assertEquals(1, onIroh.calls("snapshot").size, "it goes out over Iroh once Iroh opens")
            onIroh.answer("snapshot")
            runCurrent()
            assertIs<JsonObject>(during.await())
            assertEquals(listOf(ConnectionState.Connecting, ConnectionState.Open), relay.states())
        }
    }

    @Test
    fun aCallWaitingOnASwapThatFailsFailsAsAnyDisconnectDoes() = runTest {
        val onWss = ScriptedSocket().also { it.drainHeld = CompletableDeferred() }
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
        irohRoute.scripts += listOf(irohWelcome())
        val link = linked(v1)
        running(link) { relay ->
            relay.start()
            runCurrent()
            assertTrue(onWss.closed, "wss:// is retiring")
            val during = async { runCatching { relay.call("h1", "snapshot") } }
            runCurrent()
            assertTrue(during.isActive)

            // The swap cannot complete: the phone forgot this River Pilot meanwhile.
            link.forget()
            onWss.drainHeld?.complete(Unit)
            runCurrent()
            assertIs<RelayError.NotConnected>(during.await().exceptionOrNull())
        }
    }

    @Test
    fun withNoCallInFlightThePhoneMovesAtOnceAndKeepsItsV1DetailsWhenIrohGivesNone() = runTest {
        val onWss = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
        irohRoute.scripts += listOf(irohWelcome(wssDetails = null))
        running(linked(v1)) { relay ->
            relay.start()
            runCurrent()
            assertTrue(onWss.closed)
            assertEquals(
                listOf<DirectLink.Event>(
                    DirectLink.Event.Updated(offered),
                    DirectLink.Event.Updated(moved),
                ),
                events,
                "the v1 address and pin stay, for a rollback",
            )
        }
    }

    @Test
    fun aSessionThatEndedWhileCallsWereInFlightIsDroppedAndDialledAgainAtOnce() = runTest {
        val onWss = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
        val allowed = CompletableDeferred<Unit>()
        val stale = ScriptedSocket()
        val fresh = ScriptedSocket()
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Await(allowed), irohWelcome(stale))
        irohRoute.scripts += listOf(irohWelcome(fresh))
        running(linked(v1)) { relay ->
            relay.start()
            runCurrent()
            val inFlight = async { relay.call("h1", "snapshot") }
            runCurrent()
            allowed.complete(Unit)
            runCurrent()
            // Unread while the call was in flight, the session was closed by the River Pilot.
            stale.ended = true
            onWss.answer("snapshot")
            runCurrent()
            assertIs<JsonObject>(inFlight.await())
            assertTrue(stale.closed, "the session that ended is dropped")
            assertEquals(
                2,
                irohRoute.claims.size,
                "and Iroh dialled again at once: the phone is idle",
            )
            assertTrue(onWss.closed, "then the phone swaps to the live one")
            assertEquals(
                listOf<DirectLink.Event>(
                    DirectLink.Event.Updated(offered),
                    DirectLink.Event.Updated(moved),
                ),
                events,
                "saved as moved once, with the live session",
            )
            val next = async { runCatching { relay.call("h1", "snapshot") } }
            runCurrent()
            assertEquals(1, fresh.calls("snapshot").size, "later calls go over the live session")
            assertTrue(stale.calls("snapshot").isEmpty())
            next.cancel()
        }
    }

    @Test
    fun aSessionAlreadyEndedWhenReadyWithThePhoneIdleCountsAsIrohFailing() = runTest {
        val onWss = ScriptedSocket()
        val afterSwitch = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), afterSwitch)
        // A River Pilot that closes every session right after its welcome.
        repeat(5) {
            irohRoute.scripts += listOf(irohWelcome(ScriptedSocket().also { it.ended = true }))
        }
        val link = linked(v1)
        running(link) { relay ->
            relay.start()
            runCurrent()
            assertEquals(1, irohRoute.claims.size, "one dial, and no loop")
            assertFalse(onWss.closed, "it stays on wss://")
            assertEquals(
                listOf<DirectLink.Event>(DirectLink.Event.Updated(offered)),
                events,
                "nothing saved",
            )
            advanceTimeBy(timing.maxBackoff * 100)
            runCurrent()
            assertEquals(1, irohRoute.claims.size, "no timer of its own")
            switchNetwork(relay, link)
            assertTrue(onWss.closed, "a switch replaces the wss:// connection")
            assertEquals(2, irohRoute.claims.size, "again at the next network change, once")
            assertFalse(afterSwitch.closed, "on wss:// again")
        }
    }

    @Test
    fun aSessionAlreadyEndedWhenReadyIsNeverHandedOutByALaterReconnect() = runTest {
        val onWss = ScriptedSocket()
        val again = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), again)
        val dead = ScriptedSocket().also { it.ended = true }
        irohRoute.scripts += listOf(irohWelcome(dead))
        val link = linked(v1)
        running(link) { relay ->
            relay.start()
            runCurrent()
            assertEquals(1, irohRoute.claims.size)
            assertFalse(onWss.closed, "it stays on wss://")
            // The wss:// connection drops: the reconnect goes over wss:// again, never onto the
            // session that had ended, and nothing is saved as moved.
            onWss.drop()
            advanceTimeBy(timing.maxBackoff * 2)
            runCurrent()
            assertEquals(2, wssRoute.attempts, "back over wss://")
            assertEquals(1, irohRoute.claims.size, "no dial before the next network change")
            assertTrue(
                events.none { it is DirectLink.Event.Updated && it.pairing.irohFirst },
                "never saved as moved: ${events.toList()}",
            )
            val next = async { runCatching { relay.call("h1", "snapshot") } }
            runCurrent()
            assertEquals(1, again.calls("snapshot").size, "calls go over the new wss:// connection")
            assertTrue(dead.calls("snapshot").isEmpty())
            next.cancel()
        }
    }

    @Test
    fun aSessionAlreadyEndedWhenReadyWithACallInFlightCountsAsIrohFailing() = runTest {
        val onWss = ScriptedSocket()
        val afterSwitch = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), afterSwitch)
        val allowed = CompletableDeferred<Unit>()
        irohRoute.scripts +=
            listOf(
                FakeIrohRoute.Step.Await(allowed),
                irohWelcome(ScriptedSocket().also { it.ended = true }),
            )
        irohRoute.scripts += listOf(irohWelcome())
        val link = linked(v1)
        running(link) { relay ->
            relay.start()
            runCurrent()
            val inFlight = async { relay.call("h1", "snapshot") }
            runCurrent()
            // Ready while the call is in flight, and already ended then.
            allowed.complete(Unit)
            runCurrent()
            onWss.answer("snapshot")
            runCurrent()
            assertIs<JsonObject>(inFlight.await())
            assertEquals(1, irohRoute.claims.size, "a failure: no dial again at the idle moment")
            assertFalse(onWss.closed, "it stays on wss://")
            assertEquals(listOf(ENDPOINT), idle, "and the endpoint waits")
            switchNetwork(relay, link)
            assertTrue(onWss.closed, "a switch replaces the wss:// connection")
            assertEquals(2, irohRoute.claims.size, "again at the next network change, once")
            assertTrue(afterSwitch.closed, "which moves")
        }
    }

    @Test
    fun aDialBesideWssThatFailsLeavesItsEndpointWaiting() = runTest {
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh))
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        running(linked(v1)) { relay ->
            relay.start()
            runCurrent()
            assertEquals(1, irohRoute.claims.size)
            assertEquals(listOf(ENDPOINT), idle)
        }
    }

    @Test
    fun aRollbackLeavesTheEndpointOfAPairingThatNeverMovedWaiting() = runTest {
        wssRoute.scripts += wssWelcome(IrohOffer.None)
        running(linked(offered)) { relay ->
            relay.start()
            runCurrent()
            assertTrue(dialled.isEmpty(), "never moved: wss:// first")
            assertEquals(listOf(ENDPOINT), idle)
        }
    }

    @Test
    fun aMovedPairingThatFallsBackToWssLeavesItsEndpointWaiting() = runTest {
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh))
        running(linked(moved)) { relay ->
            relay.start()
            runCurrent()
            assertEquals(1, wssRoute.attempts, "on wss://")
            assertEquals(listOf(ENDPOINT), idle)
        }
    }

    @Test
    fun aRiverPilotWhoseCallsNeverPauseKeepsThePhoneOnWssUntilTheyDo() = runTest {
        val onWss = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
        val allowed = CompletableDeferred<Unit>()
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Await(allowed), irohWelcome())
        running(linked(v1)) { relay ->
            relay.start()
            runCurrent()
            val first = async { relay.call("h1", "snapshot") }
            runCurrent()
            allowed.complete(Unit)
            runCurrent()
            // Another call goes out before each one settles.
            val second = async { relay.call("h1", "snapshot") }
            runCurrent()
            onWss.deliver(FakeHost.result(onWss.calls("snapshot")[0], JsonObject(emptyMap())))
            runCurrent()
            val third = async { relay.call("h1", "snapshot") }
            runCurrent()
            onWss.deliver(FakeHost.result(onWss.calls("snapshot")[1], JsonObject(emptyMap())))
            runCurrent()
            assertFalse(onWss.closed, "always a call in flight: it stays on wss://")
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Updated(offered)), events)
            first.await()
            second.await()
            // The traffic pauses: it moves.
            onWss.deliver(FakeHost.result(onWss.calls("snapshot")[2], JsonObject(emptyMap())))
            runCurrent()
            third.await()
            assertTrue(onWss.closed)
            assertEquals(
                listOf<DirectLink.Event>(
                    DirectLink.Event.Updated(offered),
                    DirectLink.Event.Updated(moved),
                ),
                events,
            )
        }
    }

    @Test
    fun irohThatCannotGetThroughIsTriedAgainOnlyAtTheNextNetworkChange() = runTest {
        val first = ScriptedSocket()
        val second = ScriptedSocket()
        val third = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), first)
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), second)
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), third)
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        irohRoute.scripts += listOf(irohWelcome())
        val link = linked(v1)
        running(link) { relay ->
            relay.start()
            runCurrent()
            assertEquals(1, irohRoute.claims.size)
            // No timer of its own.
            advanceTimeBy(timing.maxBackoff * 100)
            runCurrent()
            assertEquals(1, irohRoute.claims.size)
            assertFalse(first.closed, "it carries on over wss://")
            // A new wss:// connection is not a new network: Iroh waits.
            first.drop()
            advanceTimeBy(timing.maxBackoff)
            runCurrent()
            assertEquals(2, wssRoute.attempts)
            assertEquals(1, irohRoute.claims.size)
            // The network changes: a fresh wss:// connection, whose welcome dials once more, and
            // that gets through.
            switchNetwork(relay, link)
            assertEquals(3, wssRoute.attempts)
            assertEquals(2, irohRoute.claims.size)
            assertTrue(second.closed)
            assertTrue(third.closed, "moved")
            assertEquals(
                listOf<DirectLink.Event>(
                    DirectLink.Event.Updated(offered),
                    DirectLink.Event.Updated(moved),
                ),
                events,
            )
        }
    }

    @Test
    fun aMovedPairingDialsIrohFirstAndNeedsNoWss() = runTest {
        irohRoute.scripts += listOf(irohWelcome())
        running(linked(moved)) { relay ->
            relay.start()
            runCurrent()
            assertEquals(ConnectionState.Open, relay.states().last())
            assertEquals(0, wssRoute.attempts)
        }
    }

    @Test
    fun aMovedPairingFallsBackToWssOnlyWhenIrohIsUnreachableAndMovesBackAtTheNextNetworkChange() =
        runTest {
            val onWss = ScriptedSocket()
            irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
            wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
            irohRoute.scripts += listOf(irohWelcome())
            val link = linked(moved)
            running(link) { relay ->
                relay.start()
                runCurrent()
                assertEquals(1, wssRoute.attempts, "the pinned wss:// path, as today")
                assertEquals(ConnectionState.Open, relay.states().last())
                assertEquals(
                    1,
                    irohRoute.claims.size,
                    "Iroh just failed: no dial beside it until the network changes",
                )
                // A switch replaces the wss:// connection: Iroh first again, which gets through.
                switchNetwork(relay, link)
                assertEquals(2, irohRoute.claims.size)
                assertEquals(1, wssRoute.attempts)
                assertTrue(onWss.closed, "back on Iroh")
            }
        }

    @Test
    fun aWelcomesFallbackIsKeptUntilAnotherWelcomeNamesOne() {
        val saved = DirectPairing(null, iroh, "h1", "Ada's Mac", "d1")
        val welcomed = saved.copy(fallback = rollbackPath)
        assertEquals(rollbackPath, saved.adopting(welcomed).fallback)
        val another =
            RiverPilotAddress.Pinned("wss://ada-mac.tail0123.ts.net:9000/client", rollbackPath.pin)
        assertEquals(
            another,
            saved.adopting(welcomed).adopting(welcomed.copy(fallback = another)).fallback,
            "a welcome that names one replaces it",
        )
        assertEquals(
            rollbackPath,
            saved.adopting(welcomed).adopting(welcomed.copy(fallback = null)).fallback,
            "one that names none keeps it",
        )
    }

    @Test
    fun anIrohWelcomesFallbackIsSavedWithThePairing() = runTest {
        irohRoute.scripts +=
            listOf(
                FakeIrohRoute.Step.Welcome(
                    DirectPairing(null, iroh, "h1", "Ada's Mac", "d1", fallback = rollbackPath),
                    ScriptedSocket(),
                )
            )
        running(linked(irohOnly.copy(fallback = null))) { relay ->
            relay.start()
            runCurrent()
            assertEquals(
                rollbackPath,
                events.filterIsInstance<DirectLink.Event.Updated>().last().pairing.fallback,
            )
        }
    }

    @Test
    fun theFallbackIsNeverDialledWhileIrohWorks() = runTest {
        val first = ScriptedSocket()
        irohRoute.scripts += listOf(irohWelcome(first, wssDetails = null))
        irohRoute.scripts += listOf(irohWelcome(wssDetails = null))
        running(linked(irohOnly)) { relay ->
            relay.start()
            runCurrent()
            first.drop()
            advanceTimeBy(timing.maxBackoff * 2)
            runCurrent()
            assertEquals(2, irohRoute.claims.size, "back over Iroh")
            assertTrue(wssDialled.isEmpty(), "never the fallback while Iroh works")
        }
    }

    @Test
    fun anIrohPairingReachedOnItsFallbackStaysIrohFirstAndIsBackOnIrohOnceUpdated() = runTest {
        // Rolled back: Iroh cannot reach the River Pilot, and a build from before Iroh serves the
        // fallback, offering no Iroh.
        val onFallback = ScriptedSocket()
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        wssRoute.scripts += {
            Admission(
                onFallback,
                DirectPairing(rollbackPath, null, "h1", "Ada's Mac", "d1"),
                IrohOffer.None,
            )
        }
        // Updated again: Iroh welcomes the phone, and nothing serves the fallback any more.
        irohRoute.scripts += listOf(irohWelcome(wssDetails = null))
        running(linked(irohOnly)) { relay ->
            relay.start()
            runCurrent()
            assertEquals(listOf(rollbackPath.url), wssDialled, "the fallback, once Iroh failed")
            assertEquals(ConnectionState.Open, relay.states().last())
            val saved =
                events.filterIsInstance<DirectLink.Event.Updated>().lastOrNull()?.pairing
                    ?: irohOnly
            assertNull(saved.pinned, "the fallback never becomes the pairing's path")
            assertTrue(saved.irohFirst, "still Iroh-first")
            assertEquals(rollbackPath, saved.fallback)

            onFallback.drop()
            advanceTimeBy(timing.maxBackoff * 2)
            runCurrent()
            assertEquals(2, irohRoute.claims.size, "Iroh first again")
            assertEquals(1, wssDialled.size, "no fallback while Iroh works")
            assertEquals(
                ConnectionState.Open,
                relay.states().last(),
                "back on Iroh, with no user action",
            )
            assertTrue(
                events.filterIsInstance<DirectLink.Event.Updated>().all {
                    it.pairing.irohFirst && it.pairing.pinned == null
                },
                "never wss://-first on the fallback: ${events.toList()}",
            )
        }
    }

    @Test
    fun aPinnedPathServedNowIsDialledBeforeTheFallback() = runTest {
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh))
        running(linked(moved.copy(fallback = rollbackPath))) { relay ->
            relay.start()
            runCurrent()
            assertEquals(listOf(wss.url), wssDialled)
        }
    }

    @Test
    fun aMovedPairingRolledBackOverItsServedPathIsWssFirstThereEvenWhenItIsAlsoItsFallback() =
        runTest {
            // A pairing with a path the River Pilot serves now goes back to it on a rollback,
            // as any rollback does, even where a welcome also named that path as the fallback:
            // only a pairing with no served path is held Iroh-first through one.
            irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
            wssRoute.scripts += wssWelcome(IrohOffer.None)
            running(linked(moved.copy(fallback = wss))) { relay ->
                relay.start()
                runCurrent()
                assertEquals(listOf(wss.url), wssDialled, "the path served now")
                assertEquals(ConnectionState.Open, relay.states().last())
                val saved = events.filterIsInstance<DirectLink.Event.Updated>().last().pairing
                assertEquals(wss, saved.pinned)
                assertFalse(saved.irohFirst, "wss://-first on the path it serves, until Iroh again")
                assertEquals(iroh, saved.iroh, "the endpoint kept")
            }
        }

    /**
     * On Iroh, a welcome names `named`; the session then drops and Iroh cannot reach River Pilot,
     * so the link dials the `wss://` path it holds then.
     */
    private suspend fun TestScope.dialledAfterAWelcomeNames(
        saved: DirectPairing,
        named: DirectPairing,
        onWss: () -> Admission,
    ) {
        val first = ScriptedSocket()
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Welcome(named, first))
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        wssRoute.scripts += onWss
        running(linked(saved)) { relay ->
            relay.start()
            runCurrent()
            first.drop()
            advanceTimeBy(timing.maxBackoff * 2)
            runCurrent()
        }
    }

    @Test
    fun aReplacedFallbackIsDialledWithTheNewPinNeverTheFirst() = runTest {
        val replaced = RiverPilotAddress.Pinned(rollbackPath.url, ByteArray(32) { 6 })
        dialledAfterAWelcomeNames(
            irohOnly,
            DirectPairing(null, iroh, "h1", "Ada's Mac", "d1", fallback = replaced),
        ) {
            Admission(
                ScriptedSocket(),
                DirectPairing(replaced, null, "h1", "Ada's Mac", "d1"),
                IrohOffer.None,
            )
        }
        assertEquals(listOf(replaced), pinnedDialled, "the pin the latest welcome named")
    }

    @Test
    fun aServedPathLearnedLaterIsDialledBeforeTheFallback() = runTest {
        dialledAfterAWelcomeNames(
            irohOnly,
            DirectPairing(wss, iroh, "h1", "Ada's Mac", "d1"),
            wssWelcome(IrohOffer.Offered(iroh)),
        )
        assertEquals(listOf(wss), pinnedDialled, "the path served now, not the fallback")
    }

    @Test
    fun aServedPathWhosePinChangedIsDialledWithTheNewPin() = runTest {
        val rotated = RiverPilotAddress.Pinned(wss.url, ByteArray(32) { 8 })
        dialledAfterAWelcomeNames(
            moved,
            DirectPairing(rotated, iroh, "h1", "Ada's Mac", "d1"),
            wssWelcome(IrohOffer.Offered(iroh)),
        )
        assertEquals(listOf(rotated), pinnedDialled, "the pin the latest welcome named")
    }

    @Test
    fun aRefusalOverIrohNeverReachesTheFallback() = runTest {
        irohRoute.scripts +=
            listOf(FakeIrohRoute.Step.Fail(DirectRefusal(Direct.CLOSE_NOT_PAIRED, "", "revoked")))
        running(linked(irohOnly)) { relay ->
            relay.start()
            runCurrent()
            assertTrue(wssDialled.isEmpty(), "a removed phone is not let in another way")
        }
    }

    @Test
    fun aDialThatFailsAfterTheNetworkChangedMarksNothingAndItsConnectionDialsNoMore() = runTest {
        val first = ScriptedSocket()
        val second = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), first)
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), second)
        val gate = CompletableDeferred<Unit>()
        irohRoute.scripts +=
            listOf(
                FakeIrohRoute.Step.Await(gate),
                FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")),
            )
        irohRoute.scripts += listOf(irohWelcome())
        val link = linked(v1)
        running(link) { relay ->
            relay.start()
            runCurrent()
            val follower = following(relay, link)
            assertEquals(1, irohRoute.claims.size, "a dial beside wss://, in flight")
            // The network's addresses change (no switch: the socket stays) while it runs, and it
            // then fails: it ran on the network before, so it marks nothing.
            follower.changed(NetworkChange.PropertiesChanged("wifi"), suspended = false)
            runCurrent()
            gate.complete(Unit)
            runCurrent()
            assertEquals(1, irohRoute.claims.size, "one dial per connection")
            assertFalse(first.closed, "on wss://")
            // The next connection's welcome dials at once: nothing marked Iroh as failing.
            first.drop()
            advanceTimeBy(timing.maxBackoff * 2)
            runCurrent()
            assertEquals(2, irohRoute.claims.size)
            assertTrue(second.closed, "which moves")
        }
    }

    @Test
    fun oneSwitchGivesAWssOnlyPairingOneFreshSocketAndNoIrohDial() = runTest {
        val before = ScriptedSocket()
        val after = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.None, before)
        wssRoute.scripts += wssWelcome(IrohOffer.None, after)
        val link = linked(v1)
        running(link) { relay ->
            relay.start()
            runCurrent()
            val follower = following(relay, link)
            switchNetwork(follower)
            assertEquals(2, wssRoute.attempts, "one fresh socket")
            assertTrue(before.closed, "the socket from the network before")
            assertFalse(after.closed)
            assertTrue(irohRoute.claims.isEmpty(), "no Iroh dial")
            assertEquals(ConnectionState.Open, relay.states().last())
            // Later, the same network's addresses change: no switch, and the socket stays.
            follower.changed(NetworkChange.PropertiesChanged("cell"), suspended = false)
            runCurrent()
            assertEquals(2, wssRoute.attempts)
            assertFalse(after.closed)
        }
    }

    @Test
    fun oneSwitchGivesAPairingOfferedIrohOneFreshSocketAndExactlyOneIrohDial() = runTest {
        val before = ScriptedSocket()
        val after = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), before)
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), after)
        // Iroh did not get through on the network before; on the new one it does.
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        irohRoute.scripts += listOf(irohWelcome())
        val link = linked(v1)
        running(link) { relay ->
            relay.start()
            runCurrent()
            assertEquals(1, irohRoute.claims.size)
            switchNetwork(relay, link)
            advanceTimeBy(timing.maxBackoff * 2)
            runCurrent()
            assertEquals(2, wssRoute.attempts, "one fresh socket")
            assertEquals(2, irohRoute.claims.size, "exactly one Iroh dial, from its welcome")
            assertTrue(after.closed, "which moves")
            assertEquals(DirectLink.Event.Updated(moved), events.last())
        }
    }

    @Test
    fun oneSwitchLeavesAnIrohSessionAsItIsWithNoSocketAndNoRace() = runTest {
        val session = ScriptedSocket().also { it.follows = true }
        irohRoute.scripts += listOf(irohWelcome(session))
        val link = linked(moved)
        running(link) { relay ->
            relay.start()
            runCurrent()
            assertEquals(ConnectionState.Open, relay.states().last())
            val heardBefore = endpointChanges
            val follower = following(relay, link)
            switchNetwork(follower)
            advanceTimeBy(timing.maxBackoff * 2)
            runCurrent()
            assertTrue(endpointChanges > heardBefore, "the endpoint hears it (network_change)")
            assertEquals(1, irohRoute.claims.size, "no new connection and no race")
            assertEquals(0, wssRoute.attempts)
            assertFalse(session.closed, "the session follows the phone")
            assertEquals(emptyList(), relay.states(), "it never left Open: no reconnect")
        }
    }

    @Test
    fun oneSwitchAfterARollbackGivesOneFreshSocketAndOneMoveDialWhenIrohIsOfferedAgain() = runTest {
        val rolledBack = ScriptedSocket()
        val updatedAgain = ScriptedSocket()
        // Moved before; rolled back now: Iroh reaches nothing, and the wss:// welcome offers
        // none, so the pairing is wss://-first on its served path.
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        wssRoute.scripts += wssWelcome(IrohOffer.None, rolledBack)
        // Updated again by the time the phone switches network.
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), updatedAgain)
        irohRoute.scripts += listOf(irohWelcome())
        val link = linked(moved)
        running(link) { relay ->
            relay.start()
            runCurrent()
            assertFalse(
                events.filterIsInstance<DirectLink.Event.Updated>().last().pairing.irohFirst,
                "wss://-first after the rollback",
            )
            switchNetwork(relay, link)
            advanceTimeBy(timing.maxBackoff * 2)
            runCurrent()
            assertEquals(2, wssRoute.attempts, "one fresh socket")
            assertEquals(2, irohRoute.claims.size, "one move dial, from its welcome")
            assertTrue(updatedAgain.closed, "which moves")
            assertEquals(DirectLink.Event.Updated(moved), events.last())
        }
    }

    @Test
    fun aRefusalOverIrohStandsWithNoFallback() = runTest {
        irohRoute.scripts +=
            listOf(FakeIrohRoute.Step.Fail(DirectRefusal(Direct.CLOSE_NOT_PAIRED, "", "revoked")))
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh))
        running(linked(moved)) { relay ->
            relay.start()
            runCurrent()
            assertEquals(0, wssRoute.attempts, "a removed phone is not let in another way")
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Removed(moved)), events)
        }
    }

    @Test
    fun aRolledBackRiverPilotMakesThePairingWssFirstUntilItOffersIrohAgain() = runTest {
        val rolledBack = ScriptedSocket()
        val updatedAgain = ScriptedSocket()
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        wssRoute.scripts += wssWelcome(IrohOffer.None, rolledBack)
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), updatedAgain)
        irohRoute.scripts += listOf(irohWelcome())
        val link = linked(moved)
        running(link) { relay ->
            relay.start()
            runCurrent()
            assertEquals(
                listOf<DirectLink.Event>(DirectLink.Event.Updated(offered)),
                events,
                "wss://-first again, the endpoint it moved to kept",
            )

            // The next connection goes to wss:// first; the River Pilot, updated again, offers
            // Iroh, with no network change since Iroh failed: that failure was the rollback's.
            rolledBack.drop()
            advanceTimeBy(timing.maxBackoff)
            runCurrent()
            assertEquals(2, wssRoute.attempts)
            assertEquals(2, irohRoute.claims.size, "the offer is tried at once")
            assertTrue(updatedAgain.closed)
            assertEquals(DirectLink.Event.Updated(moved), events.last(), "moved again")
        }
    }

    @Test
    fun anOfferOfAnotherEndpointNeverRepointsAMovedPairing() = runTest {
        // On wss:// for now (Iroh did not get through), and that welcome names another endpoint.
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(elsewhere))
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(elsewhere))
        val link = linked(moved)
        running(link) { relay ->
            relay.start()
            runCurrent()
            assertEquals(ConnectionState.Open, relay.states().last(), "on wss://")
            switchNetwork(relay, link)
            assertEquals(2, wssRoute.attempts, "Iroh first again, then wss://")
            assertEquals(listOf(ENDPOINT, ENDPOINT), dialled, "the other endpoint is never dialled")
            assertTrue(events.isEmpty(), "nor saved")
        }
    }

    @Test
    fun afterARollbackOnlyTheEndpointThePairingMovedToIsTaken() = runTest {
        val rolledBack = ScriptedSocket()
        val other = ScriptedSocket()
        val updatedAgain = ScriptedSocket()
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        wssRoute.scripts += wssWelcome(IrohOffer.None, rolledBack)
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(elsewhere), other)
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), updatedAgain)
        irohRoute.scripts += listOf(irohWelcome())
        running(linked(moved)) { relay ->
            relay.start()
            runCurrent()
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Updated(offered)), events)
            // Rolled back, then another endpoint offered: neither dialled nor saved.
            rolledBack.drop()
            advanceTimeBy(timing.maxBackoff)
            runCurrent()
            assertEquals(2, wssRoute.attempts)
            assertEquals(listOf(ENDPOINT), dialled)
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Updated(offered)), events)
            // The endpoint it moved to, offered again: it moves back there.
            other.drop()
            advanceTimeBy(timing.maxBackoff)
            runCurrent()
            assertEquals(listOf(ENDPOINT, ENDPOINT), dialled)
            assertTrue(updatedAgain.closed)
            assertEquals(DirectLink.Event.Updated(moved), events.last())
        }
    }

    @Test
    fun aPairingNotYetMovedTakesOnlyTheFirstEndpointOffered() = runTest {
        val first = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), first)
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(elsewhere))
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(elsewhere))
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        val link = linked(v1)
        running(link) { relay ->
            relay.start()
            runCurrent()
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Updated(offered)), events)
            first.drop()
            advanceTimeBy(timing.maxBackoff)
            runCurrent()
            switchNetwork(relay, link)
            assertEquals(3, wssRoute.attempts)
            assertEquals(listOf(ENDPOINT), dialled, "the later offer is never dialled")
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Updated(offered)), events)
        }
    }

    @Test
    fun anIrohWelcomeFromAnotherRiverPilotOrDeviceIsDialledAgainOnlyAtTheNextNetworkChange() =
        runTest {
            val first = ScriptedSocket()
            wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), first)
            wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh))
            wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh))
            // Every dial there welcomes the phone as another River Pilot, or as another device.
            repeat(25) {
                irohRoute.scripts +=
                    listOf(
                        FakeIrohRoute.Step.Welcome(
                            DirectPairing(wss, iroh, "h2", "Bob's Mac", "d1"),
                            ScriptedSocket().also { it.alive = true },
                        )
                    )
                irohRoute.scripts +=
                    listOf(
                        FakeIrohRoute.Step.Welcome(
                            DirectPairing(wss, iroh, "h1", "Ada's Mac", "d2"),
                            ScriptedSocket().also { it.alive = true },
                        )
                    )
            }
            val link = linked(v1)
            running(link) { relay ->
                relay.start()
                runCurrent()
                assertEquals(1, irohRoute.claims.size, "one dial, then it waits")
                advanceTimeBy(timing.maxBackoff * 100)
                runCurrent()
                assertEquals(1, irohRoute.claims.size, "no timer of its own")
                // A new wss:// connection on the same network is no new network: it dials nothing.
                first.drop()
                advanceTimeBy(timing.maxBackoff * 2)
                runCurrent()
                assertEquals(2, wssRoute.attempts)
                assertEquals(1, irohRoute.claims.size, "Iroh welcomed another there: it waits")
                switchNetwork(relay, link)
                assertEquals(3, wssRoute.attempts, "a switch replaces the wss:// connection")
                assertEquals(2, irohRoute.claims.size, "one more at the next network change")
                assertEquals(ConnectionState.Open, relay.states().last(), "on wss:// throughout")
                assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Updated(offered)), events)
                assertEquals(listOf(ENDPOINT, ENDPOINT), idle, "its endpoint waits after each")
            }
        }

    @Test
    fun aFreshConnectWhileThePhoneSwapsFailsAWaitingCallAtOnce() = runTest {
        val onWss = ScriptedSocket().also { it.drainHeld = CompletableDeferred() }
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
        irohRoute.scripts += listOf(irohWelcome())
        running(linked(v1)) { relay ->
            relay.start()
            runCurrent()
            assertTrue(onWss.closed, "wss:// is retiring")
            val during = async { runCatching { relay.call("h1", "snapshot") } }
            runCurrent()
            assertTrue(during.isActive)
            // The user pairs elsewhere, cancels or forgets: the swap's wait ends at once.
            relay.reconnectNow(fresh = true)
            runCurrent()
            assertIs<RelayError.NotConnected>(during.await().exceptionOrNull())
            onWss.drainHeld?.complete(Unit)
            runCurrent()
        }
    }

    @Test
    fun aRolledBackRiverPilotOffersNothingSoANetworkChangeDialsNoIroh() = runTest {
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        wssRoute.scripts += wssWelcome(IrohOffer.None)
        wssRoute.scripts += wssWelcome(IrohOffer.None)
        val link = linked(moved)
        running(link) { relay ->
            relay.start()
            runCurrent()
            switchNetwork(relay, link)
            assertEquals(2, wssRoute.attempts, "wss://-first now: a fresh wss:// connection")
            assertEquals(1, irohRoute.claims.size)
            assertEquals(ConnectionState.Open, relay.states().last(), "on wss://")
        }
    }

    @Test
    fun aPendingRemovalUsesWssWhenIrohCannotReachTheRiverPilotAndNeverMoves() = runTest {
        // Moved: Iroh first, then wss://.
        val answering =
            ScriptedSocket().also { socket ->
                socket.responder = { call -> FakeHost.result(call, JsonObject(emptyMap())) }
            }
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Fail(RelayError.NoPath("no path")))
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), answering)
        val routes = { address: RiverPilotAddress ->
            when (address) {
                is RiverPilotAddress.Iroh -> irohRoute
                is RiverPilotAddress.Pinned -> wssRoute
            }
        }
        assertTrue(unpairOnce(moved, routes, StandardTestDispatcher(testScheduler), timing))
        assertEquals(1, answering.calls("unpair").size)

        // Never moved, and offered Iroh: it tells the River Pilot over wss:// and dials
        // nothing beside it.
        val again =
            ScriptedSocket().also { socket ->
                socket.responder = { call -> FakeHost.result(call, JsonObject(emptyMap())) }
            }
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), again)
        assertTrue(unpairOnce(v1, routes, StandardTestDispatcher(testScheduler), timing))
        runCurrent()
        assertEquals(1, irohRoute.claims.size)
    }

    @Test
    fun aKeyOnlyIrohDialWelcomingAnotherRiverPilotOrDeviceIsClosedAndFallsBackWithoutLooping() =
        runTest {
            // Moved pairing with wss:// kept: an Iroh welcome from another River Pilot closes that
            // session,
            // marks Iroh idle, falls back to wss://, and does not loop-dial Iroh until a network
            // change.
            val wrongHost = ScriptedSocket().also { it.alive = true }
            val wrongDevice = ScriptedSocket().also { it.alive = true }
            val onWss = ScriptedSocket()
            val afterSwitch = ScriptedSocket()
            irohRoute.scripts +=
                listOf(
                    FakeIrohRoute.Step.Welcome(
                        DirectPairing(null, iroh, "h2", "Bob's Mac", "d1"),
                        wrongHost,
                    )
                )
            wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
            irohRoute.scripts +=
                listOf(
                    FakeIrohRoute.Step.Welcome(
                        DirectPairing(null, iroh, "h1", "Ada's Mac", "d2"),
                        wrongDevice,
                    )
                )
            wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), afterSwitch)
            val link = linked(moved)
            running(link) { relay ->
                relay.start()
                runCurrent()
                assertTrue(wrongHost.closed, "the mismatched Iroh session is closed")
                assertEquals(1, wssRoute.attempts, "fell back to wss://")
                assertEquals(ConnectionState.Open, relay.states().last(), "open on wss://")
                assertEquals(listOf(ENDPOINT), idle, "the endpoint waits")
                assertTrue(events.isEmpty(), "nothing saved for the wrong River Pilot")
                advanceTimeBy(timing.maxBackoff * 100)
                runCurrent()
                assertEquals(1, irohRoute.claims.size, "no loop before the next network change")

                // On the next network switch, a wrong device id is rejected the same way.
                switchNetwork(relay, link)
                assertTrue(wrongDevice.closed, "the mismatched device session is closed")
                assertEquals(2, wssRoute.attempts)
                assertEquals(2, irohRoute.claims.size)
                assertEquals(listOf(ENDPOINT, ENDPOINT), idle)
                assertTrue(events.isEmpty())
                advanceTimeBy(timing.maxBackoff * 100)
                runCurrent()
                assertEquals(2, irohRoute.claims.size, "still no loop")
            }

            // Iroh-only pairing (no wss:// fallback): a mismatched welcome closes the session, goes
            // offline, and waits on backoff rather than looping.
            val irohOnly = DirectPairing(null, iroh, "h1", "Ada's Mac", "d1")
            val intruder = ScriptedSocket().also { it.alive = true }
            val before = irohRoute.claims.size
            irohRoute.scripts +=
                listOf(
                    FakeIrohRoute.Step.Welcome(
                        DirectPairing(null, iroh, "h2", "Bob's Mac", "d1"),
                        intruder,
                    )
                )
            running(linked(irohOnly)) { relay ->
                relay.start()
                runCurrent()
                assertTrue(intruder.closed, "the mismatched session is closed")
                assertEquals(before + 1, irohRoute.claims.size)
                assertTrue(
                    relay.states().last() is ConnectionState.Offline,
                    "never open on a mismatch",
                )
                // Still inside the first backoff: nothing redials in a tight loop.
                advanceTimeBy(timing.firstBackoff / 2)
                runCurrent()
                assertEquals(before + 1, irohRoute.claims.size)
            }
        }

    @Test
    fun aPendingRemovalRejectsAMismatchedWelcomeAndNeverSendsUnpairThere() = runTest {
        val routes = { address: RiverPilotAddress ->
            when (address) {
                is RiverPilotAddress.Iroh -> irohRoute
                is RiverPilotAddress.Pinned -> wssRoute
            }
        }
        val irohOnly = DirectPairing(null, iroh, "h1", "Ada's Mac", "d1")

        // Wrong hostId over Iroh: closed, no `unpair` sent, returns false.
        val wrongHost =
            ScriptedSocket().also { socket ->
                socket.alive = true
                socket.responder = { call -> FakeHost.result(call, JsonObject(emptyMap())) }
            }
        irohRoute.scripts +=
            listOf(
                FakeIrohRoute.Step.Welcome(
                    DirectPairing(null, iroh, "h2", "Bob's Mac", "d1"),
                    wrongHost,
                )
            )
        assertFalse(unpairOnce(irohOnly, routes, StandardTestDispatcher(testScheduler), timing))
        assertTrue(wrongHost.closed)
        assertTrue(wrongHost.calls("unpair").isEmpty(), "never sends unpair to another River Pilot")

        // Wrong device id over Iroh: closed, no `unpair` sent, returns false.
        val wrongDevice =
            ScriptedSocket().also { socket ->
                socket.alive = true
                socket.responder = { call -> FakeHost.result(call, JsonObject(emptyMap())) }
            }
        irohRoute.scripts +=
            listOf(
                FakeIrohRoute.Step.Welcome(
                    DirectPairing(null, iroh, "h1", "Ada's Mac", "d2"),
                    wrongDevice,
                )
            )
        assertFalse(unpairOnce(irohOnly, routes, StandardTestDispatcher(testScheduler), timing))
        assertTrue(wrongDevice.closed)
        assertTrue(wrongDevice.calls("unpair").isEmpty(), "never sends unpair as another device")

        // Moved pairing with wss:// kept: mismatched Iroh is closed and falls back to the right
        // River Pilot over wss://.
        val intruderIroh =
            ScriptedSocket().also { socket ->
                socket.alive = true
                socket.responder = { call -> FakeHost.result(call, JsonObject(emptyMap())) }
            }
        val rightWss =
            ScriptedSocket().also { socket ->
                socket.responder = { call -> FakeHost.result(call, JsonObject(emptyMap())) }
            }
        irohRoute.scripts +=
            listOf(
                FakeIrohRoute.Step.Welcome(
                    DirectPairing(null, iroh, "h2", "Bob's Mac", "d1"),
                    intruderIroh,
                )
            )
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), rightWss)
        assertTrue(unpairOnce(moved, routes, StandardTestDispatcher(testScheduler), timing))
        assertTrue(intruderIroh.closed)
        assertTrue(intruderIroh.calls("unpair").isEmpty())
        assertEquals(1, rightWss.calls("unpair").size)
    }

    @Test
    fun anEndedMoveHandoffIsNeverHandedOutWhenWssDropsDuringACall() = runTest {
        val onWss = ScriptedSocket()
        val freshWss = ScriptedSocket()
        wssRoute.scripts += wssWelcome(IrohOffer.Offered(iroh), onWss)
        wssRoute.scripts += wssWelcome(IrohOffer.None, freshWss)
        val ready = CompletableDeferred<Unit>()
        val waiting = ScriptedSocket().also { it.alive = true }
        irohRoute.scripts += listOf(FakeIrohRoute.Step.Await(ready), irohWelcome(waiting))
        running(linked(v1)) { relay ->
            relay.start()
            runCurrent()
            // A call is in flight on wss:// when the move's Iroh session becomes ready and alive.
            val inFlight = async { runCatching { relay.call("h1", "snapshot") } }
            runCurrent()
            ready.complete(Unit)
            runCurrent()
            assertFalse(onWss.closed, "wss:// waits for the call in flight")

            // While the call is still in flight, the waiting Iroh session ends AND wss:// drops,
            // so retire() clears swapping without running moveAlive().
            waiting.ended = true
            onWss.drop()
            runCurrent()
            assertIs<RelayError.ConnectionLost>(inFlight.await().exceptionOrNull())

            // Reconnect via DirectLink.open(): the already-ended handoff is closed, never handed
            // out, and never saved as moved; a fresh wss:// connection opens instead.
            advanceTimeBy(timing.firstBackoff * 2)
            runCurrent()
            assertTrue(waiting.closed, "the ended handoff is closed")
            assertEquals(2, wssRoute.attempts, "a fresh wss:// open proceeds")
            assertTrue(
                events.none { it is DirectLink.Event.Updated && it.pairing.irohFirst },
                "never saved as moved: ${events.toList()}",
            )
            val next = async { runCatching { relay.call("h1", "snapshot") } }
            runCurrent()
            assertEquals(1, freshWss.calls("snapshot").size, "calls go on the fresh connection")
            assertTrue(waiting.calls("snapshot").isEmpty(), "never on the ended handoff")
            next.cancel()
        }
    }

    @Test
    fun theWssWelcomeOffersIrohOrNot() {
        fun welcome(iroh: JsonObject?) =
            DaemonFrame.parse(
                buildJsonObject {
                        put("type", "welcome")
                        put("device", "d1")
                        put(
                            "host",
                            buildJsonObject {
                                put("id", "h1")
                                put("name", "Ada's Mac")
                                put("protocol", 1)
                                put("version", "dev")
                            },
                        )
                        iroh?.let { put("iroh", it) }
                    }
                    .toString()
            ) as DaemonFrame.Welcome
        val read =
            welcome(
                RiverPilotJson.parseToJsonElement(
                        """{"endpoint":"$ENDPOINT","relays":["https://relay.example/"],"lookup":"none","addrs":["192.0.2.7:7842"]}"""
                    )
                    .let { it as JsonObject }
            )
        assertEquals(IrohOffer.Offered(iroh), read.iroh)
        assertEquals(
            IrohOffer.None,
            welcome(null).iroh,
            "a River Pilot before Iroh, or rolled back",
        )
        assertEquals(
            IrohOffer.Unreadable,
            welcome(buildJsonObject { put("relays", "no endpoint") }).iroh,
        )
        // Only an address the native core would dial is taken: an endpoint id that reads, https
        // relays, a lookup that is public, none or an https URL, and ip:port addresses.
        fun offer(field: String) =
            welcome(RiverPilotJson.parseToJsonElement(field) as JsonObject).iroh
        val good =
            """"relays":["https://relay.example/"],"lookup":"none","addrs":["192.0.2.7:7842"]"""
        for (bad in
            listOf(
                """{"endpoint":"${"e".repeat(63)}",$good}""",
                """{"endpoint":"nonsense",$good}""",
                """{"endpoint":"$ENDPOINT","relays":["http://relay.example/"],"lookup":"none","addrs":[]}""",
                """{"endpoint":"$ENDPOINT","relays":[],"lookup":"auto","addrs":[]}""",
                """{"endpoint":"$ENDPOINT","relays":[],"lookup":"http://dns.example/","addrs":[]}""",
                """{"endpoint":"$ENDPOINT","relays":[],"lookup":"none","addrs":["nowhere"]}""",
            )) {
            assertEquals(IrohOffer.Unreadable, offer(bad), bad)
        }
        assertEquals(
            IrohOffer.Offered(iroh.copy(lookup = Lookup.Custom("https://dns.example/pkarr"))),
            offer(
                """{"endpoint":"$ENDPOINT","relays":["https://relay.example/"],"lookup":"https://dns.example/pkarr","addrs":["192.0.2.7:7842"]}"""
            ),
        )

        // An offer this app cannot read changes nothing; none at all makes a moved pairing
        // wss://-first, keeping the endpoint it moved to.
        assertEquals(moved, moved.offered(IrohOffer.Unreadable))
        assertEquals(offered, moved.offered(IrohOffer.None))
        // The first offer names the endpoint; later offers of it bring its latest relays, lookup
        // and addresses; an offer of another endpoint never re-points the pairing, moved or not.
        assertEquals(offered, v1.offered(IrohOffer.Offered(iroh)))
        val newer =
            iroh.copy(relays = listOf("https://other.example/"), addrs = listOf("192.0.2.8:7842"))
        assertEquals(moved.copy(iroh = newer), moved.offered(IrohOffer.Offered(newer)))
        assertEquals(offered.copy(iroh = newer), offered.offered(IrohOffer.Offered(newer)))
        assertEquals(moved, moved.offered(IrohOffer.Offered(elsewhere)))
        assertEquals(offered, offered.offered(IrohOffer.Offered(elsewhere)))
        assertEquals(offered, moved.offered(IrohOffer.None).offered(IrohOffer.Offered(elsewhere)))
        val only = DirectPairing(null, iroh, "h1", "Ada's Mac", "d1")
        assertEquals(only, only.offered(IrohOffer.None), "never without an address")
    }

    private companion object {
        /** Real endpoint ids (Ed25519 public keys), as the native core checks them. */
        const val ENDPOINT = "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c"
        const val OTHER_ENDPOINT =
            "8139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b394"
    }
}
