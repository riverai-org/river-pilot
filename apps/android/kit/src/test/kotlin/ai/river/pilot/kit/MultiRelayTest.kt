package ai.river.pilot.kit

import java.io.IOException
import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import org.junit.Rule
import org.junit.rules.TemporaryFolder

class MultiRelayTest {
    @get:Rule val temporary = TemporaryFolder()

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
    private val pairingA = DirectPairing(null, epA, "host-a", "MacBook", "dev-a")
    private val pairingB = DirectPairing(null, epB, "host-b", "Fedora", "dev-b")

    private class FakeConn(
        private val onCall: ((host: String, id: Long, name: String) -> String?)? = null
    ) : WebSocketConnection {
        val incoming = Channel<String>(Channel.UNLIMITED)
        val sent = mutableListOf<String>()
        var closed = false

        override val keepsItselfAlive: Boolean = true

        override suspend fun send(text: String) {
            synchronized(sent) { sent.add(text) }
            val obj = RiverPilotJson.parseToJsonElement(text).jsonObject
            val host = obj["host"]?.jsonPrimitive?.content ?: return
            val id = obj["id"]?.jsonPrimitive?.long ?: return
            val call = obj["call"]?.jsonPrimitive?.content ?: return
            onCall?.invoke(host, id, call)?.let { incoming.trySend(it) }
        }

        override suspend fun receive(): String =
            incoming.receiveCatching().getOrNull() ?: throw IOException("socket closed")

        override suspend fun ping() = Unit

        override fun close() {
            closed = true
            incoming.close()
        }
    }

    private fun hostsFrame(vararg hosts: Pair<String, String>): String {
        val items =
            hosts.joinToString(",") { (id, name) ->
                """{"id":"$id","name":"$name","protocol":1,"version":"1.0"}"""
            }
        return """{"type":"hosts","hosts":[$items]}"""
    }

    private fun resultFrame(host: String, id: Long, tag: String): String =
        """{"type":"result","host":"$host","id":$id,"result":{"from":"$tag"}}"""

    private fun eventFrame(host: String, seq: Int): String =
        """{"type":"event","host":"$host","event":"custom","payload":{"seq":$seq}}"""

    private fun timing() =
        RelayTiming(
            connectTimeout = 2_000,
            firstBackoff = 50,
            maxBackoff = 100,
            pingEvery = 60_000,
            pongTimeout = 10_000,
            stableConnection = 60_000,
        )

    private fun uploadSocket() =
        ScriptedSocket().apply {
            responder = { frame ->
                when (frame.getValue("call").jsonPrimitive.content) {
                    "snapshot" -> FakeHost.result(frame, Fixtures.snapshotJson())
                    "save_attachment" -> null
                    else -> FakeHost.responder()(frame)
                }
            }
        }

    private fun ScriptedSocket.uploads() =
        calls("save_attachment").map { it.getValue("host").jsonPrimitive.content }

    private fun ScriptedSocket.confirmUpload() {
        val frame = calls("save_attachment").last()
        val name = frame.getValue("args").jsonObject.getValue("name").jsonPrimitive.content
        deliver(FakeHost.result(frame, Attachment("/data/$name", name, "text/plain").toJson()))
    }

    private suspend fun TestScope.withUploadRoutes(
        test: suspend (ThreadStore, ScriptedSocket, ScriptedSocket, ScriptedSocket) -> Unit
    ) {
        val a = uploadSocket()
        val b = uploadSocket()
        val replacement = uploadSocket()
        val socketsA = ArrayDeque(listOf(a, replacement))
        val dispatcher = StandardTestDispatcher(testScheduler)
        val relay =
            MultiRelay(
                url = "wss://river-pilot.invalid/client",
                initialPairings = listOf(pairingA, pairingB),
                routes = { address ->
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (String) -> Unit,
                        ) =
                            if (address == epA) Admission(socketsA.removeFirst(), pairingA)
                            else Admission(b, pairingB)
                    }
                },
                dispatcher = dispatcher,
            )
        val store = ThreadStore(relay, backgroundScope, dispatcher, prefetchLimit = 0)
        try {
            store.start()
            a.deliver(hostsFrame("host-a" to "MacBook", "proxy" to "Linked"))
            b.deliver(hostsFrame("host-b" to "Fedora"))
            runCurrent()
            test(store, a, b, replacement)
        } finally {
            relay.close()
        }
    }

    @Test
    fun uploadDeadlineReplacesOnlyTheStalledSocketAndItsProxyWaitsForTheNewSnapshot() = runTest {
        withUploadRoutes { store, a, b, replacement ->
            fun save(host: String) = async {
                store.saveAttachment(host, host, "text/plain", byteArrayOf(1))
            }
            val stalled = save("host-a")
            val queued = save("proxy")
            runCurrent()
            stalled.cancel()
            advanceTimeBy(1_000)
            val other = save("host-b")
            runCurrent()
            assertEquals(listOf("host-a"), a.uploads())
            assertEquals(listOf("host-b"), b.uploads())
            advanceTimeBy(RelayClient.ATTACHMENT_TIMEOUT_MS - 1_000)
            runCurrent()
            assertTrue(a.closed && queued.isActive && replacement.uploads().isEmpty())
            assertFalse(b.closed)
            b.confirmUpload()
            replacement.deliver(hostsFrame("host-a" to "MacBook", "proxy" to "Linked"))
            runCurrent()
            assertEquals("host-b", other.await().name)
            assertEquals(listOf("proxy"), replacement.uploads())
            replacement.confirmUpload()
            assertEquals("proxy", queued.await().name)
        }
    }

    @Test
    fun queuedUploadRechecksTheProxyRouteEvenWhenTheOldHubRemainsOpen() = runTest {
        withUploadRoutes { store, a, b, _ ->
            val direct = async {
                store.saveAttachment("host-a", "direct", "text/plain", byteArrayOf(1))
            }
            val queued = async {
                store.saveAttachment("proxy", "linked", "text/plain", byteArrayOf(2))
            }
            runCurrent()
            assertEquals(listOf("host-a"), a.uploads())
            b.deliver(hostsFrame("host-b" to "Fedora", "proxy" to "Linked"))
            a.deliver(hostsFrame("host-a" to "MacBook"))
            runCurrent()
            a.confirmUpload()
            runCurrent()
            assertEquals("direct", direct.await().name)
            assertEquals(listOf("host-a"), a.uploads())
            assertEquals(listOf("proxy"), b.uploads())
            b.confirmUpload()
            assertEquals("linked", queued.await().name)
        }
    }

    @Test
    fun aRemovalFollowedImmediatelyByAnUploadAckCannotBeatTheRouteCollector() = runTest {
        withUploadRoutes { store, a, b, _ ->
            val saved = async {
                runCatching { store.saveAttachment("proxy", "file", "text/plain", byteArrayOf(1)) }
            }
            runCurrent()
            a.deliver(hostsFrame("host-a" to "MacBook"))
            a.confirmUpload()
            runCurrent()
            assertTrue(saved.await().exceptionOrNull() is RelayError.ConnectionLost)
            assertEquals(listOf("proxy"), a.uploads())
            assertTrue(b.uploads().isEmpty())
        }
    }

    @Test
    fun anAwayProxyCannotReviveAnAdmittedUploadOrReleaseItsSlotBeforeTheAck() = runTest {
        withUploadRoutes { store, a, _, _ ->
            val saved = async {
                runCatching { store.saveAttachment("proxy", "file", "text/plain", byteArrayOf(1)) }
            }
            val queued = async {
                store.saveAttachment("host-a", "next", "text/plain", byteArrayOf(2))
            }
            runCurrent()
            a.deliver(
                """{"type":"hosts","hosts":[{"id":"host-a","name":"MacBook","protocol":1,"version":"1.0"},
                {"id":"proxy","name":"Linked","protocol":1,"version":"1.0","online":false}]}"""
            )
            a.deliver(hostsFrame("host-a" to "MacBook", "proxy" to "Linked"))
            runCurrent()
            assertTrue(saved.isActive)
            assertEquals(listOf("proxy"), a.uploads())
            a.confirmUpload()
            runCurrent()
            assertTrue(saved.await().exceptionOrNull() is RelayError.ConnectionLost)
            assertEquals(listOf("proxy", "host-a"), a.uploads())
            a.confirmUpload()
            assertEquals("next", queued.await().name)
        }
    }

    @Test
    fun aLateAnswerFromTheFormerProxyCannotAttachAPathOrReplayTheUpload() = runTest {
        withUploadRoutes { store, a, b, _ ->
            val admitted = async {
                runCatching {
                    store.saveAttachment("proxy", "linked", "text/plain", byteArrayOf(2))
                }
            }
            runCurrent()
            assertEquals(listOf("proxy"), a.uploads())
            b.deliver(hostsFrame("host-b" to "Fedora", "proxy" to "Linked"))
            a.deliver(hostsFrame("host-a" to "MacBook"))
            runCurrent()
            a.confirmUpload()
            runCurrent()
            assertTrue(admitted.await().exceptionOrNull() is RelayError.ConnectionLost)
            assertTrue(b.uploads().isEmpty())
        }
    }

    @Test
    fun connectsTwoComputersSimultaneouslyRoutesCallsAndIsolatesDisconnects() = runBlocking {
        val connA = FakeConn { host, id, _ -> resultFrame(host, id, "A") }
        val connB = FakeConn { host, id, _ -> resultFrame(host, id, "B") }
        val bFails = AtomicInteger(0)

        val relay =
            MultiRelay(
                url = "wss://river-pilot.invalid/client",
                initialPairings = listOf(pairingA, pairingB),
                routes = { addr ->
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission =
                            when (addr) {
                                epA -> Admission(connA, pairingA)
                                epB ->
                                    if (bFails.get() > 0) throw RelayError.NoPath("host B offline")
                                    else Admission(connB, pairingB)
                                else -> error("unexpected $addr")
                            }
                    }
                },
                dispatcher = Dispatchers.Default.limitedParallelism(1),
                timing = timing(),
            )
        try {
            relay.start()
            connA.incoming.trySend(hostsFrame("host-a" to "MacBook"))
            connB.incoming.trySend(hostsFrame("host-b" to "Fedora"))

            // Wait for aggregate Open and both hosts advertised.
            withTimeout(5_000) {
                var sawOpen = false
                var sawBoth = false
                while (!sawOpen || !sawBoth) {
                    when (val update = relay.updates.receive()) {
                        is RelayUpdate.State ->
                            if (update.state == ConnectionState.Open) sawOpen = true
                        is RelayUpdate.Hosts ->
                            if (update.hosts.map { it.id }.toSet() == setOf("host-a", "host-b")) {
                                sawBoth = true
                            }
                        is RelayUpdate.Event -> Unit
                    }
                }
            }

            // Calls route to the right computer.
            val resA = relay.call("host-a", "ping", JsonObject(emptyMap()))
            val resB = relay.call("host-b", "ping", JsonObject(emptyMap()))
            assertEquals("A", resA.jsonObject["from"]?.jsonPrimitive?.content)
            assertEquals("B", resB.jsonObject["from"]?.jsonPrimitive?.content)

            // Drop computer B: computer A stays Open and only B leaves the merged hosts list.
            bFails.set(1)
            connB.close()

            withTimeout(5_000) {
                while (true) {
                    val update = relay.updates.receive()
                    if (update is RelayUpdate.State) {
                        assertEquals(
                            ConnectionState.Open,
                            update.state,
                            "Dropping B must not send aggregate Offline while A is Open",
                        )
                    }
                    if (
                        update is RelayUpdate.Hosts &&
                            update.hosts.map { it.id } == listOf("host-a")
                    ) {
                        break
                    }
                }
            }

            // Computer A still answers calls while B fails with NotConnected.
            val stillA = relay.call("host-a", "ping", JsonObject(emptyMap()))
            assertEquals("A", stillA.jsonObject["from"]?.jsonPrimitive?.content)
            assertFailsWith<RelayError.NotConnected> { relay.call("host-b", "ping") }
            assertEquals(ConnectionState.Open, relay.hostConnections.value["host-a"])
            assertTrue(relay.hostConnections.value["host-b"] != ConnectionState.Open)
        } finally {
            relay.close()
        }
    }

    @Test
    fun directPairingTakesPriorityOverLinkedCopyAndDeduplicatesEvents() = runBlocking {
        val connA = FakeConn { host, id, _ -> resultFrame(host, id, "direct-A") }
        val connB = FakeConn { host, id, _ -> resultFrame(host, id, "proxy-B") }

        val relay =
            MultiRelay(
                url = "wss://river-pilot.invalid/client",
                initialPairings = listOf(pairingA, pairingB),
                routes = { addr ->
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission =
                            when (addr) {
                                epA -> Admission(connA, pairingA)
                                epB -> Admission(connB, pairingB)
                                else -> error("unexpected $addr")
                            }
                    }
                },
                dispatcher = Dispatchers.Default.limitedParallelism(1),
                timing = timing(),
            )
        try {
            relay.start()
            // Both A and B report both hosts (e.g. A and B are also host-linked to each other).
            connB.incoming.trySend(hostsFrame("host-b" to "Fedora", "host-a" to "MacBook (linked)"))
            connA.incoming.trySend(hostsFrame("host-a" to "MacBook", "host-b" to "Fedora (linked)"))

            withTimeout(5_000) {
                while (true) {
                    val update = relay.updates.receive()
                    if (update is RelayUpdate.Hosts) {
                        val map = update.hosts.associate { it.id to it.name }
                        if (map == mapOf("host-a" to "MacBook", "host-b" to "Fedora")) break
                    }
                }
            }

            // Call to host-a goes to direct A, not proxy B.
            val resA = relay.call("host-a", "ping")
            assertEquals("direct-A", resA.jsonObject["from"]?.jsonPrimitive?.content)

            // Duplicate event for host-a from proxy B is dropped; direct event from A is forwarded.
            connB.incoming.trySend(eventFrame("host-a", 1))
            connA.incoming.trySend(eventFrame("host-a", 2))
            val received =
                withTimeout(5_000) {
                    while (true) {
                        val update = relay.updates.receive()
                        if (update is RelayUpdate.Event && update.host == "host-a")
                            return@withTimeout update
                    }
                    error("unreachable")
                }
            assertEquals(2L, received.payload.jsonObject["seq"]?.jsonPrimitive?.long)
        } finally {
            relay.close()
        }
    }

    @Test
    fun pairingSecondComputerPromotesWithoutDroppingFirstAndRemovingOneKeepsOther() = runBlocking {
        val connA = FakeConn { host, id, _ -> resultFrame(host, id, "A") }
        val connB = FakeConn { host, id, _ -> resultFrame(host, id, "B") }
        val allowB = CompletableDeferred<Admission>()
        val pairingLinkB = PairingLink(epB, ByteArray(32) { 5 }.base64Url(), "host-b", "Fedora")
        val pairedEvents = Channel<DirectPairing>(Channel.UNLIMITED)

        val relay =
            MultiRelay(
                url = "wss://river-pilot.invalid/client",
                initialPairings = listOf(pairingA),
                routes = { addr ->
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission =
                            when (addr) {
                                epA -> Admission(connA, pairingA)
                                epB -> {
                                    if (claim != null) {
                                        confirm("123456")
                                        allowB.await()
                                    } else {
                                        Admission(connB, pairingB)
                                    }
                                }
                                else -> error("unexpected $addr")
                            }
                    }
                },
                dispatcher = Dispatchers.Default.limitedParallelism(1),
                timing = timing(),
                onPairingEvent = { _, _, event, _, _ ->
                    if (event is DirectLink.Event.Paired) pairedEvents.trySend(event.pairing)
                },
            )
        try {
            relay.start()
            connA.incoming.trySend(hostsFrame("host-a" to "MacBook"))
            withTimeout(5_000) {
                while (true) {
                    val u = relay.updates.receive()
                    if (u is RelayUpdate.Hosts && u.hosts.map { it.id } == listOf("host-a")) break
                }
            }

            // Start pairing B while A stays connected and serving calls.
            relay.startPairing(1L, pairingLinkB, "Pixel")
            assertEquals(
                "A",
                relay.call("host-a", "ping").jsonObject["from"]?.jsonPrimitive?.content,
            )

            // Allow B and deliver B's hosts frame on the promoted connection.
            allowB.complete(Admission(connB, pairingB))
            assertEquals(pairingB, withTimeout(5_000) { pairedEvents.receive() })
            connB.incoming.trySend(hostsFrame("host-b" to "Fedora"))

            withTimeout(5_000) {
                while (true) {
                    val u = relay.updates.receive()
                    if (
                        u is RelayUpdate.Hosts &&
                            u.hosts.map { it.id }.toSet() == setOf("host-a", "host-b")
                    ) {
                        break
                    }
                }
            }
            assertFalse(connA.closed)
            assertEquals(
                "B",
                relay.call("host-b", "ping").jsonObject["from"]?.jsonPrimitive?.content,
            )

            // Forget A: B remains connected and advertised.
            relay.removePairing("host-a")
            withTimeout(5_000) {
                while (true) {
                    val u = relay.updates.receive()
                    if (u is RelayUpdate.Hosts && u.hosts.map { it.id } == listOf("host-b")) break
                }
            }
            assertTrue(connA.closed)
            assertFalse(connB.closed)
            assertEquals(
                "B",
                relay.call("host-b", "ping").jsonObject["from"]?.jsonPrimitive?.content,
            )
        } finally {
            relay.close()
        }
    }

    @Test
    fun deleteHostCacheRemovesOnlyTargetedHostSidebarAndThreads() {
        val dir = temporary.newFolder()
        val storage = PhoneStorage(dir, "wss://river-pilot.invalid/client")
        val snap =
            Snapshot(
                threads = emptyList(),
                items = emptyList(),
                queued = emptyList(),
                alerts = emptyMap(),
            )
        storage.saveSidebar(
            HostState("host-a", "MacBook", online = true, lastSeen = 10, snapshot = snap)
        )
        storage.saveSidebar(
            HostState("host-b", "Fedora", online = true, lastSeen = 20, snapshot = snap)
        )
        storage.saveConversation(
            ThreadKey("host-a", "t1"),
            TranscriptState(loaded = true)
                .withItems(
                    listOf(
                        Item(
                            id = "i1",
                            threadId = "t1",
                            kind = ItemKind.User,
                            text = "hi",
                            state = ItemState.Complete,
                        )
                    )
                ),
        )
        storage.saveConversation(
            ThreadKey("host-b", "t2"),
            TranscriptState(loaded = true)
                .withItems(
                    listOf(
                        Item(
                            id = "i2",
                            threadId = "t2",
                            kind = ItemKind.User,
                            text = "hello",
                            state = ItemState.Complete,
                        )
                    )
                ),
        )

        storage.deleteHostCache("host-a")

        val restored = storage.readCache()
        assertEquals(listOf("host-b"), restored.hosts.map { it.id })
        assertEquals(setOf(ThreadKey("host-b", "t2")), restored.transcripts.keys)
    }

    @Test
    fun suspendedSlotReconnectsAfterPauseAndResume() = runBlocking {
        val attempts = AtomicInteger(0)
        val allowOpen = AtomicInteger(0)
        val connA = FakeConn { host, id, _ -> resultFrame(host, id, "A") }

        val relay =
            MultiRelay(
                url = "wss://river-pilot.invalid/client",
                initialPairings = listOf(pairingA),
                routes = {
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission {
                            attempts.incrementAndGet()
                            if (allowOpen.get() == 0) {
                                throw DirectRefusal(Direct.CLOSE_OFF, "", "phones off")
                            }
                            return Admission(connA, pairingA)
                        }
                    }
                },
                dispatcher = Dispatchers.Default.limitedParallelism(1),
                timing = timing(),
            )
        try {
            relay.start()
            withTimeout(5_000) {
                while (relay.slotStates.value["host-a"]?.suspended != true) {
                    relay.updates.tryReceive()
                    kotlinx.coroutines.delay(10)
                }
            }
            assertEquals(1, attempts.get())

            // Background pause closes the client, then foreground resume must clear suspension and
            // reconnect.
            assertTrue(relay.pause())
            allowOpen.set(1)
            connA.incoming.trySend(hostsFrame("host-a" to "MacBook"))
            relay.resume(fresh = true)

            withTimeout(5_000) {
                while (true) {
                    val u = relay.updates.receive()
                    if (u is RelayUpdate.Hosts && u.hosts.map { it.id } == listOf("host-a")) break
                }
            }
            assertTrue(attempts.get() >= 2, "Expected reconnect attempt after pause/resume")
            assertFalse(relay.slotStates.value["host-a"]?.suspended == true)
        } finally {
            relay.close()
        }
    }

    @Test
    fun directToProxyFailoverEmitsRemovalAndReaddBoundaryForAffectedHostOnly() = runBlocking {
        val connA = FakeConn { host, id, _ -> resultFrame(host, id, "direct-A") }
        val connB = FakeConn { host, id, _ -> resultFrame(host, id, "proxy-B") }
        val aOffline = AtomicInteger(0)

        val relay =
            MultiRelay(
                url = "wss://river-pilot.invalid/client",
                initialPairings = listOf(pairingA, pairingB),
                routes = { addr ->
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission =
                            when (addr) {
                                epA ->
                                    if (aOffline.get() > 0) throw RelayError.NoPath("A down")
                                    else Admission(connA, pairingA)
                                epB -> Admission(connB, pairingB)
                                else -> error("unexpected $addr")
                            }
                    }
                },
                dispatcher = Dispatchers.Default.limitedParallelism(1),
                timing = timing(),
            )
        try {
            relay.start()
            connA.incoming.trySend(hostsFrame("host-a" to "MacBook"))
            connB.incoming.trySend(hostsFrame("host-b" to "Fedora", "host-a" to "MacBook"))

            withTimeout(5_000) {
                while (true) {
                    val u = relay.updates.receive()
                    if (
                        u is RelayUpdate.Hosts &&
                            u.hosts.map { it.id }.toSet() == setOf("host-a", "host-b")
                    ) {
                        break
                    }
                }
            }
            assertEquals(
                "direct-A",
                relay.call("host-a", "ping").jsonObject["from"]?.jsonPrimitive?.content,
            )

            val direct = checkNotNull(relay.openFor("host-a"))
            val other = checkNotNull(relay.openFor("host-b"))
            val aggregate = relay.openUpdate
            // Drop A's direct connection: A stays advertised through B's proxy, so MultiRelay must
            // emit a boundary without host-a (keeping host-b intact) followed by host-a re-added on
            // B.
            aOffline.set(1)
            connA.close()

            val hostSnapshots = mutableListOf<List<String>>()
            withTimeout(5_000) {
                while (hostSnapshots.size < 2) {
                    val u = relay.updates.receive()
                    if (u is RelayUpdate.Hosts) hostSnapshots.add(u.hosts.map { it.id })
                }
            }
            assertEquals(listOf("host-b"), hostSnapshots[0])
            assertEquals(setOf("host-a", "host-b"), hostSnapshots[1].toSet())
            assertTrue(aggregate === relay.openUpdate)
            assertTrue(other === relay.openFor("host-b"))
            assertTrue(direct !== relay.openFor("host-a"))
            assertFailsWith<RelayError.NotConnected> {
                relay.callOn("host-a", "command", on = direct)
            }
            assertEquals(
                "proxy-B",
                relay.call("host-a", "ping").jsonObject["from"]?.jsonPrimitive?.content,
            )
            // Routed host-a stays Open through B even while its direct slot reports Offline.
            withTimeout(5_000) {
                while (relay.slotStates.value["host-a"]?.state !is ConnectionState.Offline) {
                    kotlinx.coroutines.delay(10)
                }
            }
            assertEquals(ConnectionState.Open, relay.hostConnections.value["host-a"])
        } finally {
            relay.close()
        }
    }

    /**
     * A connection whose [seal] lets buffered frames drain through [receive] before ending, whereas
     * [close] discards them — matching [OkHttpWebSocketConnection].
     */
    private class SealableConn(
        private val onCall: ((host: String, id: Long, name: String) -> String?)? = null
    ) : WebSocketConnection {
        val incoming = Channel<String>(Channel.UNLIMITED)
        @Volatile var sealed = false
        @Volatile var closed = false
        @Volatile var onSeal: (() -> Unit)? = null

        override val keepsItselfAlive: Boolean = true

        override suspend fun send(text: String) {
            val obj = RiverPilotJson.parseToJsonElement(text).jsonObject
            val host = obj["host"]?.jsonPrimitive?.content ?: return
            val id = obj["id"]?.jsonPrimitive?.long ?: return
            val call = obj["call"]?.jsonPrimitive?.content ?: return
            onCall?.invoke(host, id, call)?.let { incoming.trySend(it) }
        }

        override suspend fun receive(): String =
            incoming.receiveCatching().getOrNull() ?: throw IOException("socket closed")

        override suspend fun ping() = Unit

        override fun seal() {
            sealed = true
            onSeal?.invoke()
            incoming.close()
        }

        override fun close() {
            closed = true
            // Discard any unread frames on abrupt close.
            while (incoming.tryReceive().isSuccess) continue
            incoming.close()
        }
    }

    @Test
    fun pauseSealsAndDrainsBufferedDeletionEventsIntoThreadStore() = runBlocking {
        val snapshotResult =
            """{"threads":[{"id":"t-del","title":"Delete me","cwd":"/tmp","model":"m","placement":"active","position":0,"status":"idle","unread":false}],"items":[],"queued":[],"alerts":{}}"""
        val connA = SealableConn { host, id, call ->
            if (call == "snapshot") {
                """{"type":"result","host":"$host","id":$id,"result":$snapshotResult}"""
            } else {
                null
            }
        }
        val relay =
            MultiRelay(
                url = "wss://river-pilot.invalid/client",
                initialPairings = listOf(pairingA),
                routes = {
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission = Admission(connA, pairingA)
                    }
                },
                dispatcher = Dispatchers.Default.limitedParallelism(1),
                timing = timing(),
            )
        val storeScope =
            kotlinx.coroutines.CoroutineScope(
                kotlinx.coroutines.SupervisorJob() + Dispatchers.Default.limitedParallelism(1)
            )
        val store = ThreadStore(relay, storeScope, Dispatchers.Default)
        try {
            store.start()
            connA.incoming.trySend(hostsFrame("host-a" to "MacBook"))
            withTimeout(5_000) {
                while (store.host("host-a")?.snapshot?.threadById("t-del") == null) {
                    kotlinx.coroutines.delay(10)
                }
            }

            // Enqueue a threadDeleted event right as seal() stops network I/O during pause().
            connA.onSeal = {
                connA.incoming.trySend(
                    """{"type":"event","host":"host-a","event":"river-pilot-event","payload":{"kind":"threadDeleted","threadId":"t-del","deleted":true}}"""
                )
            }
            assertTrue(relay.pause())
            assertTrue(connA.sealed)

            // ThreadStore must have drained and applied the deletion before disconnecting.
            withTimeout(5_000) {
                while (!store.isDeleted("t-del")) {
                    kotlinx.coroutines.delay(10)
                }
            }
            assertTrue(store.isDeleted("t-del"))
        } finally {
            relay.close()
            storeScope.cancel()
        }
    }

    @Test
    fun pauseDrainsAlreadyRetiringSocketBeforeClosing() = runBlocking {
        val snapshotResult =
            """{"threads":[{"id":"t-retire","title":"Retire me","cwd":"/tmp","model":"m","placement":"active","position":0,"status":"idle","unread":false}],"items":[],"queued":[],"alerts":{}}"""
        val releaseDrain = CompletableDeferred<Unit>()
        val retiringStarted = CompletableDeferred<Unit>()
        val firstConn =
            object : WebSocketConnection {
                val incoming = Channel<String>(Channel.UNLIMITED)
                @Volatile var closed = false
                @Volatile var sealed = false

                override val keepsItselfAlive: Boolean = true

                override suspend fun send(text: String) {
                    val obj = RiverPilotJson.parseToJsonElement(text).jsonObject
                    val host = obj["host"]?.jsonPrimitive?.content ?: return
                    val id = obj["id"]?.jsonPrimitive?.long ?: return
                    val call = obj["call"]?.jsonPrimitive?.content ?: return
                    if (call == "snapshot") {
                        incoming.trySend(
                            """{"type":"result","host":"$host","id":$id,"result":$snapshotResult}"""
                        )
                    }
                }

                override suspend fun receive(): String {
                    if (sealed) {
                        retiringStarted.complete(Unit)
                        releaseDrain.await()
                    }
                    return incoming.receiveCatching().getOrNull() ?: throw IOException("closed")
                }

                override suspend fun ping() = Unit

                override fun seal() {
                    sealed = true
                    incoming.trySend(
                        """{"type":"event","host":"host-a","event":"river-pilot-event","payload":{"kind":"threadDeleted","threadId":"t-retire","deleted":true}}"""
                    )
                    incoming.close()
                }

                override fun close() {
                    closed = true
                    while (incoming.tryReceive().isSuccess) continue
                    incoming.close()
                }
            }

        val relay =
            MultiRelay(
                url = "wss://river-pilot.invalid/client",
                initialPairings = listOf(pairingA),
                routes = {
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission = Admission(firstConn, pairingA)
                    }
                },
                dispatcher = Dispatchers.Default.limitedParallelism(1),
                timing = timing(),
            )
        val storeScope =
            kotlinx.coroutines.CoroutineScope(
                kotlinx.coroutines.SupervisorJob() + Dispatchers.Default.limitedParallelism(1)
            )
        val store = ThreadStore(relay, storeScope, Dispatchers.Default)
        try {
            store.start()
            firstConn.incoming.trySend(hostsFrame("host-a" to "MacBook"))
            withTimeout(5_000) {
                while (store.host("host-a")?.snapshot?.threadById("t-retire") == null) {
                    kotlinx.coroutines.delay(10)
                }
            }

            // Network switch retires firstConn while its reader is blocked draining accepted
            // frames.
            assertTrue(relay.networkSwitched())
            assertTrue(firstConn.sealed)

            // Pause fires while socket == null and retirement != null: must NOT close/discard
            // frames.
            val pauseJob = launch { relay.pause() }
            withTimeout(5_000) {
                // Ensure pause() reached drainAndClose while retirement is still active.
                kotlinx.coroutines.delay(50)
            }
            assertFalse(firstConn.closed)
            releaseDrain.complete(Unit)
            pauseJob.join()

            withTimeout(5_000) {
                while (!store.isDeleted("t-retire")) {
                    kotlinx.coroutines.delay(10)
                }
            }
            assertTrue(store.isDeleted("t-retire"))
        } finally {
            releaseDrain.complete(Unit)
            relay.close()
            storeScope.cancel()
        }
    }

    @Test
    fun resumeAwaitsInProgressPauseDrainEvenWhenPauseCallerIsCancelled() = runBlocking {
        val snapshotResult =
            """{"threads":[{"id":"t-fg","title":"Foreground race","cwd":"/tmp","model":"m","placement":"active","position":0,"status":"idle","unread":false}],"items":[],"queued":[],"alerts":{}}"""
        val releaseDrain = CompletableDeferred<Unit>()
        val drainEntered = CompletableDeferred<Unit>()
        val calls = AtomicInteger(0)
        val firstConn =
            object : WebSocketConnection {
                val incoming = Channel<String>(Channel.UNLIMITED)
                @Volatile var sealed = false

                override val keepsItselfAlive: Boolean = true

                override suspend fun send(text: String) {
                    val obj = RiverPilotJson.parseToJsonElement(text).jsonObject
                    val host = obj["host"]?.jsonPrimitive?.content ?: return
                    val id = obj["id"]?.jsonPrimitive?.long ?: return
                    val call = obj["call"]?.jsonPrimitive?.content ?: return
                    if (call == "snapshot") {
                        incoming.trySend(
                            """{"type":"result","host":"$host","id":$id,"result":$snapshotResult}"""
                        )
                    }
                }

                override suspend fun receive(): String {
                    if (sealed) {
                        drainEntered.complete(Unit)
                        releaseDrain.await()
                    }
                    return incoming.receiveCatching().getOrNull() ?: throw IOException("closed")
                }

                override suspend fun ping() = Unit

                override fun seal() {
                    sealed = true
                    incoming.trySend(
                        """{"type":"event","host":"host-a","event":"river-pilot-event","payload":{"kind":"threadDeleted","threadId":"t-fg","deleted":true}}"""
                    )
                    incoming.close()
                }

                override fun close() {
                    while (incoming.tryReceive().isSuccess) continue
                    incoming.close()
                }
            }
        val secondConn = FakeConn { host, id, call ->
            if (call == "snapshot") {
                """{"type":"result","host":"$host","id":$id,"result":$snapshotResult}"""
            } else {
                resultFrame(host, id, "resumed")
            }
        }

        val relay =
            MultiRelay(
                url = "wss://river-pilot.invalid/client",
                initialPairings = listOf(pairingA),
                routes = {
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission =
                            if (calls.getAndIncrement() == 0) Admission(firstConn, pairingA)
                            else Admission(secondConn, pairingA)
                    }
                },
                dispatcher = Dispatchers.Default.limitedParallelism(1),
                timing = timing(),
            )
        val storeScope =
            kotlinx.coroutines.CoroutineScope(
                kotlinx.coroutines.SupervisorJob() + Dispatchers.Default.limitedParallelism(1)
            )
        val store = ThreadStore(relay, storeScope, Dispatchers.Default)
        try {
            store.start()
            firstConn.incoming.trySend(hostsFrame("host-a" to "MacBook"))
            withTimeout(5_000) {
                while (store.host("host-a")?.snapshot?.threadById("t-fg") == null) {
                    kotlinx.coroutines.delay(10)
                }
            }

            // Start pause() and cancel its caller mid-drain (simulating foregrounded()), then call
            // resume().
            val pauseCaller = launch { relay.pause() }
            withTimeout(5_000) { drainEntered.await() }
            pauseCaller.cancel()
            val resumeJob = launch { relay.resume(fresh = true) }

            // Release the stalled drain: buffered deletion must reach ThreadStore before resume
            // reconnects.
            releaseDrain.complete(Unit)
            secondConn.incoming.trySend(hostsFrame("host-a" to "MacBook"))
            resumeJob.join()

            withTimeout(5_000) {
                while (!store.isDeleted("t-fg")) {
                    kotlinx.coroutines.delay(10)
                }
            }
            assertTrue(store.isDeleted("t-fg"))
            assertEquals(
                "resumed",
                withTimeout(5_000) {
                    while (relay.slotStates.value["host-a"]?.state != ConnectionState.Open) {
                        kotlinx.coroutines.delay(10)
                    }
                    relay.call("host-a", "ping").jsonObject["from"]?.jsonPrimitive?.content
                },
            )
        } finally {
            releaseDrain.complete(Unit)
            relay.close()
            storeScope.cancel()
        }
    }

    @Test
    fun overlappingHostChangesWithFullOutputBufferPublishFinalHostListInOrder() = runBlocking {
        val connA = FakeConn { host, id, _ -> resultFrame(host, id, "A") }
        val connB = FakeConn { host, id, _ -> resultFrame(host, id, "B") }
        val relay =
            MultiRelay(
                url = "wss://river-pilot.invalid/client",
                initialPairings = listOf(pairingA, pairingB),
                routes = { addr ->
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission =
                            when (addr) {
                                epA -> Admission(connA, pairingA)
                                epB -> Admission(connB, pairingB)
                                else -> error("unexpected $addr")
                            }
                    }
                },
                dispatcher = Dispatchers.Default.limitedParallelism(1),
                timing = timing(),
            )
        try {
            relay.start()
            // Start with B advertising both B, C, and proxied A so A is initially routed via B.
            connB.incoming.trySend(
                hostsFrame("host-b" to "Fedora", "host-c" to "Linked", "host-a" to "MacBook")
            )
            withTimeout(5_000) {
                while (true) {
                    val u = relay.updates.receive()
                    if (
                        u is RelayUpdate.Hosts &&
                            u.hosts.map { it.id }.toSet() == setOf("host-a", "host-b", "host-c")
                    ) {
                        break
                    }
                }
            }

            // Fill MultiRelay's 32-element output buffer plus RelayClient's 8-element channel so
            // the route transition's first channel.send is genuinely suspended on a full buffer.
            repeat(50) { i ->
                connB.incoming.trySend(
                    """{"type":"event","host":"host-b","event":"river-pilot-event","payload":{"kind":"ping","n":$i}}"""
                )
            }
            withTimeout(5_000) {
                var stable = 0
                var lastLeft = -1
                while (stable < 3) {
                    kotlinx.coroutines.delay(15)
                    val remaining = if (connB.incoming.isEmpty) 0 else 1
                    if (remaining == lastLeft && remaining > 0) stable += 1 else stable = 0
                    lastLeft = remaining
                }
            }
            // Trigger A switching proxy->direct (2-step boundary) while the buffer is full, then
            // trigger B dropping C concurrently so it queues behind hostPublishMutex.
            connA.incoming.trySend(hostsFrame("host-a" to "MacBook"))
            withTimeout(5_000) { while (!connA.incoming.isEmpty) kotlinx.coroutines.delay(5) }
            connB.incoming.trySend(hostsFrame("host-b" to "Fedora", "host-a" to "MacBook"))

            // Drain all updates and verify the final published host list excludes host-c.
            var lastHosts: Set<String> = emptySet()
            withTimeout(5_000) {
                while (true) {
                    val u = relay.updates.receive()
                    if (u is RelayUpdate.Hosts) {
                        lastHosts = u.hosts.map { it.id }.toSet()
                        if (lastHosts == setOf("host-a", "host-b")) break
                    }
                }
            }
            // Allow any straggling queued host updates to arrive and verify C never reappears.
            kotlinx.coroutines.delay(50)
            while (true) {
                val u = relay.updates.tryReceive().getOrNull() ?: break
                if (u is RelayUpdate.Hosts) lastHosts = u.hosts.map { it.id }.toSet()
            }
            assertEquals(setOf("host-a", "host-b"), lastHosts)
        } finally {
            relay.close()
        }
    }

    @Test
    fun repairingSameComputerDrainsBufferedDeletionFromOldSlotBeforePromotingReplacement() =
        runBlocking {
            val snapshotResult =
                """{"threads":[{"id":"t-repair","title":"Delete during re-pair","cwd":"/tmp","model":"m","placement":"active","position":0,"status":"idle","unread":false}],"items":[],"queued":[],"alerts":{}}"""
            val oldConn = SealableConn { host, id, call ->
                if (call == "snapshot") {
                    """{"type":"result","host":"$host","id":$id,"result":$snapshotResult}"""
                } else {
                    null
                }
            }
            val newConn = FakeConn { host, id, call ->
                if (call == "snapshot") {
                    """{"type":"result","host":"$host","id":$id,"result":$snapshotResult}"""
                } else {
                    resultFrame(host, id, "new-A")
                }
            }
            val replacement = pairingA.copy(iroh = epA.copy(addrs = listOf("192.0.2.88:7842")))
            val linkA = PairingLink(epA, ByteArray(32) { 11 }.base64Url(), "host-a", "MacBook")

            val relay =
                MultiRelay(
                    url = "wss://river-pilot.invalid/client",
                    initialPairings = listOf(pairingA),
                    routes = {
                        object : DirectRoute {
                            override val hasConnectDeadline = false

                            override suspend fun admit(
                                request: RelayRequest,
                                claim: PairingClaim?,
                                confirm: (digits: String) -> Unit,
                            ): Admission =
                                if (claim != null) Admission(newConn, replacement)
                                else Admission(oldConn, pairingA)
                        }
                    },
                    dispatcher = Dispatchers.Default.limitedParallelism(1),
                    timing = timing(),
                )
            val storeScope =
                kotlinx.coroutines.CoroutineScope(
                    kotlinx.coroutines.SupervisorJob() + Dispatchers.Default.limitedParallelism(1)
                )
            val store = ThreadStore(relay, storeScope, Dispatchers.Default)
            try {
                store.start()
                oldConn.incoming.trySend(hostsFrame("host-a" to "MacBook"))
                withTimeout(5_000) {
                    while (store.host("host-a")?.snapshot?.threadById("t-repair") == null) {
                        kotlinx.coroutines.delay(10)
                    }
                }

                // Buffer a deletion on the old connection right as seal() fires during re-pair.
                oldConn.onSeal = {
                    oldConn.incoming.trySend(
                        """{"type":"event","host":"host-a","event":"river-pilot-event","payload":{"kind":"threadDeleted","threadId":"t-repair","deleted":true}}"""
                    )
                }
                newConn.incoming.trySend(hostsFrame("host-a" to "MacBook"))
                relay.startPairing(1L, linkA, "Pixel")

                withTimeout(5_000) {
                    while (!store.isDeleted("t-repair")) {
                        kotlinx.coroutines.delay(10)
                    }
                }
                assertTrue(oldConn.sealed)
                assertTrue(store.isDeleted("t-repair"))
            } finally {
                relay.close()
                storeScope.cancel()
            }
        }

    @Test
    fun proxyDeletionEventDuringDirectToProxyFailoverIsSerializedAfterReaddInThreadStore() =
        runBlocking {
            val snapshotResult =
                """{"threads":[{"id":"t-failover","title":"Keep deletion","cwd":"/tmp","model":"m","placement":"active","position":0,"status":"idle","unread":false}],"items":[],"queued":[],"alerts":{}}"""
            val connA = FakeConn { host, id, call ->
                if (call == "snapshot") {
                    """{"type":"result","host":"$host","id":$id,"result":$snapshotResult}"""
                } else {
                    null
                }
            }
            val connB = FakeConn { host, id, call ->
                if (call == "snapshot") {
                    """{"type":"result","host":"$host","id":$id,"result":$snapshotResult}"""
                } else {
                    null
                }
            }
            val aOffline = AtomicInteger(0)

            val relay =
                MultiRelay(
                    url = "wss://river-pilot.invalid/client",
                    initialPairings = listOf(pairingA, pairingB),
                    routes = { addr ->
                        object : DirectRoute {
                            override val hasConnectDeadline = false

                            override suspend fun admit(
                                request: RelayRequest,
                                claim: PairingClaim?,
                                confirm: (digits: String) -> Unit,
                            ): Admission =
                                when (addr) {
                                    epA ->
                                        if (aOffline.get() > 0) throw RelayError.NoPath("A down")
                                        else Admission(connA, pairingA)
                                    epB -> Admission(connB, pairingB)
                                    else -> error("unexpected $addr")
                                }
                        }
                    },
                    dispatcher = Dispatchers.Default.limitedParallelism(1),
                    timing = timing(),
                )
            val storeScope =
                kotlinx.coroutines.CoroutineScope(
                    kotlinx.coroutines.SupervisorJob() + Dispatchers.Default.limitedParallelism(1)
                )
            val store = ThreadStore(relay, storeScope, Dispatchers.Default)
            try {
                // Start relay before ThreadStore consumes so we can saturate the output channel
                // during direct->proxy failover and prove proxy B's deletion event arrives AFTER
                // host-a's re-add boundary (never dropped between removal and re-add).
                relay.start()
                connA.incoming.trySend(hostsFrame("host-a" to "MacBook"))
                connB.incoming.trySend(hostsFrame("host-b" to "Fedora", "host-a" to "MacBook"))
                withTimeout(5_000) {
                    while (!connA.incoming.isEmpty || !connB.incoming.isEmpty) {
                        kotlinx.coroutines.delay(5)
                    }
                }
                // Saturate MultiRelay.channel with 50 frames from B so the 2-step failover
                // suspends.
                repeat(50) { i ->
                    connB.incoming.trySend(
                        """{"type":"event","host":"host-b","event":"river-pilot-event","payload":{"kind":"ping","n":$i}}"""
                    )
                }
                withTimeout(5_000) {
                    var stable = 0
                    while (stable < 3) {
                        kotlinx.coroutines.delay(15)
                        if (!connB.incoming.isEmpty) stable += 1 else stable = 0
                    }
                }

                // Drop A's direct link (direct->proxy boundary) while B concurrently sends a
                // threadDeleted event for host-a.
                aOffline.set(1)
                connA.close()
                connB.incoming.trySend(
                    """{"type":"event","host":"host-a","event":"river-pilot-event","payload":{"kind":"threadDeleted","threadId":"t-failover","deleted":true}}"""
                )

                // Now attach ThreadStore to consume the serialized stream.
                store.start()
                withTimeout(5_000) {
                    while (!store.isDeleted("t-failover")) {
                        kotlinx.coroutines.delay(10)
                    }
                }
                assertTrue(store.isDeleted("t-failover"))
            } finally {
                relay.close()
                storeScope.cancel()
            }
        }

    @Test
    fun slotRetryingStaysSetAcrossBackgroundRetryAndClearsOnOpenOrReconnect(): Unit = runBlocking {
        val attempts = AtomicInteger(0)
        val secondDialEntered = CompletableDeferred<Unit>()
        val releaseSecondDial = CompletableDeferred<Unit>()
        val thirdDialEntered = CompletableDeferred<Unit>()
        val releaseThirdDial = CompletableDeferred<Unit>()
        val connA = FakeConn()
        val relay =
            MultiRelay(
                url = "wss://river-pilot.invalid/client",
                initialPairings = listOf(pairingA),
                routes = {
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission =
                            when (attempts.incrementAndGet()) {
                                1 -> throw IOException("laptop closed")
                                2 -> {
                                    secondDialEntered.complete(Unit)
                                    releaseSecondDial.await()
                                    throw IOException("still closed")
                                }
                                else -> {
                                    thirdDialEntered.complete(Unit)
                                    releaseThirdDial.await()
                                    Admission(connA, pairingA)
                                }
                            }
                    }
                },
                dispatcher = Dispatchers.Default.limitedParallelism(1),
                timing = timing().copy(firstBackoff = 250, maxBackoff = 250),
            )
        try {
            assertEquals(false, relay.slotStates.value["host-a"]?.retrying)
            relay.start()

            // First dial fails -> Offline with retrying == true; automatic retry enters Connecting
            // while keeping retrying == true so SyncBanner never oscillates back to a spinner.
            withTimeout(5_000) {
                while (relay.slotStates.value["host-a"]?.state !is ConnectionState.Offline) {
                    kotlinx.coroutines.delay(5)
                }
            }
            assertEquals(true, relay.slotStates.value["host-a"]?.retrying)
            withTimeout(5_000) { secondDialEntered.await() }
            withTimeout(5_000) {
                while (relay.slotStates.value["host-a"]?.state != ConnectionState.Connecting) {
                    kotlinx.coroutines.delay(5)
                }
            }
            assertEquals(true, relay.slotStates.value["host-a"]?.retrying)

            // Explicit reconnect (e.g. user Retry or foreground resume) clears retrying.
            relay.reconnectHost("host-a", fresh = true)
            withTimeout(5_000) { thirdDialEntered.await() }
            assertEquals(false, relay.slotStates.value["host-a"]?.retrying)

            // Once connected, state is Open and retrying stays false.
            releaseSecondDial.complete(Unit)
            releaseThirdDial.complete(Unit)
            withTimeout(5_000) {
                while (relay.slotStates.value["host-a"]?.state != ConnectionState.Open) {
                    kotlinx.coroutines.delay(5)
                }
            }
            assertEquals(false, relay.slotStates.value["host-a"]?.retrying)
        } finally {
            releaseSecondDial.complete(Unit)
            releaseThirdDial.complete(Unit)
            relay.close()
        }
    }
}
