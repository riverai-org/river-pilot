package ai.river.pilot.kit

import kotlinx.coroutines.async
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.currentTime
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonPrimitive
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertTrue

class RelayClientTest {
    private val timing = RelayTiming()

    private fun TestScope.client(
        opener: WebSocketOpener,
        url: String = "wss://relay.test/client",
    ) = RelayClient(
        url,
        opener,
        StandardTestDispatcher(testScheduler),
        timing,
        now = { testScheduler.currentTime },
        jitter = { 1.0 },
    )

    private fun RelayClient.drain(): List<RelayUpdate> = generateSequence { updates.tryReceive().getOrNull() }.toList()

    private fun RelayClient.states(): List<ConnectionState> = drain().filterIsInstance<RelayUpdate.State>().map { it.state }

    @Test
    fun refusesInsecureUrls() =
        runTest {
            val opener = ScriptedOpener()
            assertFailsWith<RelayError.InsecureURL> { client(opener, "ws://relay.test/client") }
            assertFailsWith<RelayError.InsecureURL> { client(opener, "https://relay.test/client") }
            assertFailsWith<RelayError.InsecureURL> { client(opener, "ws://127.0.0.1:8787/client") }
        }

    @Test
    fun opensTheUrlAndMatchesResultsById() =
        runTest {
            val socket = ScriptedSocket()
            val opener = ScriptedOpener(socket)
            val relay = client(opener)
            assertFailsWith<RelayError.NotConnected> { relay.call("mac", "snapshot") }
            relay.start()
            runCurrent()
            assertEquals(RelayRequest("wss://relay.test/client", timing.connectTimeout), opener.requests.single())
            assertEquals(listOf(ConnectionState.Open), relay.states())

            val first = async { relay.call("mac", "snapshot") }
            val second = async { relay.call("mini", "transcript_page", JsonPrimitive("args")) }
            runCurrent()
            assertEquals(listOf("snapshot", "transcript_page"), socket.sent.map { it.getValue("call").jsonPrimitive.content })
            assertEquals(JsonPrimitive("args"), socket.sent[1]["args"])
            socket.deliver(FakeHost.result(socket.sent[1], JsonPrimitive("second")))
            socket.deliver("""{"type":"result","host":"mac","id":999,"result":"nobody asked"}""")
            socket.deliver(FakeHost.result(socket.sent[0], JsonPrimitive("first")))
            assertEquals(JsonPrimitive("first"), first.await())
            assertEquals(JsonPrimitive("second"), second.await())
            relay.close()
        }

    @Test
    fun stalledConsumerReceivesTheSealedSocketPrefixBeforeTheNextConnectionsUpdates() = runTest {
        val first = ScriptedSocket()
        val second = ScriptedSocket()
        val relay = client(ScriptedOpener(first, second))
        relay.start()
        runCurrent()
        assertEquals(listOf(ConnectionState.Open), relay.states())

        fun burst(count: Int) = repeat(count) { id ->
            first.deliver("""{"type":"event","host":"mac","event":"change","payload":$id}""")
        }
        // More updates than the store's queue holds: the client stops reading until the store
        // takes them, and every one arrives, in order.
        burst(100)
        runCurrent()
        val initial = relay.drain().map { assertIs<RelayUpdate.Event>(it).payload }
        assertTrue(initial.size in 1 until 100)
        val remaining = List(100 - initial.size) { assertIs<RelayUpdate.Event>(relay.updates.receive()).payload }
        assertEquals(List(100) { JsonPrimitive(it) }, initial + remaining)

        val uncertain = async { runCatching { relay.call("mac", "command") } }
        runCurrent()
        first.deliver(FakeHost.hostsFrame)
        burst(23)
        first.deliver(FakeHost.result(first.sent.single(), JsonPrimitive("stale result")))
        first.deliver("""{"type":"hosts","hosts":[]}""")
        runCurrent()
        relay.reconnectNow(fresh = true)
        runCurrent()
        assertIs<RelayError.ConnectionLost>(uncertain.await().exceptionOrNull())
        assertFailsWith<RelayError.NotConnected> { relay.call("mac", "while draining") }
        first.deliver("""{"type":"event","host":"mac","event":"change","payload":99}""")
        second.deliver(FakeHost.hostsFrame)
        runCurrent()
        val delivered = buildList {
            while (true) {
                add(relay.updates.tryReceive().getOrNull() ?: break)
                runCurrent()
            }
        }
        val hosts = RelayUpdate.Hosts(Fixtures.hosts())
        val events = List(23) { RelayUpdate.Event("mac", "change", JsonPrimitive(it)) }
        val nextConnection = listOf(RelayUpdate.State(ConnectionState.Connecting), RelayUpdate.State(ConnectionState.Open), hosts)
        relay.close()
        assertEquals(listOf(hosts) + events + RelayUpdate.Hosts(emptyList()) + nextConnection, delivered)
    }

    @Test
    fun aSaturatedConnectionCanBeClosedWithoutAConsumer() = runTest {
        val first = ScriptedSocket()
        val opener = ScriptedOpener(first, ScriptedSocket())
        val relay = client(opener)
        relay.start()
        runCurrent()
        repeat(12) { first.deliver(FakeHost.hostsFrame) }
        runCurrent()
        repeat(16) { relay.reconnectNow(fresh = true) }
        runCurrent()
        assertEquals(1, opener.attempts, "stalled data bounds pending reconnects")
        relay.close()
        advanceTimeBy(timing.maxBackoff * 2)
        runCurrent()
        assertTrue(first.closed)
        assertFailsWith<Exception> { first.receive() }
        relay.drain()
        assertTrue(relay.updates.isClosedForReceive)
    }

    @Test
    fun hostErrorsNameTheCallAndTheHost() =
        runTest {
            val socket = ScriptedSocket().also { it.responder = { frame -> FakeHost.error(frame, "River Pilot host disconnected before answering") } }
            val relay = client(ScriptedOpener(socket))
            relay.start()
            runCurrent()
            val error = assertFailsWith<RelayError.HostError> { relay.call("mac", "snapshot") }
            assertEquals("snapshot on host mac failed: River Pilot host disconnected before answering", error.message)
            relay.close()
        }

    @Test
    fun aCallWaitsForItsAnswerAsLongAsTheSocketAnswersPings() =
        runTest {
            val socket = ScriptedSocket()
            val relay = client(ScriptedOpener(socket))
            // Closed however the test ends, so its pinger never outlives it.
            try {
                relay.start()
                runCurrent()
                assertEquals(listOf<ConnectionState>(ConnectionState.Open), relay.states())
                val slow = async { runCatching { relay.call("mac", "snapshot") } }
                runCurrent()
                // Well past the minute a call once had: the host is slow, and
                // the socket answers every ping meanwhile.
                advanceTimeBy(90_000)
                runCurrent()
                assertTrue(socket.pings >= 4, "pinged ${socket.pings} times")
                assertFalse(slow.isCompleted, "still waiting for its answer")
                assertEquals(emptyList<ConnectionState>(), relay.states(), "the socket stayed open")
                socket.deliver(FakeHost.result(socket.sent.single(), JsonPrimitive("late")))
                assertEquals(JsonPrimitive("late"), slow.await().getOrThrow())

                // The same call on a socket that stops answering fails within
                // a ping and its pong's wait.
                socket.pingStalls = true
                val started = currentTime
                val stalled = async { runCatching { relay.call("mac", "snapshot") } }
                runCurrent()
                advanceTimeBy(timing.pingEvery + timing.pongTimeout)
                runCurrent()
                assertIs<RelayError.ConnectionLost>(stalled.await().exceptionOrNull())
                assertTrue(currentTime - started <= timing.pingEvery + timing.pongTimeout)
            } finally {
                relay.close()
            }
        }

    @Test
    fun callsFailWhenTheSocketDrops() =
        runTest {
            val socket = ScriptedSocket()
            val relay = client(ScriptedOpener(socket))
            relay.start()
            runCurrent()
            val lost = async { runCatching { relay.call("mac", "act") } }
            runCurrent()
            socket.drop()
            val failure = assertIs<RelayError.ConnectionLost>(lost.await().exceptionOrNull())
            assertEquals("Lost connection to River Pilot before host mac answered act", failure.message)
            assertFailsWith<RelayError.NotConnected> { relay.call("mac", "act") }
            relay.close()
        }

    @Test
    fun reconnectsWithBackoffAndPassesHostsAgainAfterARestart() =
        runTest {
            val first = ScriptedSocket()
            val second = ScriptedSocket()
            val opener = ScriptedOpener(first, second).also { it.failures = 2 }
            val relay = client(opener)
            relay.start()
            runCurrent()
            assertEquals(1, opener.attempts)
            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(2, opener.attempts, "the first retry waits the first backoff")
            advanceTimeBy(timing.firstBackoff * 2 - 1)
            runCurrent()
            assertEquals(2, opener.attempts, "the second retry waits twice as long")
            advanceTimeBy(1)
            runCurrent()
            assertEquals(3, opener.attempts)
            assertEquals(ConnectionState.Open, relay.states().last())

            first.deliver(FakeHost.hostsFrame)
            runCurrent()
            assertEquals(listOf(RelayUpdate.Hosts(Fixtures.hosts())), relay.drain())
            first.drop()
            runCurrent()
            assertEquals(listOf<ConnectionState>(ConnectionState.Offline("connection reset")), relay.states())
            advanceTimeBy(timing.maxBackoff)
            runCurrent()
            second.deliver(FakeHost.hostsFrame)
            runCurrent()
            assertEquals(
                listOf(RelayUpdate.State(ConnectionState.Connecting), RelayUpdate.State(ConnectionState.Open), RelayUpdate.Hosts(Fixtures.hosts())),
                relay.drain(),
            )
            relay.close()
        }

    @Test
    fun backoffResetsOnlyAfterAStableConnection() =
        runTest {
            val sockets = List(4) { ScriptedSocket() }
            val opener = ScriptedOpener(*sockets.toTypedArray())
            val relay = client(opener)
            relay.start()
            runCurrent()
            sockets[0].drop()
            runCurrent()
            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(2, opener.attempts)
            sockets[1].drop()
            runCurrent()
            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(2, opener.attempts, "a handshake that did not last keeps the backoff growing")
            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(3, opener.attempts)

            advanceTimeBy(timing.stableConnection)
            sockets[2].drop()
            runCurrent()
            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(4, opener.attempts, "a stable connection starts the backoff over")
            relay.close()
        }

    @Test
    fun failedPingsDropTheConnection() =
        runTest {
            val socket = ScriptedSocket()
            val opener = ScriptedOpener(socket, ScriptedSocket())
            val relay = client(opener)
            relay.start()
            advanceTimeBy(timing.pingEvery)
            runCurrent()
            assertEquals(1, socket.pings)
            assertEquals(listOf<ConnectionState>(ConnectionState.Open), relay.states())
            socket.pingFails = true
            advanceTimeBy(timing.pingEvery)
            runCurrent()
            assertTrue(socket.closed)
            assertEquals(listOf<ConnectionState>(ConnectionState.Offline("River Pilot stopped answering pings")), relay.states())
            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(ConnectionState.Open, relay.states().last())
            relay.close()
        }

    @Test
    fun missingPongsCloseTheStalledSocketAndReconnect() =
        runTest {
            val socket = ScriptedSocket().also { it.pingStalls = true }
            val opener = ScriptedOpener(socket, ScriptedSocket())
            val relay = client(opener)
            relay.start()
            advanceTimeBy(timing.pingEvery + timing.pongTimeout - 1)
            runCurrent()
            assertFalse(socket.closed)
            advanceTimeBy(1)
            runCurrent()
            assertTrue(socket.closed)
            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(2, opener.attempts)
            assertEquals(ConnectionState.Open, relay.states().last())
            relay.close()
        }

    @Test
    fun reconnectNowSkipsTheBackoffAndProbesAHealthySocketInsteadOfReplacingIt() =
        runTest {
            val socket = ScriptedSocket()
            val opener = ScriptedOpener(socket).also { it.failures = 1 }
            val relay = client(opener)
            relay.start()
            runCurrent()
            assertEquals(1, opener.attempts)
            relay.reconnectNow()
            runCurrent()
            assertEquals(2, opener.attempts, "no wait for the backoff")
            assertEquals(0, currentTime)

            relay.reconnectNow()
            relay.reconnectNow()
            runCurrent()
            assertEquals(2, opener.attempts)
            assertEquals(2, socket.pings)
            assertFalse(socket.closed)

            socket.pingStalls = true
            relay.reconnectNow()
            relay.reconnectNow()
            runCurrent()
            assertEquals(3, socket.pings, "hints while a probe is in flight share it")
            advanceTimeBy(timing.pongTimeout)
            runCurrent()
            assertTrue(socket.closed, "a stalled probe drops the socket before the next heartbeat")
            relay.close()
        }

    @Test
    fun aHandshakeThatNeverAnswersTimesOutAndIsRetried() =
        runTest {
            val opener = ScriptedOpener(ScriptedSocket()).also { it.stall = true }
            val relay = client(opener)
            relay.start()
            runCurrent()
            relay.reconnectNow()
            runCurrent()
            assertEquals(1, opener.attempts, "an opening handshake stays in flight")
            advanceTimeBy(timing.connectTimeout)
            runCurrent()
            assertEquals(
                listOf<ConnectionState>(ConnectionState.Offline("Connecting to River Pilot timed out after 15 seconds")),
                relay.states(),
            )
            opener.stall = false
            advanceTimeBy(timing.firstBackoff)
            runCurrent()
            assertEquals(ConnectionState.Open, relay.states().last())
            relay.close()
        }

    @Test
    fun closeRejectsPendingCallsAndStopsRetrying() =
        runTest {
            val socket = ScriptedSocket()
            val opener = ScriptedOpener(socket, ScriptedSocket())
            val relay = client(opener)
            relay.start()
            runCurrent()
            val pending = async { runCatching { relay.call("mac", "snapshot") } }
            runCurrent()
            relay.close()
            assertIs<RelayError.Closed>(pending.await().exceptionOrNull())
            assertTrue(socket.closed)
            advanceTimeBy(timing.maxBackoff * 4)
            runCurrent()
            assertEquals(1, opener.attempts)
            relay.drain()
            assertTrue(relay.updates.isClosedForReceive)
        }

    @Test
    fun eventsPassThroughInOrderAndUnknownFramesAreIgnored() =
        runTest {
            val socket = ScriptedSocket()
            val relay = client(ScriptedOpener(socket))
            relay.start()
            runCurrent()
            relay.drain()
            val frames = Fixtures.eventFrames()
            socket.deliver(frames[0])
            socket.deliver("""{"type":"later"}""")
            socket.deliver("not json")
            socket.deliver(frames[1])
            socket.deliver(frames[19])
            runCurrent()
            val events = relay.drain().map { it as RelayUpdate.Event }
            assertEquals(listOf("river-pilot-event", "river-pilot-event", "river-pilot-changed"), events.map { it.event })
            assertEquals(Fixtures.events().slice(listOf(0, 1, 19)).map { it.payload }, events.map { it.payload })
            relay.close()
        }

    @Test
    fun aFreshReconnectReplacesAnOpenSocketWithoutWaitingForAPong() =
        runTest {
            val first = ScriptedSocket().also { it.pingStalls = true }
            val opener = ScriptedOpener(first, ScriptedSocket())
            val relay = client(opener)
            relay.start()
            runCurrent()
            assertEquals(listOf<ConnectionState>(ConnectionState.Open), relay.states())

            relay.reconnectNow(fresh = true)
            runCurrent()
            assertTrue(first.closed)
            assertEquals(0, first.pings, "the old socket is not probed first")
            assertEquals(2, opener.attempts)
            assertEquals(0, currentTime, "no backoff: this is not a failure")
            assertEquals(listOf(ConnectionState.Connecting, ConnectionState.Open), relay.states())
            relay.close()
        }

    @Test
    fun aFreshReconnectWithNoSocketConnectsAsAnyReconnectDoes() =
        runTest {
            val opener = ScriptedOpener(ScriptedSocket()).also { it.failures = 1 }
            val relay = client(opener)
            relay.start()
            runCurrent()
            relay.reconnectNow(fresh = true)
            runCurrent()
            assertEquals(2, opener.attempts)
            assertEquals(ConnectionState.Open, relay.states().last())
            relay.close()
        }

    @Test
    fun aFreshReconnectStartsOverAHandshakeLeftFromTheBackground() =
        runTest {
            // The handshake begun while the app was away never answers: its name lookup or route is gone.
            val opener = ScriptedOpener(ScriptedSocket()).also { it.stall = true }
            val relay = client(opener)
            relay.start()
            runCurrent()
            advanceTimeBy(timing.connectTimeout / 2)
            assertEquals(1, opener.attempts)

            opener.stall = false
            assertFalse(relay.reconnectNow(fresh = true))
            runCurrent()
            assertEquals(2, opener.attempts, "a new attempt, without waiting for the first one's timeout")
            assertEquals(ConnectionState.Open, relay.states().last())

            // The abandoned attempt's timeout does not touch the connection that replaced it.
            advanceTimeBy(timing.connectTimeout)
            runCurrent()
            assertTrue(relay.states().none { it is ConnectionState.Offline })
            assertEquals(2, opener.attempts)

            relay.close()
        }

    @Test
    fun aReconnectThatIsNotFreshLeavesAHandshakeInFlight() =
        runTest {
            val opener = ScriptedOpener(ScriptedSocket()).also { it.stall = true }
            val relay = client(opener)
            relay.start()
            runCurrent()
            relay.reconnectNow()
            runCurrent()
            assertEquals(1, opener.attempts)
            relay.close()
        }

    @Test
    fun aFreshReconnectForgetsTheFailuresOfTheBackground() =
        runTest {
            // Five attempts fail while the app is away, and the sixth, made on return, fails too.
            val opener = ScriptedOpener(ScriptedSocket()).also { it.failures = 6 }
            val relay = client(opener)
            relay.start()
            runCurrent()
            advanceTimeBy(500 + 1_000 + 2_000 + 4_000 + 1)
            runCurrent()
            assertEquals(5, opener.attempts)

            relay.reconnectNow(fresh = true)
            runCurrent()
            assertEquals(6, opener.attempts)
            // The next one follows after the first backoff, not the 8 s the failures had reached.
            advanceTimeBy(timing.firstBackoff + 1)
            runCurrent()
            assertEquals(7, opener.attempts)
            assertEquals(ConnectionState.Open, relay.states().last())
            relay.close()
        }

    @Test
    fun anOpenerThatKeepsItsOwnDeadlineIsNotCutAtTheConnectTimeout() =
        runTest {
            // An Iroh dial waiting for Allow on the computer: no app-level deadline, only a cancel.
            val opener = ScriptedOpener(ScriptedSocket()).also {
                it.stall = true
                it.ownDeadline = true
            }
            val relay = client(opener)
            try {
                relay.start()
                runCurrent()
                advanceTimeBy(timing.connectTimeout * 40)
                runCurrent()
                assertEquals(1, opener.attempts, "still the first attempt, ten minutes on")
                assertEquals(emptyList<ConnectionState>(), relay.states().filterIsInstance<ConnectionState.Offline>())

                // A fresh reconnect still cancels it and starts over.
                opener.stall = false
                relay.reconnectNow(fresh = true)
                runCurrent()
                assertEquals(2, opener.attempts)
                assertEquals(ConnectionState.Open, relay.states().last())
            } finally {
                relay.close()
            }
        }

    @Test
    fun aConnectionThatKeepsItselfAliveIsPingedOnNoTimerAndProbedWithNoDeadline() =
        runTest {
            val socket = ScriptedSocket().also { it.alive = true }
            val relay = client(ScriptedOpener(socket, ScriptedSocket()))
            try {
                relay.start()
                runCurrent()
                assertEquals(listOf<ConnectionState>(ConnectionState.Open), relay.states())
                advanceTimeBy(timing.pingEvery * 10)
                runCurrent()
                assertEquals(0, socket.pings, "QUIC's keep-alive replaces the client's timed pings")

                // A probe asked for waits on the session's own ping, past the WebSocket's pong timeout.
                socket.pingStalls = true
                relay.reconnectNow()
                runCurrent()
                assertEquals(1, socket.pings)
                advanceTimeBy(timing.pongTimeout * 10)
                runCurrent()
                assertFalse(socket.closed, "no deadline of the client's own")
                assertEquals(emptyList<ConnectionState>(), relay.states())

                // The session reports its peer gone (QUIC's idle timeout): the connection is replaced.
                socket.drop()
                runCurrent()
                advanceTimeBy(timing.firstBackoff)
                runCurrent()
                assertTrue(socket.closed)
                assertEquals(ConnectionState.Open, relay.states().last())
            } finally {
                relay.close()
            }
        }

    @Test
    fun aRestartingRiverPilotIsDialledAgainAtOnce() =
        runTest {
            val socket = ScriptedSocket()
            val opener = ScriptedOpener(socket, ScriptedSocket())
            val relay = client(opener)
            try {
                relay.start()
                runCurrent()
                assertEquals(listOf<ConnectionState>(ConnectionState.Open), relay.states())
                socket.end(DirectRefusal(Direct.CLOSE_RESTARTING, "", "restarting"))
                runCurrent()
                assertEquals(2, opener.attempts, "no backoff: the River Pilot is coming back")
                assertEquals(0, currentTime)
                assertEquals(listOf(ConnectionState.Connecting, ConnectionState.Open), relay.states(), "never shown offline")
            } finally {
                relay.close()
            }
        }
}
