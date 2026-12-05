package ai.river.pilot.kit

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.jsonObject
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import okio.ByteString.Companion.encodeUtf8
import java.io.IOException
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull
import kotlin.test.assertTrue

class TransportTest {
    private class Echo : WebSocketListener() {
        override fun onMessage(
            webSocket: WebSocket,
            text: String,
        ) {
            if (text == "bye") webSocket.close(1012, "service restart") else webSocket.send("echo:$text")
        }
    }

    @Test
    fun theSocketSendsNoOriginCarriesFramesAndFailsOnceTheServerCloses() =
        runBlocking {
            MockWebServer().use { server ->
                server.enqueue(MockResponse().withWebSocketUpgrade(Echo()))
                val url = server.url("/client").toString().replace("http://", "ws://")
                val socket = withTimeout(5_000) { OkHttpWebSocketOpener().open(RelayRequest(url, 5_000)) }
                assertNull(server.takeRequest().getHeader("Origin"), "the daemon refuses a request with an Origin")
                socket.send("hello")
                assertEquals("echo:hello", withTimeout(5_000) { socket.receive() })
                socket.ping()
                socket.send("bye")
                val closed = assertFailsWith<RelayError.SocketClosed> { withTimeout(5_000) { socket.receive() } }
                assertEquals("service restart", closed.reason, "the close says why")
                assertFailsWith<RelayError.SocketClosed> { socket.ping() }
                assertFailsWith<RelayError.SocketClosed> { socket.send("late") }
                socket.close()
            }
        }

    @Test
    fun anUpgradeTheServerRefusesFailsTheOpen() =
        runBlocking<Unit> {
            MockWebServer().use { server ->
                server.enqueue(MockResponse().setResponseCode(401))
                val url = server.url("/client").toString().replace("http://", "ws://")
                assertFailsWith<Exception> { withTimeout(5_000) { OkHttpWebSocketOpener().open(RelayRequest(url, 5_000)) } }
            }
        }

    private class Burst(private val emit: (WebSocket) -> Unit) : WebSocketListener() {
        val disconnected = CompletableDeferred<Unit>()

        override fun onOpen(webSocket: WebSocket, response: Response) = emit(webSocket)

        override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
            disconnected.complete(Unit)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
            disconnected.complete(Unit)
        }
    }

    private fun MockWebServer.request(): RelayRequest = RelayRequest(url("/client").toString().replace("http://", "ws://"), 5_000)

    @Test
    fun anUnreadBurstLeavesTheReaderFreeForControlFramesAndArrivesInOrder() = runBlocking<Unit> {
        // One frame takes the large slot: it is larger than the 4 MiB of small frames.
        val large = "s".repeat(4 * 1024 * 1024 + 1)
        val burst = List(109) { if (it == 1) large else "event-$it" }
        val peer = Burst { socket ->
            burst.forEachIndexed { i, frame ->
                if (i % 2 == 0) socket.send(frame.encodeUtf8()) else socket.send(frame)
            }
            socket.close(1000, "done")
        }
        MockWebServer().use { server ->
            server.enqueue(MockResponse().withWebSocketUpgrade(peer))
            val socket = OkHttpWebSocketOpener().open(server.request())
            try {
                // A blocked reader cannot acknowledge the close control frame until we consume data.
                withTimeout(5_000) { peer.disconnected.await() }
                for (expected in burst) assertEquals(expected, socket.receive())
                // Then the computer's close, with its reason.
                assertEquals("done", assertFailsWith<RelayError.SocketClosed> { socket.receive() }.message)
            } finally {
                socket.close()
            }
        }
    }

    @Test
    fun queuedPayloadsAreBoundedAndOverflowIsReportedAfterTheAcceptedPrefix() = runBlocking {
        for ((payloadSize, accepted) in listOf(1024 * 1024 to 4, 4 * 1024 * 1024 + 1 to 1)) {
            val payload = "s".repeat(payloadSize).encodeUtf8()
            val peer = Burst { socket -> repeat(accepted + 1) { socket.send(payload) } }
            MockWebServer().use { server ->
                server.enqueue(MockResponse().withWebSocketUpgrade(peer))
                val socket = OkHttpWebSocketOpener().open(server.request())
                try {
                    withTimeout(5_000) { peer.disconnected.await() }
                    socket.seal()
                    val overflow = assertFailsWith<IOException> { socket.ping() }
                    assertEquals(overflow.message, assertFailsWith<IOException> { socket.send("late") }.message)
                    // Every frame accepted before the overflow is still read, in full.
                    repeat(accepted) { assertEquals(payloadSize, socket.receive().length) }
                    assertEquals(overflow.message, assertFailsWith<IOException> { socket.receive() }.message)
                } finally {
                    socket.close()
                }
            }
        }
    }

    @Test
    fun exhaustingTheFrameCountReconnectsAndRestoresTheHostSnapshot() = runBlocking {
        val certificate = HeldCertificate.Builder().addSubjectAlternativeName("localhost").build()
        val tls = HandshakeCertificates.Builder().heldCertificate(certificate).build()
        val first = Burst { socket ->
            repeat(300) { i ->
                socket.send("""{"type":"event","host":"mac","event":"change","payload":$i}""")
            }
        }
        val fresh = object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                webSocket.send(FakeHost.hostsFrame.toString())
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                val call = RiverPilotJson.parseToJsonElement(text).jsonObject
                FakeHost.responder()(call)?.let { webSocket.send(it.toString()) }
            }
        }
        MockWebServer().use { server ->
            server.useHttps(tls.sslSocketFactory(), false)
            server.enqueue(MockResponse().withWebSocketUpgrade(first))
            server.enqueue(MockResponse().withWebSocketUpgrade(fresh))
            val url = server.url("/client").toString().replace("https://", "wss://")
            val dispatcher = Dispatchers.Default.limitedParallelism(1)
            val scope = CoroutineScope(SupervisorJob() + dispatcher)
            val opener = OkHttpWebSocketOpener(certificatePin = Direct.pin(certificate.certificate))
            val relay = RelayClient(url, opener, dispatcher, RelayTiming(firstBackoff = 1))
            val store = ThreadStore(relay, scope, dispatcher, prefetchLimit = 0)
            try {
                // With no store reading the bounded update stream, the receive buffer must eventually fill.
                relay.start()
                withTimeout(5_000) { first.disconnected.await() }
                store.start()
                withTimeout(10_000) { store.hosts.first { hosts -> hosts.any { it.id == Fixtures.MAC && it.hasCurrentSnapshot } } }
                assertEquals(2, server.requestCount)
                assertTrue(store.lastFailure.value?.reason.orEmpty().contains("receive buffer exceeded"))
            } finally {
                scope.cancel()
                relay.close()
            }
        }
    }

    @Test
    fun localCloseWakesAReceiveWithoutWaitingForTheNetwork() = runBlocking {
        MockWebServer().use { server ->
            server.enqueue(MockResponse().withWebSocketUpgrade(Echo()))
            val socket = OkHttpWebSocketOpener().open(server.request())
            val abandoned = launch(start = CoroutineStart.UNDISPATCHED) { socket.receive() }
            abandoned.cancelAndJoin()
            socket.send("next")
            assertEquals("echo:next", withTimeout(5_000) { socket.receive() })
            val failure = async(start = CoroutineStart.UNDISPATCHED) { assertFailsWith<RelayError.Closed> { socket.receive() } }
            socket.close()
            withTimeout(5_000) { failure.await() }
            socket.close()
        }
    }

    @Test
    fun sealingPreservesAcceptedFramesUntilFinalDisposal() = runBlocking<Unit> {
        val peer = Burst { socket ->
            socket.send("first")
            socket.send("second")
            socket.close(1000, "done")
        }
        MockWebServer().use { server ->
            server.enqueue(MockResponse().withWebSocketUpgrade(peer))
            val socket = OkHttpWebSocketOpener().open(server.request())
            try {
                // The close handshake confirms both frames reached the reader before we seal.
                withTimeout(5_000) { peer.disconnected.await() }
                socket.seal()
                assertEquals("first", socket.receive())
                socket.close()
                // Disposal discards the unread "second"; the close the computer sent stays the failure.
                assertFailsWith<RelayError.SocketClosed> { socket.receive() }
            } finally {
                socket.close()
            }
        }
    }

    @Test
    fun theUpgradeStopsAtARedirect() = runBlocking {
        MockWebServer().use { server ->
            server.enqueue(MockResponse().setResponseCode(302).setHeader("Location", "/moved"))
            server.enqueue(MockResponse().withWebSocketUpgrade(Echo()))
            assertFailsWith<IOException> {
                withTimeout(5_000) { OkHttpWebSocketOpener().open(server.request()) }
            }
            assertEquals(1, server.requestCount)
        }
    }
}
