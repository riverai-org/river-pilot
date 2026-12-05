package ai.river.pilot.kit

import java.io.File
import java.io.IOException
import java.lang.reflect.Modifier
import java.nio.file.Files
import java.security.InvalidKeyException
import java.security.SignatureException
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.currentTime
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import uniffi.river_pilot_mobile_ffi.DaemonAddress
import uniffi.river_pilot_mobile_ffi.DeviceSigner
import uniffi.river_pilot_mobile_ffi.Diagnostics
import uniffi.river_pilot_mobile_ffi.Dial
import uniffi.river_pilot_mobile_ffi.DialEvent
import uniffi.river_pilot_mobile_ffi.Lookup as CoreLookup
import uniffi.river_pilot_mobile_ffi.NoHandle
import uniffi.river_pilot_mobile_ffi.PairingClaim as CoreClaim
import uniffi.river_pilot_mobile_ffi.PathInfo
import uniffi.river_pilot_mobile_ffi.PathKind
import uniffi.river_pilot_mobile_ffi.PhoneClientInterface
import uniffi.river_pilot_mobile_ffi.PhoneException
import uniffi.river_pilot_mobile_ffi.Race
import uniffi.river_pilot_mobile_ffi.RaceOutcome
import uniffi.river_pilot_mobile_ffi.Session
import uniffi.river_pilot_mobile_ffi.SessionEvent
import uniffi.river_pilot_mobile_ffi.SignerException
import uniffi.river_pilot_mobile_ffi.Welcome
import uniffi.river_pilot_mobile_ffi.WssAddress

/** A dial the test drives: each event it is given, then whatever ends it. */
class FakeDial : Dial(NoHandle) {
    val events = Channel<Result<DialEvent>>(Channel.UNLIMITED)
    var cancels = 0
    var closes = 0

    override suspend fun next(): DialEvent = events.receive().getOrThrow()

    override fun cancel() {
        cancels += 1
        events.close(PhoneException.Cancelled())
    }

    override fun close() {
        closes += 1
    }
}

/** A session the test drives: what it receives, what it sent, its pings and its path. */
class FakeSession(var path: PathInfo = PathInfo(PathKind.DIRECT, "192.0.2.7:7842")) :
    Session(NoHandle) {
    val incoming = Channel<Result<SessionEvent>>(Channel.UNLIMITED)
    val sent = mutableListOf<String>()
    var pings = 0
    var shutdowns = 0
    var closes = 0

    override suspend fun recv(): SessionEvent = incoming.receive().getOrThrow()

    override suspend fun send(text: String) {
        if (shutdowns > 0) throw PhoneException.Closed(1000u, "")
        sent += text
    }

    override suspend fun ping() {
        pings += 1
    }

    override fun path(): PathInfo = path

    /** Whether the River Pilot closed it: as the core says, never blocking. */
    var closedNow = false

    override fun isClosed(): Boolean = closedNow

    override fun shutdown() {
        shutdowns += 1
        incoming.close(PhoneException.Closed(1000u, ""))
    }

    override fun close() {
        closes += 1
    }

    fun frame(text: String) = incoming.trySend(Result.success(SessionEvent.Frame(text)))

    /** The River Pilot closed it, as the core reports a close. */
    fun closedBy(code: UShort, reason: String) = incoming.close(PhoneException.Closed(code, reason))
}

class FakeRace : Race(NoHandle) {
    val outcome = CompletableDeferred<RaceOutcome>()
    var cancels = 0
    var closes = 0

    override suspend fun outcome(): RaceOutcome = outcome.await()

    override fun cancel() {
        cancels += 1
        outcome.completeExceptionally(PhoneException.Cancelled())
    }

    override fun close() {
        closes += 1
    }
}

/** The endpoint: the dials and races the test queued, in order, and what was asked of it. */
class FakeClient : PhoneClientInterface {
    val dials = ArrayDeque<FakeDial>()
    val races = ArrayDeque<FakeRace>()
    val connects = mutableListOf<Pair<DaemonAddress, CoreClaim?>>()
    val resumes = mutableListOf<Pair<Session, DaemonAddress>>()
    var networkChanges = 0
    var shutdowns = 0

    override fun transportId() = "t".repeat(64)

    override fun connect(daemon: DaemonAddress, claim: CoreClaim?): Dial {
        connects += daemon to claim
        return dials.removeFirstOrNull()
            ?: FakeDial().also { it.events.close(PhoneException.Unreachable("no path")) }
    }

    override fun resume(session: Session, daemon: DaemonAddress): Race {
        resumes += session to daemon
        return races.removeFirst()
    }

    override fun networkChange() {
        networkChanges += 1
    }

    override fun diagnostics() = Diagnostics(transportId(), "https://euc1-1.relay.example/", null)

    override fun shutdown() {
        shutdowns += 1
    }

    override suspend fun closed() = Unit
}

class IrohTest {
    private val directory = Files.createTempDirectory("river-pilot iroh-").toFile()
    private val endpointId = "e".repeat(64)
    private val hints =
        RiverPilotAddress.Iroh(
            endpointId,
            listOf("https://hint.example/"),
            Lookup.Public,
            listOf("192.0.2.7:7842"),
        )
    private val link = PairingLink(hints, ByteArray(32) { 5 }.base64Url(), "h1", "Ada's Mac")
    private val pin = ByteArray(32) { 9 }
    private val welcome =
        Welcome(
            device = "d1",
            hostId = "h1",
            hostName = "Ada's Mac",
            relays = listOf("https://euc1-1.relay.example/"),
            lookup = CoreLookup.None,
            addrs = listOf("100.101.102.103:7842"),
            wss = WssAddress("wss://ada-mac.example:8722/client", pin),
            fallback = null,
        )
    private val paired =
        DirectPairing(
            RiverPilotAddress.Pinned("wss://ada-mac.example:8722/client", pin),
            RiverPilotAddress.Iroh(
                endpointId,
                listOf("https://euc1-1.relay.example/"),
                Lookup.None,
                listOf("100.101.102.103:7842"),
            ),
            "h1",
            "Ada's Mac",
            "d1",
        )
    private val timing = RelayTiming()
    private val client = FakeClient()
    private val device = SoftwareDeviceKey()
    private var started = 0
    /** Each pairing's sealing key, as the Keystore keeps one per alias. */
    private val wraps = HashMap<String, SoftwareSecretWrap>()
    private val keys = { slot: String ->
        TransportKeyFile(File(directory, slot), wraps.getOrPut(slot) { SoftwareSecretWrap() }) {
            ByteArray(32) { 1 }
        }
    }
    private val endpoint =
        IrohEndpoints(keys, { device }) { secret, _ ->
            started += 1
            assertEquals(32, secret.size)
            client
        }

    @AfterTest
    fun clean() {
        directory.deleteRecursively()
    }

    private fun linked(
        saved: DirectPairing? = null
    ): Pair<DirectLink, MutableList<DirectLink.Event>> {
        val events = mutableListOf<DirectLink.Event>()
        val link =
            DirectLink(
                saved,
                { address ->
                    when (address) {
                        is RiverPilotAddress.Iroh -> endpoint.route(address)
                        is RiverPilotAddress.Pinned -> error("no wss:// in this test")
                    }
                },
                events = { synchronized(events) { events.add(it) } },
            )
        return link to events
    }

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

    private fun RelayClient.frames(): List<RelayUpdate> =
        generateSequence { updates.tryReceive().getOrNull() }.toList()

    @Test
    fun aPairingOverIrohShowsTheDigitsAndSavesWhatTheWelcomeSaysNotTheLinksHints() = runTest {
        val dial = FakeDial().also { client.dials.add(it) }
        val session = FakeSession()
        val (direct, events) = linked()
        running(direct) { relay ->
            direct.pair(link, "Pixel 9")
            relay.start()
            runCurrent()
            assertEquals(
                DaemonAddress(
                    endpointId,
                    listOf("https://hint.example/"),
                    CoreLookup.Public,
                    listOf("192.0.2.7:7842"),
                ),
                client.connects.single().first,
            )
            assertEquals(CoreClaim(link.code, "Pixel 9"), client.connects.single().second)
            dial.events.trySend(Result.success(DialEvent.AwaitingApproval("418207")))
            runCurrent()
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Confirm("418207")), events)

            dial.events.trySend(Result.success(DialEvent.Welcomed(session, welcome)))
            runCurrent()
            assertEquals(
                DirectLink.Event.Paired(paired),
                events.last(),
                "the welcome's relays, lookup and addresses, and its wss:// details",
            )
            assertEquals(ConnectionState.Open, relay.states().last())
            assertEquals(0, dial.cancels, "a welcomed dial has handed its session on")
            assertEquals(1, dial.closes, "and its handle is dropped")
            assertEquals(IrohPath(IrohPath.Kind.Direct, "192.0.2.7:7842"), endpoint.path.value)
            assertEquals(1, started)
            // On wss:// meanwhile (a fallback): no Iroh path shows, until Iroh carries it again.
            endpoint.leftIroh()
            assertEquals(null, endpoint.path.value)

            // Frames both ways, and no timed pings: QUIC keeps the session alive.
            session.frame(FakeHost.hostsFrame.toString())
            runCurrent()
            assertTrue(relay.frames().any { it is RelayUpdate.Hosts })
            advanceTimeBy(timing.pingEvery * 5)
            runCurrent()
            assertEquals(0, session.pings)
            val call = async { runCatching { relay.call("h1", "snapshot") } }
            runCurrent()
            assertEquals(
                "snapshot",
                RiverPilotJson.parseToJsonElement(session.sent.single()).jsonObjectValue("call"),
            )
            call.cancel()
        }
    }

    @Test
    fun eachFailureOfTheCoreMeansWhatItSays() {
        fun meaning(failure: PhoneException) = failure.meaning()
        for ((code, token) in
            listOf(
                4001 to "revoked",
                4001 to "not paired",
                4001 to "reset",
                4002 to "expired",
                4002 to "used",
                4005 to "denied",
                4005 to "leaked",
                4006 to "restarting",
                1013 to "",
            )) {
            val refusal =
                assertIs<DirectRefusal>(meaning(PhoneException.Closed(code.toUShort(), token)))
            assertEquals(code, refusal.code)
            assertEquals(token.ifEmpty { null }, refusal.token)
        }
        assertTrue(
            (meaning(PhoneException.Closed(4001u, "revoked")) as DirectRefusal).stopsRetrying
        )
        assertTrue(
            (meaning(PhoneException.Closed(4006u, "restarting")) as DirectRefusal).redialsAtOnce
        )
        assertEquals(
            "Can’t reach River Pilot: no relay answered.",
            assertIs<RelayError.NoPath>(meaning(PhoneException.Unreachable("no relay answered")))
                .message,
        )
        // A version mismatch or an address the core cannot use stops retrying until the user acts.
        for (stuck in
            listOf(
                PhoneException.Protocol("unknown ALPN"),
                PhoneException.InvalidInput("not an endpoint id"),
            )) {
            val refusal = assertIs<DirectRefusal>(meaning(stuck))
            assertEquals(Direct.INCOMPATIBLE, refusal.code)
            assertTrue(refusal.stopsRetrying)
        }
        // Retried on the backoff.
        assertIs<IOException>(meaning(PhoneException.Cancelled()))
        assertIs<IOException>(meaning(PhoneException.Signer("KeyStoreException")))
    }

    @Test
    fun comingBackToTheAppWhileWaitingForAllowKeepsTheAttempt() = runTest {
        val dial = FakeDial().also { client.dials.add(it) }
        val (direct, events) = linked()
        running(direct) { relay ->
            direct.pair(link, "Pixel 9")
            relay.start()
            runCurrent()
            dial.events.trySend(Result.success(DialEvent.AwaitingApproval("418207")))
            runCurrent()
            // The user goes to the computer to click Allow, locks the phone, and comes back: the
            // app asks for a fresh connection, and the network changes.
            relay.reconnectNow(fresh = true)
            runCurrent()
            relay.reconnectNow()
            runCurrent()
            assertEquals(0, dial.cancels, "the attempt stays on the computer")
            assertEquals(1, client.connects.size, "with no second dial")
            dial.events.trySend(Result.success(DialEvent.Welcomed(FakeSession(), welcome)))
            runCurrent()
            assertEquals(DirectLink.Event.Paired(paired), events.last())
        }
    }

    @Test
    fun aNewPairingInItsPlaceEndsTheAttemptWaitingForAllow() = runTest {
        val first = FakeDial().also { client.dials.add(it) }
        val second = FakeDial().also { client.dials.add(it) }
        val (direct, _) = linked()
        running(direct) { relay ->
            direct.pair(link, "Pixel 9")
            relay.start()
            runCurrent()
            first.events.trySend(Result.success(DialEvent.AwaitingApproval("418207")))
            runCurrent()
            direct.pair(
                PairingLink(hints, ByteArray(32) { 6 }.base64Url(), "h1", "Ada's Mac"),
                "Pixel 9",
            )
            relay.reconnectNow(fresh = true)
            runCurrent()
            assertEquals(1, first.cancels, "the old attempt ends on the computer")
            assertEquals(2, client.connects.size)
            assertEquals(0, second.cancels)
        }
    }

    @Test
    fun aCancelledPairingEndsTheDialInTheCore() = runTest {
        val dial = FakeDial().also { client.dials.add(it) }
        val (direct, events) = linked()
        running(direct) { relay ->
            direct.pair(link, "Pixel 9")
            relay.start()
            runCurrent()
            dial.events.trySend(Result.success(DialEvent.AwaitingApproval("418207")))
            runCurrent()
            direct.cancelPairing()
            relay.reconnectNow(fresh = true)
            runCurrent()
            assertEquals(1, dial.cancels, "the computer's prompt ends with the dial")
            assertEquals(1, dial.closes)
            assertTrue(events.none { it is DirectLink.Event.Paired })
        }
    }

    @Test
    fun aDropWhileWaitingForAllowDialsAgainWithTheSameClaim() = runTest {
        val first = FakeDial().also { client.dials.add(it) }
        val second = FakeDial().also { client.dials.add(it) }
        val (direct, events) = linked()
        running(direct) { relay ->
            direct.pair(link, "Pixel 9")
            relay.start()
            runCurrent()
            first.events.trySend(Result.success(DialEvent.AwaitingApproval("111111")))
            first.events.trySend(Result.failure(PhoneException.Unreachable("connection lost")))
            runCurrent()
            assertEquals(
                listOf<DirectLink.Event>(
                    DirectLink.Event.Confirm("111111"),
                    DirectLink.Event.Confirm(null),
                ),
                events,
            )
            assertEquals(
                listOf(ConnectionState.Offline("Can’t reach River Pilot: connection lost.")),
                relay.states().filterIsInstance<ConnectionState.Offline>(),
            )
            assertEquals(
                0,
                first.cancels,
                "a drop keeps the attempt on the computer, for this dial to reattach",
            )
            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(2, client.connects.size)
            assertEquals(
                client.connects[0].second,
                client.connects[1].second,
                "the same code and name",
            )
            second.events.trySend(Result.success(DialEvent.AwaitingApproval("222222")))
            second.events.trySend(Result.success(DialEvent.Welcomed(FakeSession(), welcome)))
            runCurrent()
            assertEquals(
                listOf(DirectLink.Event.Confirm("222222"), DirectLink.Event.Paired(paired)),
                events.drop(2),
            )
        }
    }

    @Test
    fun aSessionTheRiverPilotClosesAsRevokedForgetsThePairing() = runTest {
        val session = FakeSession()
        client.dials.add(
            FakeDial().also {
                it.events.trySend(Result.success(DialEvent.Welcomed(session, welcome)))
            }
        )
        val (direct, events) = linked(paired)
        running(direct) { relay ->
            relay.start()
            runCurrent()
            assertEquals(
                listOf<CoreClaim?>(null),
                client.connects.map { it.second },
                "a paired phone dials with its key alone",
            )
            session.closedBy(4001u, "revoked")
            runCurrent()
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Removed(paired)), events)
            advanceTimeBy(timing.maxBackoff * 3)
            runCurrent()
            assertEquals(1, client.connects.size, "and does not knock again by itself")
        }
    }

    @Test
    fun aDialRefusedAsNotPairedForgetsThePairingAsARevokeDoes() = runTest {
        // A revoked phone that was offline: the computer keeps no record of it, so its next dial
        // is refused as not paired.
        client.dials.add(
            FakeDial().also {
                it.events.trySend(Result.failure(PhoneException.Closed(4001u, "not paired")))
            }
        )
        val (direct, events) = linked(paired)
        running(direct) { relay ->
            relay.start()
            runCurrent()
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Removed(paired)), events)
            assertEquals(
                "This phone isn’t paired with this River Pilot. Pair it again.",
                assertIs<ConnectionState.Offline>(relay.states().last()).reason,
            )
            advanceTimeBy(timing.maxBackoff * 3)
            runCurrent()
            assertEquals(1, client.connects.size, "and does not knock again by itself")
        }
    }

    /** A dial the River Pilot at once welcomes on `session`, as `welcome` says. */
    private fun welcomedOn(session: FakeSession, welcome: Welcome = this.welcome) =
        FakeDial().also { it.events.trySend(Result.success(DialEvent.Welcomed(session, welcome))) }

    @Test
    fun pairingAnotherRiverPilotCancellingAndForgettingWhileOnIrohEachChangeTheConnection() = runTest {
        val first = FakeSession()
        client.dials.add(welcomedOn(first))
        // Were a fresh connect to race, it would keep the session it raced.
        repeat(3) { client.races.add(FakeRace().also { it.outcome.complete(RaceOutcome.Kept) }) }
        val (direct, _) = linked(paired)
        val other = "b".repeat(64)
        running(direct) { relay ->
            relay.start()
            runCurrent()
            assertEquals(ConnectionState.Open, relay.states().last())

            // The user pairs another River Pilot, as the app does: the session to the one paired
            // before ends, and the new one is dialled with its code.
            val pairing = FakeDial().also { client.dials.add(it) }
            direct.pair(
                PairingLink(
                    hints.copy(endpointId = other),
                    ByteArray(32) { 6 }.base64Url(),
                    "h2",
                    "Bob's Mac",
                ),
                "Pixel",
            )
            relay.reconnectNow(fresh = true)
            runCurrent()
            assertTrue(client.resumes.isEmpty(), "no race to keep the other River Pilot's session")
            assertEquals(1, first.closes, "its session ends")
            assertEquals(other, client.connects.last().first.endpointId)
            assertTrue(client.connects.last().second != null, "with the code")

            // Cancel: the new River Pilot's dial ends (4007), and the one paired before is dialled again.
            val again = FakeSession()
            client.dials.add(welcomedOn(again))
            direct.cancelPairing()
            relay.reconnectNow(fresh = true)
            runCurrent()
            assertEquals(1, pairing.cancels)
            assertEquals(endpointId, client.connects.last().first.endpointId)
            assertNull(client.connects.last().second)
            assertEquals(ConnectionState.Open, relay.states().last())

            // Forget: its session ends, and nothing is dialled.
            direct.forget()
            relay.reconnectNow(fresh = true)
            runCurrent()
            assertTrue(client.resumes.isEmpty())
            assertEquals(1, again.closes, "its session ends")
            assertEquals(3, client.connects.size)
            assertIs<ConnectionState.Offline>(relay.states().last())
        }
    }

    @Test
    fun anIrohWelcomesWssDetailsAreTakenOnlyWhenTheyAreAPinnedWssAddress() = runTest {
        for (wss in
            listOf(
                WssAddress("http://ada-mac.example:8722/client", pin),
                WssAddress("wss://ada-mac.example:8722/client", ByteArray(31)),
            )) {
            val route = IrohRoute(hints, { client }) {}
            client.dials.add(welcomedOn(FakeSession(), welcome.copy(wss = wss)))
            val admission = route.admit(RelayRequest("wss://river-pilot.invalid/client", 1_000), null) {}
            assertNull(admission.pairing.pinned, "$wss")
            admission.connection.close()
        }
        client.dials.add(welcomedOn(FakeSession()))
        val admission =
            IrohRoute(hints, { client }) {}
                .admit(RelayRequest("wss://river-pilot.invalid/client", 1_000), null) {}
        assertEquals(RiverPilotAddress.Pinned(welcome.wss!!.url, pin), admission.pairing.pinned)
        admission.connection.close()
    }

    @Test
    fun anIrohWelcomesFallbackIsTakenOnlyAsAPinnedWssAddressApartFromTheOneServedNow() = runTest {
        val rollback = WssAddress("wss://ada-mac.tail0123.ts.net:7842/client", ByteArray(32) { 5 })
        for (fallback in
            listOf(
                WssAddress("http://ada-mac.tail0123.ts.net:7842/client", pin),
                WssAddress("wss://ada-mac.tail0123.ts.net:7842/client", ByteArray(31)),
            )) {
            client.dials.add(welcomedOn(FakeSession(), welcome.copy(fallback = fallback)))
            val admission =
                IrohRoute(hints, { client }) {}
                    .admit(RelayRequest("wss://river-pilot.invalid/client", 1_000), null) {}
            assertNull(admission.pairing.fallback, "$fallback")
            admission.connection.close()
        }
        client.dials.add(welcomedOn(FakeSession(), welcome.copy(wss = null, fallback = rollback)))
        val admission =
            IrohRoute(hints, { client }) {}
                .admit(RelayRequest("wss://river-pilot.invalid/client", 1_000), null) {}
        assertEquals(RiverPilotAddress.Pinned(rollback.url, rollback.pin), admission.pairing.fallback)
        assertNull(admission.pairing.pinned, "served only after a rollback, not now")
        admission.connection.close()
    }

    @Test
    fun aRaceWhoseOutcomeNoOneWaitsForAnyMoreIsCancelled() = runTest {
        val session = FakeSession()
        val race = FakeRace().also { client.races.add(it) }
        val connection =
            IrohConnection(session, paired.iroh!!, { client }, {}) { error("not welcomed") }
        val racing = async { connection.race() }
        runCurrent()
        assertEquals(1, client.resumes.size)
        racing.cancel()
        runCurrent()
        assertEquals(1, race.cancels, "the race ends in the core")
        assertEquals(1, race.closes)
    }

    @Test
    fun anIrohConnectionFollowsThePhoneToAnotherNetwork() {
        val connection =
            IrohConnection(FakeSession(), paired.iroh!!, { client }, {}) { error("not welcomed") }
        assertTrue(connection.followsNetworkChanges, "a switch of network leaves it as it is")
    }

    @Test
    fun anIrohConnectionHasEndedOnceItsSessionIsClosed() = runTest {
        val session = FakeSession()
        val connection =
            IrohConnection(session, paired.iroh!!, { client }, {}) { error("not welcomed") }
        assertFalse(connection.ended)
        session.closedNow = true
        assertTrue(connection.ended, "the swap asks the session itself")
    }

    @Test
    fun aPairingWaitingForAllowHearsNetworkChanges() = runTest {
        val dial = FakeDial().also { client.dials.add(it) }
        val waiting = async {
            endpoint.route(hints).admit(
                RelayRequest("wss://river-pilot.invalid/client", 1_000),
                PairingClaim(link.code, "Pixel"),
            ) {}
        }
        dial.events.trySend(Result.success(DialEvent.AwaitingApproval("418207")))
        runCurrent()
        endpoint.networkChange()
        assertEquals(1, client.networkChanges, "the pairing's endpoint hears it")
        waiting.cancel()
        runCurrent()
    }

    @Test
    fun aWelcomedSessionThatCannotBeWrappedIsShutDown() = runTest {
        val session = FakeSession()
        val replacing = FakeSession()
        val race = FakeRace().also { client.races.add(it) }
        val connection =
            IrohConnection(session, paired.iroh!!, { client }, {}) {
                error("a welcome it cannot read")
            }
        race.outcome.complete(RaceOutcome.Replaced(replacing, welcome))
        assertFailsWith<IllegalStateException> { connection.race() }
        assertEquals(1, replacing.shutdowns, "the session the race won is never left running")
        assertEquals(1, replacing.closes)
        assertEquals(0, session.shutdowns, "the one it raced is not touched")
    }

    @Test
    fun aKeystoreFailureIsTriedAgainButAMissingLibraryOrARefusedKeyIsNot() = runTest {
        val request = RelayRequest("wss://river-pilot.invalid/client", 1_000)
        fun failing(failure: Throwable) = IrohRoute(hints, { throw failure }) {}
        assertIs<IOException>(
            assertFailsWith<Exception> {
                failing(java.security.KeyStoreException("locked")).admit(request, null) {}
            }
        )
        assertIs<IOException>(
            assertFailsWith<Exception> {
                failing(java.security.UnrecoverableKeyException("gone")).admit(request, null) {}
            }
        )
        for (lasting in
            listOf(
                UnsatisfiedLinkError("no library"),
                PhoneException.InvalidInput("a key of another length"),
            )) {
            val refusal =
                assertFailsWith<DirectRefusal> { failing(lasting).admit(request, null) {} }
            assertEquals(Direct.INCOMPATIBLE, refusal.code)
            assertTrue(refusal.stopsRetrying)
        }
    }

    @Test
    fun aConnectionShowsItsPathOnlyOnceItIsInUse() = runTest {
        val shown = mutableListOf<IrohPath>()
        val session = FakeSession()
        client.dials.add(welcomedOn(session))
        val admission =
            IrohRoute(hints, { client }) { shown += it }
                .admit(RelayRequest("wss://river-pilot.invalid/client", 1_000), null) {}
        assertTrue(shown.isEmpty(), "admitted beside wss://, or waiting to be handed out: not yet")
        session.frame("{}")
        admission.connection.receive()
        assertEquals(listOf(IrohPath(IrohPath.Kind.Direct, "192.0.2.7:7842")), shown)
        admission.connection.close()
    }

    @Test
    fun aReplacedPairingsEndpointStopsAndOnlyAForgottenOneLosesItsKey() {
        val moved = paired.copy(irohFirst = true)
        val rolledBack = moved.copy(irohFirst = false)
        val other =
            paired.copy(iroh = paired.iroh!!.copy(endpointId = "b".repeat(64)), hostId = "h2")
        val none = { _: String -> false }
        assertNull(endpointAfter(moved, moved.copy(hostName = "Ada's MacBook"), none), "still used")
        assertEquals(
            endpointId to EndpointFate.Released,
            endpointAfter(moved, rolledBack, none),
            "rolled back",
        )
        assertNull(
            endpointAfter(rolledBack, rolledBack.copy(hostName = "Ada's MacBook"), none),
            "dialled beside wss:// meanwhile",
        )
        assertEquals(
            endpointId to EndpointFate.Forgotten,
            endpointAfter(moved, other, none),
            "another River Pilot",
        )
        // Paired with another River Pilot through a link from before Iroh: the old key goes, and each
        // River Pilot's endpoint has a key of its own (its slot), so none is reused for another.
        val v1Other =
            DirectPairing("wss://bob-mac.example:8722/client", pin, "h2", "Bob's Mac", "d9")
        assertEquals(
            endpointId to EndpointFate.Forgotten,
            endpointAfter(moved, v1Other, none),
            "another River Pilot, before Iroh",
        )
        assertTrue(IrohEndpoints.slot(endpointId) != IrohEndpoints.slot("b".repeat(64)))
        assertEquals(
            endpointId to EndpointFate.Forgotten,
            endpointAfter(moved, null, none),
            "forgotten",
        )
        assertEquals(
            endpointId to EndpointFate.Released,
            endpointAfter(moved, null) { it == endpointId },
            "still to be told",
        )
        assertNull(
            endpointAfter(
                DirectPairing("wss://ada-mac.example:8722/client", pin, "h1", "Ada's Mac", "d1"),
                null,
                none,
            )
        )
    }

    @Test
    fun theRiverPilotsNewRelaysAndAddressesAreSavedAsTheyChange() = runTest {
        val session = FakeSession()
        // A welcome with a new address than the one saved.
        val moved = welcome.copy(addrs = listOf("100.101.102.104:7842"))
        client.dials.add(
            FakeDial().also {
                it.events.trySend(Result.success(DialEvent.Welcomed(session, moved)))
            }
        )
        val (direct, events) = linked(paired)
        running(direct) { relay ->
            relay.start()
            runCurrent()
            val welcomed =
                paired.copy(iroh = paired.iroh!!.copy(addrs = listOf("100.101.102.104:7842")))
            assertEquals(listOf<DirectLink.Event>(DirectLink.Event.Updated(welcomed)), events)

            session.incoming.trySend(
                Result.success(
                    SessionEvent.SettingsChanged(
                        listOf("https://use1-1.relay.example/"),
                        CoreLookup.Public,
                        listOf("100.101.102.105:7842"),
                    )
                )
            )
            session.incoming.trySend(
                Result.success(
                    SessionEvent.PathChanged(PathInfo(PathKind.RELAYED, "use1-1.relay.example"))
                )
            )
            runCurrent()
            val pushed =
                welcomed.copy(
                    iroh =
                        RiverPilotAddress.Iroh(
                            endpointId,
                            listOf("https://use1-1.relay.example/"),
                            Lookup.Public,
                            listOf("100.101.102.105:7842"),
                        )
                )
            assertEquals(DirectLink.Event.Updated(pushed), events.last())
            assertEquals(pushed, direct.snapshot().settled)
            assertEquals("Iroh, relayed via use1-1.relay.example", endpoint.path.value?.description)

            // The next dial goes where the River Pilot said.
            session.closedBy(1011u, "")
            runCurrent()
            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(listOf("100.101.102.105:7842"), client.connects.last().first.addrs)
        }
    }

    @Test
    fun comingBackToTheFrontKeepsAConnectionThatStillAnswers() = runTest {
        val session = FakeSession()
        client.dials.add(
            FakeDial().also {
                it.events.trySend(Result.success(DialEvent.Welcomed(session, welcome)))
            }
        )
        val race = FakeRace().also { client.races.add(it) }
        val (direct, _) = linked(paired)
        running(direct) { relay ->
            relay.start()
            runCurrent()
            assertEquals(listOf<ConnectionState>(ConnectionState.Open), relay.states())
            assertFalse(relay.reconnectNow(fresh = true), "not replaced unchecked")
            runCurrent()
            assertEquals(session, client.resumes.single().first)
            assertEquals(endpointId, client.resumes.single().second.endpointId)
            race.outcome.complete(RaceOutcome.Kept)
            runCurrent()
            assertEquals(
                emptyList<ConnectionState>(),
                relay.states(),
                "the same connection carries on",
            )
            assertEquals(1, client.connects.size)
            assertEquals(0, session.shutdowns)
            assertEquals(1, race.closes)
            assertEquals(0, race.cancels)
        }
    }

    @Test
    fun aFreshDialThatWinsTheRaceTakesOverWithNoDialOfItsOwn() = runTest {
        val old = FakeSession()
        val fresh = FakeSession(PathInfo(PathKind.RELAYED, "euc1-1.relay.example"))
        client.dials.add(
            FakeDial().also { it.events.trySend(Result.success(DialEvent.Welcomed(old, welcome))) }
        )
        val race = FakeRace().also { client.races.add(it) }
        val (direct, _) = linked(paired)
        running(direct) { relay ->
            relay.start()
            runCurrent()
            relay.states()
            relay.reconnectNow(fresh = true)
            runCurrent()
            // The core closes the session that lost, and reports the winner.
            old.closedBy(1000u, "")
            runCurrent()
            race.outcome.complete(RaceOutcome.Replaced(fresh, welcome))
            runCurrent()
            assertEquals(
                listOf(ConnectionState.Connecting, ConnectionState.Open),
                relay.states(),
                "never shown offline",
            )
            assertEquals(1, client.connects.size, "the winner is used; nothing is dialled again")
            assertEquals(0, currentTime)
            fresh.frame(FakeHost.hostsFrame.toString())
            runCurrent()
            assertTrue(relay.frames().any { it is RelayUpdate.Hosts })
            assertEquals(
                IrohPath(IrohPath.Kind.Relayed, "euc1-1.relay.example"),
                endpoint.path.value,
            )
        }
    }

    @Test
    fun aRaceWhileFramesArriveKeepsTheSessionAndLosesNone() = runTest {
        val session = FakeSession()
        client.dials.add(welcomedOn(session))
        val race = FakeRace().also { client.races.add(it) }
        val (direct, _) = linked(paired)
        fun event(n: Int) = FakeHost.event(buildJsonObject { put("n", n) }, host = "h1").toString()
        fun heard(updates: List<RelayUpdate>) =
            updates.filterIsInstance<RelayUpdate.Event>().map { it.payload.toString() }
        running(direct) { relay ->
            relay.start()
            runCurrent()
            relay.frames()
            // Back at the front: the session races a ping on itself against a fresh dial. With the
            // core's pull-based reading the ping can wait behind frames the app has not taken, so
            // the app keeps reading the session meanwhile.
            relay.reconnectNow(fresh = true)
            runCurrent()
            assertEquals(1, client.resumes.size, "the race runs")
            repeat(3) { session.frame(event(it)) }
            runCurrent()
            assertEquals(
                List(3) { """{"n":$it}""" },
                heard(relay.frames()),
                "read while the race runs",
            )
            race.outcome.complete(RaceOutcome.Kept)
            runCurrent()
            session.frame(event(3))
            runCurrent()
            assertEquals(
                listOf("""{"n":3}"""),
                heard(relay.frames()),
                "and after, on the same session",
            )
            assertEquals(0, session.shutdowns, "kept")
            assertEquals(1, client.connects.size, "nothing dialled")
        }
    }

    @Test
    fun aRaceNeitherSideWonIsAFailureRetriedOnTheBackoff() = runTest {
        val session = FakeSession()
        client.dials.add(
            FakeDial().also {
                it.events.trySend(Result.success(DialEvent.Welcomed(session, welcome)))
            }
        )
        val race = FakeRace().also { client.races.add(it) }
        val (direct, _) = linked(paired)
        running(direct) { relay ->
            relay.start()
            runCurrent()
            relay.states()
            relay.reconnectNow(fresh = true)
            runCurrent()
            race.outcome.completeExceptionally(PhoneException.Unreachable("no path"))
            runCurrent()
            assertEquals(
                listOf<ConnectionState>(ConnectionState.Offline("Can’t reach River Pilot: no path.")),
                relay.states(),
            )
            assertEquals(1, race.closes)
            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(2, client.connects.size, "a fresh dial, as after any failure")
        }
    }

    @Test
    fun eachPairingHasItsOwnEndpointAndTransportKeyAndForgettingOneKeepsTheDeviceKey() {
        val given = mutableListOf<ByteArray>()
        val clients = mutableListOf<FakeClient>()
        val endpoints =
            IrohEndpoints(keys, { device }) { secret, signer ->
                given += secret
                assertContentEquals(device.publicKey, signer.publicKey())
                FakeClient().also { clients += it }
            }
        val other = "f".repeat(64)
        endpoints.networkChange()
        val first = endpoints.endpoint(endpointId).client()
        assertEquals(
            first,
            endpoints.endpoint(endpointId).client(),
            "one endpoint per transport key",
        )
        endpoints.endpoint(other).client()
        assertEquals(2, clients.size)
        assertTrue(
            given.all { it.contentEquals(ByteArray(32)) },
            "the transport key's bytes are cleared once handed over",
        )
        endpoints.networkChange()
        assertEquals(
            listOf(1, 1),
            clients.map { it.networkChanges },
            "every running endpoint hears it",
        )
        val mine = File(directory, "${IrohEndpoints.slot(endpointId)}/${TransportKeyFile.NAME}")
        val theirs = File(directory, "${IrohEndpoints.slot(other)}/${TransportKeyFile.NAME}")
        assertTrue(mine.exists() && theirs.exists())
        assertEquals(32, IrohEndpoints.slot(endpointId).length)

        // Released, as a pairing still being removed is between tries: stopped, its key kept.
        endpoints.release(other)
        assertEquals(1, clients[1].shutdowns)
        assertTrue(theirs.exists())
        endpoints.endpoint(other).client()
        assertEquals(3, clients.size, "started again from the same key")

        endpoints.forget(endpointId)
        assertEquals(1, clients[0].shutdowns)
        assertFalse(mine.exists(), "the transport key is forgotten")
        assertTrue(theirs.exists(), "and only that pairing's")
        endpoints.endpoint(endpointId).client()
        assertTrue(mine.exists(), "a new one is made when it is next needed")
        // Forgetting one that is not running still deletes its key.
        endpoints.release(other)
        endpoints.forget(other)
        assertFalse(theirs.exists())
    }

    @Test
    fun theDeviceKeySaysWhenItIsGone() {
        val gone =
            DeviceKeySigner(
                object : DeviceKey {
                    override val publicKey = device.publicKey

                    override fun sign(message: ByteArray): ByteArray =
                        throw InvalidKeyException("Keystore key invalidated")
                }
            )
        assertIs<SignerException.KeyUnavailable>(
            assertFailsWith<SignerException> { gone.sign(ByteArray(3)) }
        )
        val busy =
            DeviceKeySigner(
                object : DeviceKey {
                    override val publicKey = device.publicKey

                    override fun sign(message: ByteArray): ByteArray =
                        throw SignatureException("StrongBox busy")
                }
            )
        assertIs<SignerException.Failed>(
            assertFailsWith<SignerException> { busy.sign(ByteArray(3)) }
        )
        val signer: DeviceSigner = DeviceKeySigner(device)
        assertContentEquals(device.publicKey, signer.publicKey())
        assertTrue(signer.sign("hello".toByteArray()).isNotEmpty())
    }

    @Test
    fun theAndroidHookHasTheJniSymbolTheLibraryExports() {
        // The method the library binds: a static native method of that class, taking an Object.
        val method =
            Class.forName("ai.river.pilot.kit.MobileCore", false, javaClass.classLoader)
                .declaredMethods
                .single { it.name == "installAndroidContext" }
        assertTrue(Modifier.isStatic(method.modifiers) && Modifier.isNative(method.modifiers))
        assertEquals(listOf<Class<*>>(Any::class.java), method.parameterTypes.toList())
    }

    @Test
    fun aRaceWinnerFromAnotherRiverPilotOrDeviceIsClosedAndRetriesOnBackoff() = runTest {
        for (wrong in listOf(welcome.copy(hostId = "h2"), welcome.copy(device = "d2"))) {
            val old = FakeSession()
            val intruder = FakeSession(PathInfo(PathKind.RELAYED, "euc1-1.relay.example"))
            val recovered = FakeSession()
            client.dials.clear()
            client.races.clear()
            client.connects.clear()
            client.dials.add(welcomedOn(old))
            client.dials.add(welcomedOn(recovered))
            val race = FakeRace().also { client.races.add(it) }
            val (direct, events) = linked(paired)
            running(direct) { relay ->
                relay.start()
                runCurrent()
                relay.states()
                relay.reconnectNow(fresh = true)
                runCurrent()
                val beforeBackoff = currentTime
                old.closedBy(1000u, "")
                runCurrent()
                race.outcome.complete(RaceOutcome.Replaced(intruder, wrong))
                runCurrent()
                assertTrue(intruder.shutdowns >= 1, "mismatched race winner is shut down")
                assertTrue(intruder.closes >= 1, "mismatched race winner is closed")
                assertTrue(
                    relay.states().last() is ConnectionState.Offline,
                    "retired as a failure, not handed out",
                )
                assertEquals(1, client.connects.size, "no immediate redial loop")
                assertTrue(
                    events.none {
                        it is DirectLink.Event.Updated &&
                            (it.pairing.hostId == "h2" || it.pairing.device == "d2")
                    },
                    "never saved for the wrong River Pilot or device",
                )
                // Still inside the first backoff: nothing dials yet.
                advanceTimeBy(timing.firstBackoff / 2)
                runCurrent()
                assertEquals(1, client.connects.size, "waits for backoff")
                // After backoff, a fresh dial connects cleanly.
                advanceTimeBy(timing.firstBackoff)
                runCurrent()
                assertEquals(2, client.connects.size)
                assertEquals(ConnectionState.Open, relay.states().last())
                assertTrue(currentTime > beforeBackoff)
            }
        }
    }

    @Test
    fun aWelcomeWithMalformedOrDuplicateRelaysAndAddrsIsSanitizedBeforeSaving() = runTest {
        val session = FakeSession()
        val poisoned =
            welcome.copy(
                relays =
                    listOf(
                        "http://evil.example/",
                        "not-a-url",
                        "",
                        "https://euc1-1.relay.example",
                        "https://EUC1-1.RELAY.EXAMPLE:443/",
                        "https://use1-1.relay.example/\t",
                        "https://use1-1.relay.example/",
                    ),
                lookup = CoreLookup.Custom("http://evil.example/pkarr"),
                addrs =
                    listOf(
                        "not-an-addr",
                        "example.com:7842",
                        "999.0.0.1:7842",
                        "192.0.2.1:99999",
                        "192.0.2.01:7842",
                        "[2001:db8:::1]:7842",
                        "100.101.102.104:7842",
                        "100.101.102.104:7842",
                        "[2001:db8::1]:7842",
                    ),
            )
        client.dials.add(
            FakeDial().also {
                it.events.trySend(Result.success(DialEvent.Welcomed(session, poisoned)))
            }
        )
        val (direct, _) = linked(paired)
        running(direct) { relay ->
            relay.start()
            runCurrent()
            val saved = direct.snapshot().settled?.iroh!!
            assertEquals(
                listOf("https://euc1-1.relay.example/", "https://use1-1.relay.example/"),
                saved.relays,
                "only valid, normalized, unique https relays are kept",
            )
            assertEquals(Lookup.None, saved.lookup, "invalid custom lookup becomes none")
            assertEquals(
                listOf("100.101.102.104:7842", "[2001:db8::1]:7842"),
                saved.addrs,
                "only valid unique ip:port addresses are kept",
            )
            assertTrue(saved.dialable(), "the real native core accepts the sanitized address")
        }
    }

    @Test
    fun aSettingsPushWithMalformedOrDuplicateRelaysAndAddrsIsSanitizedAndNeverPoisonsReconnects() =
        runTest {
            val session = FakeSession()
            client.dials.add(welcomedOn(session))
            client.dials.add(
                FakeDial().also {
                    it.events.trySend(Result.failure(PhoneException.Unreachable("still offline")))
                }
            )
            val (direct, _) = linked(paired)
            running(direct) { relay ->
                relay.start()
                runCurrent()
                // Mixed valid and malformed/duplicate values: keep only the valid unique ones.
                session.incoming.trySend(
                    Result.success(
                        SessionEvent.SettingsChanged(
                            relays =
                                listOf(
                                    "http://evil.example/",
                                    "https://use1-1.relay.example",
                                    "https://USE1-1.RELAY.EXAMPLE:443/",
                                ),
                            lookup = CoreLookup.Custom("http://bad.example/pkarr"),
                            addrs =
                                listOf(
                                    "bad-host:7842",
                                    "100.101.102.105:7842",
                                    "100.101.102.105:7842",
                                ),
                        )
                    )
                )
                runCurrent()
                val cleaned = direct.snapshot().settled?.iroh!!
                assertEquals(listOf("https://use1-1.relay.example/"), cleaned.relays)
                assertEquals(Lookup.None, cleaned.lookup)
                assertEquals(listOf("100.101.102.105:7842"), cleaned.addrs)
                assertTrue(cleaned.dialable(), "sanitized push is accepted by the native core")

                // Non-empty all-malformed push: working relays and addrs are kept, not wiped.
                session.incoming.trySend(
                    Result.success(
                        SessionEvent.SettingsChanged(
                            relays = listOf("http://bad.example/", "not-a-url"),
                            lookup = CoreLookup.Public,
                            addrs = listOf("not-an-addr"),
                        )
                    )
                )
                runCurrent()
                val preserved = direct.snapshot().settled?.iroh!!
                assertEquals(listOf("https://use1-1.relay.example/"), preserved.relays)
                assertEquals(Lookup.Public, preserved.lookup)
                assertEquals(listOf("100.101.102.105:7842"), preserved.addrs)

                // Reconnect dials the clean address, never poisoned entries.
                session.closedBy(1011u, "")
                runCurrent()
                advanceTimeBy(timing.firstBackoff)
                runCurrent()
                val dialled = client.connects.last().first
                assertEquals(listOf("https://use1-1.relay.example/"), dialled.relays)
                assertEquals(listOf("100.101.102.105:7842"), dialled.addrs)

                // A legitimately empty list still clears relays when the River Pilot turns relays off.
                val second = FakeSession()
                client.dials.add(welcomedOn(second))
                advanceTimeBy(timing.maxBackoff)
                runCurrent()
                second.incoming.trySend(
                    Result.success(
                        SessionEvent.SettingsChanged(
                            relays = emptyList(),
                            lookup = CoreLookup.None,
                            addrs = listOf("100.101.102.106:7842"),
                        )
                    )
                )
                runCurrent()
                val cleared = direct.snapshot().settled?.iroh!!
                assertEquals(emptyList(), cleared.relays)
                assertEquals(listOf("100.101.102.106:7842"), cleared.addrs)
            }
        }

    @Test
    fun aPreviouslySavedPairingWithMalformedRelaysAndAddrsDialsSanitized() = runTest {
        val poisonedSaved =
            paired.copy(
                iroh =
                    RiverPilotAddress.Iroh(
                        endpointId,
                        listOf(
                            "http://bad.example/",
                            "https://euc1-1.relay.example",
                            "https://euc1-1.relay.example/",
                        ),
                        Lookup.Custom("http://bad.example/pkarr"),
                        listOf("not-an-addr", "100.101.102.103:7842"),
                    )
            )
        client.dials.add(welcomedOn(FakeSession()))
        val (direct, _) = linked(poisonedSaved)
        running(direct) { relay ->
            relay.start()
            runCurrent()
            val dialled = client.connects.single().first
            assertEquals(listOf("https://euc1-1.relay.example/"), dialled.relays)
            assertEquals(CoreLookup.None, dialled.lookup)
            assertEquals(listOf("100.101.102.103:7842"), dialled.addrs)
        }
    }
}

private fun kotlinx.serialization.json.JsonElement.jsonObjectValue(key: String): String =
    (this as kotlinx.serialization.json.JsonObject).getValue(key).jsonPrimitive.content
