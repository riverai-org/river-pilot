package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.yield
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate

/** Reconnecting over a real socket keeps every update the old connection accepted. */
class ReconnectTransportTest {
    private class Peer(val hosts: List<HostInfo>, val snapshot: Snapshot) : WebSocketListener() {
        val opened = CompletableDeferred<WebSocket>()
        val closed = CompletableDeferred<Throwable?>()

        override fun onOpen(webSocket: WebSocket, response: Response) {
            val listed = buildJsonObject {
                put("type", "hosts")
                put("hosts", hosts.toJson())
            }
            webSocket.send(listed.toString())
            opened.complete(webSocket)
        }

        override fun onMessage(webSocket: WebSocket, text: String) {
            val call = RiverPilotJson.parseToJsonElement(text).jsonObject
            val result =
                if (call.getValue("call").jsonPrimitive.content == "snapshot") {
                    FakeHost.result(call, snapshot.toJson())
                } else {
                    FakeHost.responder()(call)
                }
            result?.let { webSocket.send(it.toString()) }
        }

        override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
            closed.complete(null)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
            closed.complete(t)
        }
    }

    @Test
    fun aForegroundReconnectAppliesAnAcceptedDeletionToAnOfflinePeer() =
        verifyOfflinePeerDeletion(fresh = true)

    @Test
    fun aProbeAfterBufferOverflowAppliesAnAcceptedDeletionToAnOfflinePeer() =
        verifyOfflinePeerDeletion(fresh = false)

    private fun verifyOfflinePeerDeletion(fresh: Boolean) = runBlocking {
        val deletion = RuntimeEvent("threadDeleted", Fixtures.JANITOR, deleted = true)
        val old = Peer(Fixtures.hosts(), Fixtures.legacySnapshot())
        val replacement =
            Peer(
                old.hosts.filter { it.id == Fixtures.MAC },
                SnapshotReducer.apply(old.snapshot, deletion),
            )
        val certificate = HeldCertificate.Builder().addSubjectAlternativeName("localhost").build()
        val tls = HandshakeCertificates.Builder().heldCertificate(certificate).build()
        MockWebServer().use { server ->
            server.useHttps(tls.sslSocketFactory(), false)
            server.enqueue(MockResponse().withWebSocketUpgrade(old))
            server.enqueue(MockResponse().withWebSocketUpgrade(replacement))
            val dispatcher = Dispatchers.Default.limitedParallelism(1)
            val scope = CoroutineScope(SupervisorJob() + dispatcher)
            val url = server.url("/client").toString().replace("https://", "wss://")
            val timing = RelayTiming(firstBackoff = 1, pingEvery = 60_000)
            val relay =
                RelayClient(
                    url,
                    OkHttpWebSocketOpener(certificatePin = Direct.pin(certificate.certificate)),
                    dispatcher,
                    timing,
                )
            val store = ThreadStore(relay, scope, dispatcher, prefetchLimit = 0)
            try {
                withTimeout(10_000) {
                    withContext(dispatcher) {
                        relay.start()
                        while (store.hosts.value.isEmpty()) store.apply(relay.updates.receive())
                    }
                    store.hosts.first { it.size == 2 && it.all(HostState::hasCurrentSnapshot) }
                    assertNotNull(store.host(Fixtures.MINI)?.thread(Fixtures.JANITOR))

                    // Stall the store and put the deletion beyond the decoded update buffer.
                    val socket = old.opened.await()
                    val change = FakeHost.event(JsonObject(emptyMap()), event = "river-pilot-changed")
                    repeat(24) { assertTrue(socket.send(change.toString())) }
                    assertTrue(socket.send(FakeHost.event(deletion.toJson().jsonObject).toString()))
                    if (fresh) {
                        // The close handshake proves OkHttp read the deletion before reconnect.
                        assertTrue(socket.close(1000, "finished"))
                        assertNull(old.closed.await())
                    } else {
                        // Overflow the receive buffer after the deletion, then probe the failed
                        // socket.
                        val padding = FakeHost.event(JsonObject(emptyMap()), event = "ignored")
                        repeat(300) { socket.send(padding.toString()) }
                        assertNotNull(old.closed.await())
                    }
                    withContext(dispatcher) {
                        assertEquals(fresh, relay.reconnectNow(fresh))
                        // Let a requested probe observe the failure before the consumer resumes.
                        yield()
                        store.start()
                    }

                    store.hosts.first { hosts ->
                        hosts.any {
                            it.id == Fixtures.MAC && it.syncGeneration == 2 && it.hasCurrentSnapshot
                        }
                    }
                    assertTrue(
                        store.isDeleted(Fixtures.JANITOR),
                        "the phone must apply the deletion the old socket accepted",
                    )
                    val offline = assertNotNull(store.host(Fixtures.MINI))
                    assertFalse(offline.online)
                    assertNull(offline.thread(Fixtures.JANITOR))
                    assertEquals(24, store.dashboardRevision.value)
                    assertEquals(2, server.requestCount)
                }
            } finally {
                scope.cancel()
                relay.close()
            }
        }
    }
}
