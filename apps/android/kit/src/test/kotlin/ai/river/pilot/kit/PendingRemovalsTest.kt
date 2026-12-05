package ai.river.pilot.kit

import java.io.File
import java.nio.file.Files
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import uniffi.river_pilot_mobile_ffi.DaemonAddress
import uniffi.river_pilot_mobile_ffi.DialEvent
import uniffi.river_pilot_mobile_ffi.Lookup as CoreLookup
import uniffi.river_pilot_mobile_ffi.PairingClaim as CoreClaim
import uniffi.river_pilot_mobile_ffi.PhoneException
import uniffi.river_pilot_mobile_ffi.Welcome

/** Marks as the app keeps them, across launches: here, in memory the test keeps. */
class MemoryMarks : RemovalMarks {
    var saved = listOf<DirectPairing>()

    override fun load() = saved

    override fun save(marks: List<DirectPairing>) {
        saved = marks
    }
}

class PendingRemovalsTest {
    private val directory = Files.createTempDirectory("river-pilot removals-").toFile()
    private val ada = "a".repeat(64)
    private val bea = "b".repeat(64)

    private fun pairing(endpointId: String, hostId: String) =
        DirectPairing(
            null,
            RiverPilotAddress.Iroh(endpointId, emptyList(), Lookup.None, listOf("192.0.2.7:7842")),
            hostId,
            "River Pilot $hostId",
            "d-$hostId",
        )

    private val adaPairing = pairing(ada, "h-ada")
    private val beaPairing = pairing(bea, "h-bea")
    private val welcome =
        Welcome(
            "d-h-ada",
            "h-ada",
            "River Pilot h-ada",
            emptyList(),
            CoreLookup.None,
            listOf("192.0.2.7:7842"),
            null,
            null,
        )

    private val client = FakeClient()
    private val device = SoftwareDeviceKey()
    private val wraps = HashMap<String, SoftwareSecretWrap>()
    private val endpoints =
        IrohEndpoints(
            { slot ->
                TransportKeyFile(
                    File(directory, slot),
                    wraps.getOrPut(slot) { SoftwareSecretWrap() },
                ) {
                    ByteArray(32) { 1 }
                }
            },
            { device },
        ) { _, _ ->
            client
        }
    private val marks = MemoryMarks()
    private val removed = mutableListOf<DirectPairing>()

    @AfterTest
    fun clean() {
        directory.deleteRecursively()
    }

    private fun keyOf(endpointId: String) =
        File(directory, "${IrohEndpoints.slot(endpointId)}/${TransportKeyFile.NAME}")

    /**
     * The removals as the app makes them at launch: from the saved marks, dialling through the fake
     * endpoint.
     */
    private fun TestScope.launched(): PendingRemovals {
        val dispatcher = StandardTestDispatcher(testScheduler)
        return PendingRemovals(
            marks,
            backgroundScope,
            unpair = { pairing ->
                try {
                    unpairOnce(
                        pairing,
                        { address -> endpoints.quietRoute(address as RiverPilotAddress.Iroh) },
                        dispatcher,
                    )
                } finally {
                    endpoints.release(pairing.iroh!!.endpointId)
                }
            },
            removed = { pairing ->
                removed += pairing
                endpoints.forget(pairing.iroh!!.endpointId)
            },
        )
    }

    private fun FakeSession.call(): JsonObject =
        RiverPilotJson.parseToJsonElement(sent.single()).jsonObject

    @Test
    fun aRiverPilotForgottenOfflineIsToldOnTheNextLaunchAndOnlyThenItsTransportKeyGoes() = runTest {
        // The pairing's endpoint ran, so it has a transport key.
        endpoints.endpoint(ada).client()
        assertTrue(keyOf(ada).exists())

        // Forget, offline: the try fails, the mark stays, the key stays.
        val first = launched()
        first.mark(adaPairing)
        first.attempt()
        runCurrent()
        assertEquals(1, client.connects.size)
        assertEquals(null, client.connects.single().second, "the phone's key alone")
        assertEquals(listOf(adaPairing), marks.saved)
        assertTrue(removed.isEmpty())
        assertTrue(keyOf(ada).exists())
        // No timer or loop of its own: nothing more until the next event.
        advanceTimeBy(RelayTiming().maxBackoff * 100)
        runCurrent()
        assertEquals(1, client.connects.size)

        // The next launch: a key-only dial, then `unpair`, then the River Pilot closes it as removed.
        val session = FakeSession()
        client.dials.add(
            FakeDial().also {
                it.events.trySend(Result.success(DialEvent.Welcomed(session, welcome)))
            }
        )
        val next = launched()
        next.attempt()
        runCurrent()
        val call = session.call()
        assertEquals("unpair", call.getValue("call").jsonPrimitive.content)
        assertEquals("h-ada", call.getValue("host").jsonPrimitive.content)
        session.closedBy(4001u, "revoked")
        runCurrent()
        assertEquals(emptyList(), marks.saved)
        assertEquals(listOf(adaPairing), removed)
        assertFalse(keyOf(ada).exists(), "its transport key goes with it")
    }

    @Test
    fun aRiverPilotThatAnswersUnpairIsDone() = runTest {
        val session = FakeSession()
        client.dials.add(
            FakeDial().also {
                it.events.trySend(Result.success(DialEvent.Welcomed(session, welcome)))
            }
        )
        val removals = launched()
        removals.mark(adaPairing)
        removals.attempt()
        runCurrent()
        val id = session.call().getValue("id").jsonPrimitive.long
        session.frame("""{"type":"result","host":"h-ada","id":$id,"result":{}}""")
        runCurrent()
        assertEquals(emptyList(), marks.saved)
        assertEquals(listOf(adaPairing), removed)
        assertEquals(1, session.shutdowns, "and the connection ends")
    }

    @Test
    fun aRiverPilotThatAlreadyForgotThePhoneCountsAsDone() = runTest {
        client.dials.add(
            FakeDial().also {
                it.events.trySend(Result.failure(PhoneException.Closed(4001u, "revoked")))
            }
        )
        val removals = launched()
        removals.mark(adaPairing)
        removals.attempt()
        runCurrent()
        assertEquals(emptyList(), marks.saved)
        assertEquals(listOf(adaPairing), removed)
    }

    @Test
    fun anyOtherRefusalKeepsTheMarkForTheNextEvent() = runTest {
        // Phones turned off on the River Pilot.
        client.dials.add(
            FakeDial().also { it.events.trySend(Result.failure(PhoneException.Closed(4004u, ""))) }
        )
        val removals = launched()
        removals.mark(adaPairing)
        removals.attempt()
        runCurrent()
        assertEquals(listOf(adaPairing), marks.saved)
        assertTrue(removed.isEmpty())
    }

    @Test
    fun anEventWhileATryIsUnderWayAddsNothing() = runTest {
        val hanging = FakeDial().also { client.dials.add(it) }
        val removals = launched()
        removals.mark(adaPairing)
        removals.attempt()
        runCurrent()
        removals.attempt()
        removals.attempt()
        runCurrent()
        assertEquals(1, client.connects.size)
        hanging.events.trySend(Result.failure(PhoneException.Unreachable("no path")))
        runCurrent()
        removals.attempt()
        runCurrent()
        assertEquals(2, client.connects.size, "the next event tries again")
    }

    @Test
    fun aNewPairingWithTheSameRiverPilotWinsAndItsTryIsCancelledUnsent() = runTest {
        endpoints.endpoint(ada).client()
        val hanging = FakeDial().also { client.dials.add(it) }
        val removals = launched()
        removals.mark(adaPairing)
        removals.attempt()
        runCurrent()
        // The user pairs that River Pilot again (a new link names it) while the try is waiting.
        val link =
            PairingLink(
                RiverPilotAddress.Iroh(ada, emptyList(), Lookup.Public, emptyList()),
                ByteArray(32).base64Url(),
                "h-ada",
                "River Pilot h-ada",
            )
        removals.drop { it.sameRiverPilotAs(link) }
        runCurrent()
        assertEquals(1, hanging.cancels, "the try's dial ends")
        assertEquals(emptyList(), marks.saved)
        assertTrue(
            removed.isEmpty(),
            "nothing is sent, and the new pairing keeps the transport key",
        )
        assertTrue(keyOf(ada).exists())
        removals.attempt()
        runCurrent()
        assertEquals(1, client.connects.size)
    }

    @Test
    fun aNewPairingWithTheSameRiverPilotDialsOnlyOnceTheOldTryHasEndedSoNoLateUnpairReachesIt() =
        runTest {
            val first = FakeDial().also { client.dials.add(it) }
            val old = FakeSession()
            val removals = launched()
            removals.mark(adaPairing)
            removals.attempt()
            runCurrent()
            // The River Pilot answers the old try just as the user pairs it again.
            first.events.trySend(Result.success(DialEvent.Welcomed(old, welcome)))
            val link =
                PairingLink(
                    RiverPilotAddress.Iroh(ada, emptyList(), Lookup.Public, emptyList()),
                    ByteArray(32).base64Url(),
                    "h-ada",
                    "River Pilot h-ada",
                )
            removals.clear { it.sameRiverPilotAs(link) }
            // The new pairing's first dial goes now: the old try must be over, its connection
            // closed.
            val oldTryOver = old.shutdowns > 0 || first.cancels > 0
            val newDial = FakeDial().also { client.dials.add(it) }
            client.connect(
                DaemonAddress(ada, emptyList(), CoreLookup.Public, emptyList()),
                CoreClaim(link.code, "Pixel 9"),
            )
            runCurrent()
            advanceTimeBy(RelayTiming().maxBackoff * 10)
            runCurrent()
            assertTrue(oldTryOver, "the old try ended before the new pairing dialled")
            assertTrue(
                old.sent.none { "unpair" in it },
                "no unpair reaches the River Pilot after the new pairing",
            )
            assertEquals(0, newDial.cancels)
            assertEquals(emptyList(), marks.saved)
            assertTrue(removed.isEmpty())
        }

    @Test
    fun aNewPairingWithAnotherRiverPilotLeavesTheMarkTryingOnItsOwnEvents() = runTest {
        val removals = launched()
        removals.mark(adaPairing)
        removals.drop { it.sameRiverPilotAs(beaPairing) }
        assertEquals(listOf(adaPairing), marks.saved)
        client.dials.add(
            FakeDial().also {
                it.events.trySend(Result.failure(PhoneException.Closed(4001u, "revoked")))
            }
        )
        removals.attempt()
        runCurrent()
        assertEquals(
            ada,
            client.connects.single().first.endpointId,
            "its own River Pilot, with its own transport key",
        )
        assertEquals(listOf(adaPairing), removed)
    }

    @Test
    fun twoMarkedRiverPilotsAreTriedOneAtATime() = runTest {
        val first = FakeDial().also { client.dials.add(it) }
        val removals = launched()
        removals.mark(adaPairing)
        removals.mark(beaPairing)
        removals.attempt()
        runCurrent()
        assertEquals(listOf(ada), client.connects.map { it.first.endpointId })
        first.events.trySend(Result.failure(PhoneException.Closed(4001u, "revoked")))
        client.dials.add(
            FakeDial().also {
                it.events.trySend(Result.failure(PhoneException.Unreachable("no path")))
            }
        )
        runCurrent()
        assertEquals(listOf(ada, bea), client.connects.map { it.first.endpointId })
        assertEquals(listOf(beaPairing), marks.saved)
        assertEquals(listOf(adaPairing), removed)
    }

    @Test
    fun aPairingItsRiverPilotRemovedTakesItsTransportKeyWithIt() {
        val removed = DirectLink.Event.Removed(adaPairing)
        assertEquals(ada, transportKeyEndedBy(removed, null))
        assertEquals(ada, transportKeyEndedBy(removed, beaPairing), "another River Pilot in use")
        assertEquals(
            null,
            transportKeyEndedBy(removed, adaPairing.copy(hostName = "again")),
            "paired with it again",
        )
        assertEquals(null, transportKeyEndedBy(DirectLink.Event.Paired(adaPairing), null))
        assertEquals(
            null,
            transportKeyEndedBy(
                DirectLink.Event.Removed(
                    adaPairing.copy(
                        iroh = null,
                        pinned = RiverPilotAddress.Pinned("wss://a.example:8722/client", ByteArray(32)),
                    )
                ),
                null,
            ),
            "no transport key on the older path",
        )
    }

    @Test
    fun theSameRiverPilotIsItsIdOrItsEndpoint() {
        assertTrue(adaPairing.sameRiverPilotAs(adaPairing.copy(hostName = "renamed")))
        assertTrue(adaPairing.sameRiverPilotAs(pairing(ada, "h-other")))
        assertTrue(adaPairing.sameRiverPilotAs(pairing("c".repeat(64), "h-ada")))
        assertFalse(adaPairing.sameRiverPilotAs(beaPairing))
        fun pinned(host: String, pin: Byte) =
            DirectPairing(
                RiverPilotAddress.Pinned("wss://a.example:8722/client", ByteArray(32) { pin }),
                null,
                host,
                "A",
                "d",
            )
        assertTrue(pinned("h-1", 1).sameRiverPilotAs(pinned("h-2", 1)), "the same certificate's pin")
        assertFalse(pinned("h-1", 1).sameRiverPilotAs(pinned("h-2", 2)))
        val v1 =
            PairingLink(
                RiverPilotAddress.Pinned("wss://b.example:8722/client", ByteArray(32) { 1 }),
                ByteArray(32).base64Url(),
                "h-9",
                "B",
            )
        assertTrue(pinned("h-1", 1).sameRiverPilotAs(v1))
        assertFalse(pinned("h-1", 2).sameRiverPilotAs(v1))
    }
}
