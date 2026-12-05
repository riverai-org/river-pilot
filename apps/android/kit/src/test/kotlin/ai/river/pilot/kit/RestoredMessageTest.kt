package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertTrue
import kotlinx.coroutines.async
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject
import org.junit.Rule
import org.junit.rules.TemporaryFolder

class RestoredMessageTest {
    @get:Rule val temporary = TemporaryFolder()

    @Test
    fun aVolatilePendingRowDoesNotConsumeTheDraftUntilRetryCommits() = runTest {
        val directory = temporary.newFolder()
        val harness = Harness(this, storageDirectory = directory)
        val storage = PhoneStorage(directory, harness.relay.url)
        val key = ThreadKey(Fixtures.MAC, Fixtures.SHIP)
        storage.writeOutbox(emptyList())
        harness.connect(this)
        harness.store.apply(RelayUpdate.Hosts(emptyList()))
        val file = directory.walkTopDown().single { it.name == "outbox.json" }
        val obstruction = file.resolveSibling("outbox.json.tmp")
        assertTrue(obstruction.mkdir())

        harness.store.send(key.host, key.thread, "Keep my saved draft", "request").join()
        val volatile = harness.store.pending.value.getValue(key).single()
        assertNotNull(volatile.commandId)
        assertNotNull(volatile.error)
        assertTrue(storage.readOutbox().isEmpty())
        val restored = async { harness.store.awaitRestoredMessage(key, "request") }
        runCurrent()
        assertFalse(restored.isCompleted)

        assertTrue(obstruction.delete())
        harness.store.retryPending(key, "request")?.join()
        runCurrent()
        assertEquals("request", storage.readOutbox().single().send.id)
        assertTrue(restored.isCompleted)
    }

    @Test
    fun committedOutboxAndHostEchoReconcileByRequestAndThread() = runTest {
        val directory = temporary.newFolder()
        val harness = Harness(this, storageDirectory = directory)
        val key = ThreadKey(Fixtures.MAC, Fixtures.SHIP)
        val queued =
            PendingSend(
                item("accepted", ItemKind.User, thread = key.thread),
                commandId = "command",
                queuedAt = 0,
            )
        PhoneStorage(directory, harness.relay.url)
            .writeOutbox(listOf(PhoneStorage.Envelope(key.host, queued)))
        val restored = async { harness.store.awaitRestoredMessage(key, queued.id) }
        val sheet = async { harness.store.awaitRestoredMessage(null, queued.id) }
        val wrong = async {
            harness.store.awaitRestoredMessage(key.copy(thread = Fixtures.REVIEW), queued.id)
        }
        harness.store.start()
        runCurrent()
        assertTrue(restored.isCompleted)
        assertTrue(sheet.isCompleted)
        assertFalse(wrong.isCompleted)
        wrong.cancel()

        harness.socket.deliver(FakeHost.hostsFrame)
        harness.store.ensureTranscript(key)
        runCurrent()
        val echo = async { harness.store.awaitRestoredMessage(key, "confirmed") }
        fun event(id: String) =
            FakeHost.event(
                buildJsonObject {
                    put("kind", "item")
                    put("threadId", key.thread)
                    putJsonObject("item") {
                        put("id", id)
                        put("threadId", key.thread)
                        put("kind", "user")
                        put("text", "The same prompt")
                        put("state", "complete")
                        put("seq", 100)
                    }
                }
            )
        harness.socket.deliver(event("another"))
        runCurrent()
        assertFalse(echo.isCompleted)
        harness.socket.deliver(event("confirmed"))
        runCurrent()
        assertTrue(echo.isCompleted)
    }
}
