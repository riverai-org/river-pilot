package ai.river.pilot.kit

import java.io.File
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.ReceiveChannel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.plus
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import org.junit.Rule
import org.junit.rules.TemporaryFolder

class SendOutboxAndTranscriptReaderTest {
    @get:Rule val temporary = TemporaryFolder()

    private class StubTransport(
        private val onCall: suspend (host: String, name: String, args: JsonElement) -> JsonElement
    ) : RelayTransport {
        override val url = "wss://stub.test/client"
        private val channel = Channel<RelayUpdate>(Channel.UNLIMITED)
        override val updates: ReceiveChannel<RelayUpdate> = channel
        override val hostConnections: StateFlow<Map<String, ConnectionState>> =
            MutableStateFlow(emptyMap())
        override val openUpdate: RelayUpdate.State? = null

        override suspend fun start() = Unit

        override suspend fun close() {
            channel.close()
        }

        override suspend fun networkSwitched() = false

        override suspend fun reconnectNow(fresh: Boolean) = false

        override suspend fun call(host: String, name: String, args: JsonElement): JsonElement =
            onCall(host, name, args)
    }

    @Test
    fun sendOutboxExpiresUndeliveredCommandsAfterTwentyFourHours() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val storage = PhoneStorage(temporary.newFolder(), "wss://stub.test/client")
        val pending = MutableStateFlow<Map<ThreadKey, List<PendingSend>>>(emptyMap())
        val key = ThreadKey("mac", "t1")
        val outbox =
            SendOutbox(
                storage = storage,
                pending = pending,
                set = { k, list ->
                    pending.value =
                        if (list.isEmpty()) pending.value - k else pending.value + (k to list)
                },
                host = { null },
                ready = { false },
                relay = StubTransport { _, _, _ -> JsonObject(emptyMap()) },
                scope = backgroundScope + dispatcher,
                io = dispatcher,
                now = { testScheduler.currentTime },
                diagnostic = {},
            )

        outbox.restore()
        runCurrent()

        val send = outbox.command(item("p1", kind = ItemKind.User, thread = "t1", text = "hello"))
        pending.value = mapOf(key to listOf(send))
        outbox.changed(key, send.commandId)
        runCurrent()
        assertNull(pending.value[key]?.single()?.error)

        advanceTimeBy(24L * 60 * 60 * 1000 - 1)
        runCurrent()
        assertNull(pending.value[key]?.single()?.error)

        advanceTimeBy(1)
        runCurrent()
        assertEquals("Not delivered within 24 hours", pending.value[key]?.single()?.error)
    }

    @Test
    fun sendOutboxRestoresDeletedRowWithErrorWhenDiskWriteFails() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val root = temporary.newFolder()
        val storage = PhoneStorage(root, "wss://stub.test/client")
        val pending = MutableStateFlow<Map<ThreadKey, List<PendingSend>>>(emptyMap())
        val key = ThreadKey("mac", "t1")
        val outbox =
            SendOutbox(
                storage = storage,
                pending = pending,
                set = { k, list ->
                    pending.value =
                        if (list.isEmpty()) pending.value - k else pending.value + (k to list)
                },
                host = { null },
                ready = { false },
                relay = StubTransport { _, _, _ -> JsonObject(emptyMap()) },
                scope = backgroundScope + dispatcher,
                io = dispatcher,
                now = { testScheduler.currentTime },
                diagnostic = {},
            )

        outbox.restore()
        runCurrent()

        val send = outbox.command(item("p1", kind = ItemKind.User, thread = "t1", text = "keep"))
        pending.value = mapOf(key to listOf(send))
        outbox.changed(key, send.commandId)
        runCurrent()
        assertTrue(send.commandId in outbox.savedCommands.value)

        // Block future outbox writes by replacing the temp file target with a directory.
        val outboxFile = root.walkTopDown().first { it.isFile && it.name.startsWith("outbox") }
        val blocker = File(outboxFile.parentFile, "${outboxFile.name}.tmp")
        assertTrue(blocker.mkdir())

        pending.value = emptyMap()
        outbox.deleted(key, send, index = 0)
        runCurrent()

        val restored = pending.value[key]?.single()
        assertEquals(send.id, restored?.id)
        assertEquals("Could not delete from this device", restored?.error)
    }

    @Test
    fun transcriptReaderThrowsOnNonAdvancingCursorAndWorkPageLimit() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val key = ThreadKey("mac", "t1")
        val runItem =
            item("run-1", kind = ItemKind.Tool, seq = 10, thread = "t1")
                .copy(work = WorkSummary(through = 50, events = 20))

        val stalledReader =
            TranscriptReader(
                StubTransport { _, name, args ->
                    assertEquals("items", name)
                    val from = args.jsonObject.getValue("from").toString().toLong()
                    buildJsonObject {
                        put("threadId", "t1")
                        putJsonArray("items") {}
                        put("next", from)
                    }
                },
                dispatcher,
            )
        assertFailsWith<StoreError.InvalidTranscriptCursor> {
            stalledReader.workItems(key, runItem)
        }

        val endlessReader =
            TranscriptReader(
                StubTransport { _, _, args ->
                    val from = args.jsonObject.getValue("from").toString().toLong()
                    buildJsonObject {
                        put("threadId", "t1")
                        putJsonArray("items") {}
                        put("next", from + 1)
                    }
                },
                dispatcher,
            )
        assertFailsWith<StoreError.WorkTooLong> { endlessReader.workItems(key, runItem) }
    }

    @Test
    fun transcriptReaderWholeTextRespectsLimitAndThrowsOnBodyChanged() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val key = ThreadKey("mac", "t1")

        // Limit shorter than total bytes stops after the first chunk and reports cutAt.
        val limited =
            TranscriptReader(
                StubTransport { _, _, _ ->
                    buildJsonObject {
                        put("itemId", "i1")
                        put("bytes", 500)
                        put("hash", "hash-a")
                        put("offset", 0)
                        put("text", "prefix")
                        put("next", 6)
                    }
                },
                dispatcher,
            )
        val cut = limited.wholeText(key, "i1", limit = 100)
        assertEquals("prefix", cut.text)
        assertEquals(500L, cut.cutAt)

        // When the second chunk reports a different total byte length, PartText flags restarted
        // and wholeText throws StoreError.BodyChanged.
        var calls = 0
        val changing =
            TranscriptReader(
                StubTransport { _, _, args ->
                    calls += 1
                    val offset = args.jsonObject.getValue("offset").jsonPrimitive.long
                    if (calls == 1) {
                        buildJsonObject {
                            put("itemId", "i1")
                            put("bytes", 12)
                            put("hash", "hash-a")
                            put("offset", offset)
                            put("text", "hello ")
                            put("next", 6)
                        }
                    } else {
                        buildJsonObject {
                            put("itemId", "i1")
                            put("bytes", 12)
                            put("hash", "hash-b")
                            put("offset", offset)
                            put("text", "changed")
                        }
                    }
                },
                dispatcher,
            )
        assertFailsWith<StoreError.BodyChanged> { changing.wholeText(key, "i1", limit = null) }
    }
}
