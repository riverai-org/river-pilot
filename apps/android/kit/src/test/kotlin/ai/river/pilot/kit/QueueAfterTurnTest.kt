package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import org.junit.Rule
import org.junit.rules.TemporaryFolder

class QueueAfterTurnTest {
    @get:Rule val temporary = TemporaryFolder()
    private val key = ThreadKey(Fixtures.MAC, Fixtures.SHIP)
    private val empty = JsonObject(emptyMap())
    private val capable =
        Capabilities(commands = true, queueAfterTurn = true, steers = true, attachments = true)

    private fun responder(
        capabilities: Capabilities,
        reply: (JsonObject) -> JsonElement? = { FakeHost.result(it, empty) },
    ): (JsonObject) -> JsonElement? {
        val snapshot = Fixtures.legacySnapshot().copy(capabilities = capabilities).toJson()
        val other = FakeHost.responder()
        return { frame ->
            when (frame["call"]?.jsonPrimitive?.content) {
                "snapshot" -> FakeHost.result(frame, snapshot)
                "command",
                "act" -> reply(frame)
                else -> other(frame)
            }
        }
    }

    private fun Harness.calls(name: String) =
        socket.calls(name).map { it.getValue("args").jsonObject }

    @Test
    fun offlineQueueSurvivesLostReplyAndHostDowngradeWithoutChangingDeliveryIdentityOrOrder() =
        runTest {
            val directory = temporary.newFolder()
            val offline =
                Harness(this, storageDirectory = directory, responder = responder(capable))
            offline.connect(this)
            offline.store.apply(RelayUpdate.Hosts(emptyList()))
            assertTrue(offline.store.canQueueAfterTurn(key))
            val files = listOf(Attachment("/attachments/a.png", "a.png", "image/png"))
            val receipts = mutableListOf<SendReceipt>()
            offline.store
                .send(key.host, key.thread, "same", "first", Delivery.QueueAfterTurn, files) {
                    receipts += it
                    true
                }
                .join()
            offline.store.send(key.host, key.thread, "same", "second", Delivery.Steer).join()
            assertEquals(listOf(SendReceipt.SavedOnDevice), receipts)
            assertTrue(offline.calls("command").isEmpty())
            val storage = PhoneStorage(directory, offline.relay.url)
            val original = storage.readOutbox().map { it.send }
            assertEquals(
                listOf(Delivery.QueueAfterTurn, Delivery.Queue),
                original.map { it.delivery },
            )

            val lost =
                Harness(this, storageDirectory = directory, responder = responder(capable) { null })
            lost.connect(this)
            val attempted = lost.calls("command").single()
            val action = attempted.getValue("action").jsonObject
            assertEquals("queue_after_turn", action.getValue("delivery").jsonPrimitive.content)
            assertEquals(files.toJson(), action.getValue("attachments"))
            assertEquals(
                original.first().commandId,
                attempted.getValue("command").jsonObject.getValue("id").jsonPrimitive.content,
            )
            lost.relay.close()
            runCurrent()

            val downgraded =
                Harness(
                    this,
                    storageDirectory = directory,
                    responder = responder(capable.copy(queueAfterTurn = false)),
                )
            downgraded.connect(this)
            assertFalse(downgraded.store.canQueueAfterTurn(key))
            assertNotNull(downgraded.store.pending.value.getValue(key).first().error)
            assertNull(downgraded.store.retryPending(key, "first"))
            downgraded.socket.responder = responder(Capabilities())
            downgraded.store.resync(key.host)
            runCurrent()
            assertNull(downgraded.store.retryPending(key, "first"))
            assertTrue(downgraded.calls("act").isEmpty() && downgraded.calls("command").isEmpty())
            assertEquals(original, storage.readOutbox().map { it.send.copy(error = null) })

            downgraded.socket.responder = responder(capable)
            downgraded.store.resync(key.host)
            runCurrent()
            assertNotNull(downgraded.store.retryPending(key, "first")).join()
            runCurrent()
            val calls = downgraded.calls("command")
            assertEquals(attempted, calls.first())
            assertEquals(
                listOf("first", "second"),
                calls.map {
                    it.getValue("action").jsonObject.getValue("request").jsonPrimitive.content
                },
            )
            assertTrue(storage.readOutbox().isEmpty())
        }

    @Test
    fun confirmedRefusalSurvivesRestartAndExplicitRetryRenewsOnlyTheCommand() = runTest {
        val directory = temporary.newFolder()
        val first =
            Harness(
                this,
                storageDirectory = directory,
                responder = responder(capable) { FakeHost.error(it, "send refused") },
            )
        val events = mutableListOf<UsageEvent>()
        first.store.usage = UsageSink { events += it }
        first.connect(this)
        val files = listOf(Attachment("/attachments/a.png", "a.png", "image/png"))
        first.store.send(key.host, key.thread, "wait", "id", Delivery.QueueAfterTurn, files).join()
        runCurrent()
        val attempted = first.calls("command").single()
        assertNull(first.store.pending.value.getValue(key).single().error)
        advanceTimeBy(1_000)
        runCurrent()
        assertEquals(listOf(attempted, attempted), first.calls("command"))
        assertNotNull(first.store.pending.value.getValue(key).single().error)
        first.relay.close()
        runCurrent()

        val resumed = Harness(this, storageDirectory = directory, responder = responder(capable))
        resumed.store.usage = first.store.usage
        resumed.connect(this)
        assertTrue(resumed.calls("command").isEmpty())
        assertNotNull(resumed.store.retryPending(key, "id")).join()
        runCurrent()
        assertEquals(listOf<UsageEvent>(UsageEvent.MessageSent(1, true)), events)
        val retried = resumed.calls("command").single()
        val original = attempted.getValue("command").jsonObject
        val renewed = retried.getValue("command").jsonObject
        assertNotEquals(original.getValue("id"), renewed.getValue("id"))
        assertEquals(testScheduler.currentTime, renewed.getValue("at").jsonPrimitive.long)
        assertEquals(attempted.getValue("action"), retried.getValue("action"))
        assertTrue(PhoneStorage(directory, resumed.relay.url).readOutbox().isEmpty())
    }

    @Test
    fun singleHostErrorBeforeStorageFailureKeepsTheOriginalCommandOnRetry() = runTest {
        val directory = temporary.newFolder()
        val harness =
            Harness(
                this,
                storageDirectory = directory,
                responder = responder(capable) { FakeHost.error(it, "connection closed") },
            )
        harness.connect(this)
        harness.store.send(key.host, key.thread, "wait", "id", Delivery.QueueAfterTurn).join()
        runCurrent()
        val attempted = harness.calls("command").single()
        // Interrupt the confirming attempt before it can reach the host.
        val file = directory.walkTopDown().single { it.name == "outbox-3.json" }
        val blocked = file.resolveSibling("outbox-3.json.tmp")
        assertTrue(blocked.mkdir())
        advanceTimeBy(1_000)
        runCurrent()
        assertNotNull(harness.store.pending.value.getValue(key).single().error)
        assertTrue(blocked.delete())
        harness.socket.responder = responder(capable)
        assertNotNull(harness.store.retryPending(key, "id")).join()
        runCurrent()
        assertEquals(listOf(attempted, attempted), harness.calls("command"))
        assertTrue(harness.store.pending.value.isEmpty())
    }

    @Test
    fun onlineOnlyRefusalNeverFallsBackToLegacyQueueOrSteerOnRetry() = runTest {
        val live = capable.copy(commands = false)
        val harness =
            Harness(
                this,
                responder = responder(live) { FakeHost.error(it, "unsupported delivery") },
            )
        harness.connect(this)
        harness.store.send(key.host, key.thread, "wait", "id", Delivery.QueueAfterTurn).join()
        val failed = harness.store.pending.value.getValue(key).single()
        assertNotNull(failed.error)
        assertEquals(Delivery.QueueAfterTurn, failed.delivery)
        val first = harness.calls("act").single()
        assertEquals(
            "queue_after_turn",
            first.getValue("action").jsonObject.getValue("delivery").jsonPrimitive.content,
        )
        harness.socket.responder = responder(live.copy(queueAfterTurn = null))
        harness.store.resync(key.host)
        runCurrent()
        assertNull(harness.store.retryPending(key, "id"))
        harness.store.send(key.host, key.thread, "another", "new", Delivery.QueueAfterTurn).join()
        assertEquals(listOf(first), harness.calls("act"))
        harness.socket.responder = responder(live)
        harness.store.resync(key.host)
        runCurrent()
        assertNotNull(harness.store.retryPending(key, "id")).join()
        assertEquals(listOf(first, first), harness.calls("act"))
    }

    @Test
    fun partialWriteReportsOnlyTheCommandsActuallySavedAndNeverSendsBeforeRetry() = runTest {
        val directory = temporary.newFolder()
        val harness = Harness(this, storageDirectory = directory, responder = responder(capable))
        harness.connect(this)
        val storage = PhoneStorage(directory, harness.relay.url)
        storage.writeOutbox(emptyList())
        val plain = directory.walkTopDown().single { it.name == "outbox.json" }
        val blocked = plain.resolveSibling("outbox.json.tmp")
        assertTrue(blocked.mkdir())
        val receipts = mutableListOf<SendReceipt>()
        harness.store
            .send(key.host, key.thread, "wait", "id", Delivery.QueueAfterTurn) {
                receipts += it
                true
            }
            .join()
        runCurrent()
        assertEquals(listOf(SendReceipt.SavedOnDevice), receipts)
        val saved = storage.readOutbox().single().send
        assertEquals(Delivery.QueueAfterTurn, saved.delivery)
        assertTrue(harness.calls("command").isEmpty())
        assertTrue(blocked.delete())
        assertNotNull(harness.store.retryPending(key, "id")).join()
        runCurrent()
        val call = harness.calls("command").single()
        assertEquals(
            saved.commandId,
            call.getValue("command").jsonObject.getValue("id").jsonPrimitive.content,
        )
        assertEquals(saved.action(key.thread).json, call.getValue("action"))
        assertTrue(storage.readOutbox().isEmpty())
    }

    @Test
    fun rollbackOnlySeesThePrefixAndUpgradeRestoresTheProtectedTailBeforeNewerSends() {
        val root = temporary.newFolder()
        val storage = PhoneStorage(root, "relay")
        fun entry(
            id: String,
            delivery: Delivery = Delivery.Queue,
            file: Boolean = false,
        ): PhoneStorage.Envelope {
            val files =
                listOf(Attachment("/attachments/a.png", "a.png", "image/png")).takeIf { file }
            val item = item(id, kind = ItemKind.User, thread = key.thread).copy(attachments = files)
            return PhoneStorage.Envelope(
                key.host,
                PendingSend(item, commandId = "c-$id", delivery = delivery),
            )
        }
        val prefix = listOf(entry("plain"), entry("attachment", file = true))
        val tail =
            listOf(
                entry("explicit", Delivery.QueueAfterTurn),
                entry("later"),
                entry("later-file", file = true),
            )
        storage.writeOutbox(prefix + tail)
        assertEquals(prefix + tail, storage.readOutbox())
        val plain = root.walkTopDown().single { it.name == "outbox.json" }
        val sidecar = plain.resolveSibling("outbox-2.json")
        fun ids(text: String) =
            RiverPilotJson.parseToJsonElement(text).jsonArray.map {
                it.jsonObject.getValue("send").decode<PendingSend>().id
            }
        assertEquals(listOf("plain"), ids(plain.readText()))
        assertEquals(listOf("attachment"), ids(sidecar.readText()))
        val added = entry("added")
        plain.writeText(listOf(added).toJson().toString())
        assertTrue(sidecar.delete())
        val upgraded = PhoneStorage(root, "relay")
        assertEquals(tail + added, upgraded.readOutbox())
        val remaining = tail.drop(1) + added
        upgraded.writeOutbox(remaining)
        assertEquals(remaining, PhoneStorage(root, "relay").readOutbox())
    }
}
