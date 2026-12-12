package ai.river.pilot.kit

import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Rule
import org.junit.rules.TemporaryFolder
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertTrue

class PhoneStorageTest {
    /** The attachment sidecar as the first build that used it reads and rewrites it. */
    @Serializable
    private data class OriginalPlaced(val index: Int, val host: String, val send: PendingSend)

    @get:Rule val temporary = TemporaryFolder()
    private val key = ThreadKey(Fixtures.MAC, Fixtures.SHIP)
    private val empty = JsonObject(emptyMap())

    private fun responder(command: (JsonObject) -> JsonElement?): (JsonObject) -> JsonElement? {
        val other = FakeHost.responder()
        return { frame -> if (frame["call"]?.jsonPrimitive?.content == "command") command(frame) else other(frame) }
    }

    @Test
    fun cachedListAndConversationOpenOfflineAndLostAcknowledgementReplaysInOrder() = runTest {
        val directory = temporary.newFolder()
        val first = Harness(this, storageDirectory = directory)
        first.connect(this)
        first.store.ensureTranscript(key)
        runCurrent()
        val titles = first.mac().snapshot!!.threads.map { it.title }
        val messages = first.store.transcript(key).items.map { it.id }
        assertTrue(messages.isNotEmpty())
        advanceTimeBy(501)
        runCurrent()
        first.store.apply(RelayUpdate.Hosts(emptyList()))
        assertTrue(first.store.queuesSends(key))
        first.store.send(key.host, key.thread, "identical", request = "one")
        first.store.send(key.host, key.thread, "identical", request = "two")
        runCurrent()
        assertTrue(first.socket.calls("command").isEmpty())

        val interrupted = Harness(this, storageDirectory = directory, responder = responder { null })
        interrupted.store.start()
        runCurrent()
        assertFalse(interrupted.mac().online)
        assertEquals(titles, interrupted.mac().snapshot!!.threads.map { it.title })
        assertEquals(messages, interrupted.store.transcript(key).items.map { it.id })
        interrupted.socket.deliver(FakeHost.hostsFrame)
        runCurrent()
        val uncertain = interrupted.socket.calls("command").single().getValue("args")
        interrupted.relay.close()
        runCurrent()

        val resumed = Harness(this, storageDirectory = directory, responder = responder { FakeHost.result(it, empty) })
        resumed.connect(this)
        val delivered = resumed.socket.calls("command").map { it.getValue("args").jsonObject }
        assertEquals(uncertain, delivered.first())
        assertEquals(listOf("one", "two"), delivered.map { it.getValue("action").jsonObject.getValue("request").jsonPrimitive.content })
        assertTrue(resumed.store.pending.value.isEmpty())
        assertTrue(PhoneStorage(directory, resumed.relay.url).readOutbox().isEmpty())
    }

    @Test
    fun malformedOutboxIsPreservedAndNewCommandsSurviveRestart() = runTest {
        val directory = temporary.newFolder()
        val storage = PhoneStorage(directory, "wss://relay.test/client")
        storage.writeOutbox(emptyList())
        val file = directory.walkTopDown().single { it.name == "outbox.json" }
        val original = "[incomplete private message"
        file.writeText(original)

        val offline = Harness(this, storageDirectory = directory)
        offline.connect(this)
        val preserved = file.parentFile.listFiles().orEmpty().single { it.name.startsWith("outbox.unreadable-") }
        assertEquals(original, preserved.readText())
        assertTrue(offline.store.error.value.orEmpty().contains(preserved.name))
        assertFalse(offline.store.error.value.orEmpty().contains(original))
        offline.store.apply(RelayUpdate.Hosts(emptyList()))
        offline.store.send(key.host, key.thread, "new prompt", "new").join()
        val command = assertNotNull(storage.readOutbox().single().send.commandId)

        val resumed = Harness(this, storageDirectory = directory, responder = responder { FakeHost.result(it, empty) })
        resumed.connect(this)
        val args = resumed.socket.calls("command").single().getValue("args").jsonObject
        assertEquals(command, args.getValue("command").jsonObject.getValue("id").jsonPrimitive.content)
        assertEquals("new", args.getValue("action").jsonObject.getValue("request").jsonPrimitive.content)
        assertTrue(resumed.socket.calls("act").isEmpty())
        assertTrue(storage.readOutbox().isEmpty())
        assertEquals(original, preserved.readText())
    }

    @Test
    fun corruptOutboxFilePreservesItsBytesAndKeepsTheOtherFileInOrder() {
        val picture = Attachment("/attachments/image.png", "image.png", "image/png")
        val entries = (1..4).map { index ->
            val item = item("request-$index", kind = ItemKind.User, thread = key.thread)
                .copy(attachments = if (index % 2 == 0) listOf(picture) else null)
            PhoneStorage.Envelope(key.host, PendingSend(item, commandId = "command-$index", queuedAt = index.toLong()))
        }
        for (name in listOf("outbox.json", "outbox-2.json")) {
            val directory = temporary.newFolder()
            val storage = PhoneStorage(directory, "relay")
            storage.writeOutbox(entries)
            val damaged = directory.walkTopDown().single { it.name == name }
            val bytes = "[unfinished entry".toByteArray()
            damaged.writeBytes(bytes)

            val backups = mutableListOf<String>()
            val retained = storage.readOutbox { backups += it }
            val expected = entries.filter { it.send.isLegacyShape == (name != "outbox.json") }
            assertEquals(expected, retained)
            assertEquals(expected.map { it.send.commandId }.toSet(), storage.savedCommands)
            assertTrue(damaged.resolveSibling(backups.single()).readBytes().contentEquals(bytes))
            storage.writeOutbox(retained)
            assertEquals(expected, PhoneStorage(directory, "relay").readOutbox())
        }
    }

    @Test
    fun fileOnlyMessageGetsADurableReceiptWhenOnlyThePlainOutboxWriteFails() = runTest {
        val directory = temporary.newFolder()
        val storage = PhoneStorage(directory, "wss://relay.test/client")
        storage.writeOutbox(emptyList())
        val plain = directory.walkTopDown().single { it.name == "outbox.json" }
        val blocked = plain.resolveSibling("outbox.json.tmp")
        val picture = Attachment("/attachments/image.png", "image.png", "image/png")
        val harness = Harness(this, storageDirectory = directory)
        harness.connect(this)
        harness.store.apply(RelayUpdate.Hosts(emptyList()))
        assertTrue(blocked.mkdir())

        val receipts = mutableListOf<SendReceipt>()
        harness.store.send(key.host, key.thread, "", "file-only", Delivery.Steer, listOf(picture)) {
            receipts += it
            true
        }.join()
        assertEquals(listOf(SendReceipt.SavedOnDevice), receipts)
        val saved = storage.readOutbox().single().send
        assertEquals(listOf(picture), saved.item.attachments)
        assertEquals(Delivery.Queue, saved.delivery)
        assertTrue(harness.socket.calls("command").isEmpty())

        assertTrue(blocked.delete())
        val resumed = Harness(this, storageDirectory = directory, responder = responder { FakeHost.result(it, empty) })
        resumed.connect(this)
        val args = resumed.socket.calls("command").single().getValue("args").jsonObject
        assertEquals(saved.commandId, args.getValue("command").jsonObject.getValue("id").jsonPrimitive.content)
        assertEquals(Action.Send(key.thread, "file-only", "", Delivery.Queue, listOf(picture)).json, args.getValue("action"))
        assertTrue(storage.readOutbox().isEmpty())
    }

    @Test
    fun retryAfterReadFailureMergesSavedCommandsBeforeNewOnes() = runTest {
        val directory = temporary.newFolder()
        val storage = PhoneStorage(directory, "wss://relay.test/client")
        val first = PendingSend(item("old", kind = ItemKind.User, thread = key.thread), commandId = "original", queuedAt = 0L)
        storage.writeOutbox(listOf(PhoneStorage.Envelope(key.host, first)))
        val file = directory.walkTopDown().single { it.name == "outbox.json" }
        val original = file.resolveSibling("original")
        assertTrue(file.renameTo(original))
        assertTrue(file.mkdir())

        val harness = Harness(this, storageDirectory = directory, responder = responder { FakeHost.result(it, empty) })
        harness.connect(this)
        harness.store.send(key.host, key.thread, "preserve this prompt", "new").join()
        runCurrent()
        val failed = harness.store.pending.value.getValue(key).single()
        assertEquals("preserve this prompt", failed.item.text)
        assertNotNull(failed.error)
        assertTrue(file.isDirectory)
        assertTrue(harness.socket.calls("act").isEmpty())
        assertTrue(harness.socket.calls("command").isEmpty())

        assertTrue(file.delete())
        assertTrue(original.renameTo(file))
        harness.store.retryPending(key, "new")?.join()
        runCurrent()
        val calls = harness.socket.calls("command").map { it.getValue("args").jsonObject }
        assertEquals(listOf("old", "new"), calls.map { it.getValue("action").jsonObject.getValue("request").jsonPrimitive.content })
        assertEquals("original", calls.first().getValue("command").jsonObject.getValue("id").jsonPrimitive.content)
        assertTrue(storage.readOutbox().isEmpty())
    }

    @Test
    fun localReceiptArrivesOnceTheCommandIsOnDiskWhileHostAcknowledgementIsPending() = runTest {
        val directory = temporary.newFolder()
        val harness = Harness(this, storageDirectory = directory, responder = responder { null })
        harness.connect(this)
        val receipts = mutableListOf<SendReceipt>()
        val write = harness.store.send(key.host, key.thread, "local receipt", "request") { receipt ->
            receipts += receipt
            true
        }
        assertEquals("request", harness.store.pending.value.getValue(key).single().id)
        assertTrue(receipts.isEmpty())
        write.join()
        runCurrent()
        val saved = PhoneStorage(directory, harness.relay.url).readOutbox().single()
        assertEquals("request", saved.send.id)
        assertEquals(listOf(SendReceipt.SavedOnDevice), receipts)
        val call = harness.socket.calls("command").single()
        assertEquals(saved.send.commandId, call.getValue("args").jsonObject.getValue("command").jsonObject.getValue("id").jsonPrimitive.content)
        assertEquals("request", harness.store.pending.value.getValue(key).single().id)
    }

    @Test
    fun removingTheRowBeforeItsWriteOnlyAcceptsAnAuthoritativeHostEcho() = runTest {
        val directory = temporary.newFolder()
        val harness = Harness(this, storageDirectory = directory)
        harness.connect(this)
        val store = harness.store
        val receipts = mutableListOf<SendReceipt>()
        val echoed = store.send(key.host, key.thread, "accepted by the host", "echoed") { receipts += it; true }
        val queue = listOf(QueuedMessage("echoed", key.thread, "accepted by the host", "queued"))
        store.apply(RelayUpdate.Event(key.host, "river-pilot-event", RuntimeEvent(kind = "queue", threadId = key.thread, queued = queue).toJson()))
        echoed.join()
        assertEquals(listOf(SendReceipt.ConfirmedByHost), receipts)

        val removed = store.send(key.host, key.thread, "retain my original draft", "deleted") { receipts += it; true }
        store.apply(RelayUpdate.Event(key.host, "river-pilot-event", RuntimeEvent(kind = "threadDeleted", threadId = key.thread, deleted = true).toJson()))
        removed.join()
        runCurrent()
        assertEquals(listOf(SendReceipt.ConfirmedByHost, SendReceipt.StorageUnavailable), receipts)
        assertTrue(PhoneStorage(directory, harness.relay.url).readOutbox().isEmpty())
        assertTrue(harness.socket.calls("command").isEmpty())
    }

    @Test
    fun aMessageThatJoinsTheTurnIsSentOnceAndAKeptOneWaitsForTheTurn() = runTest {
        val directory = temporary.newFolder()
        var answering = false
        val other = FakeHost.responder()
        // A computer that keeps sends for the phone, and makes a steer that crossed a Stop wait.
        val snapshot = Fixtures.legacySnapshotJson().let { JsonObject(it + ("capabilities" to JsonObject(it.getValue("capabilities").jsonObject + ("steers" to JsonPrimitive(true))))) }
        val responder: (JsonObject) -> JsonElement? = { frame ->
            when (frame["call"]?.jsonPrimitive?.content) {
                "snapshot" -> FakeHost.result(frame, snapshot)
                "act", "command" -> if (answering) FakeHost.result(frame, empty) else null
                else -> other(frame)
            }
        }
        val harness = Harness(this, storageDirectory = directory, responder = responder)
        harness.connect(this)
        val store = harness.store
        // A call waits for its answer as long as its socket lives; an unanswered one fails when
        // the socket drops, and the phone connects again on the next.
        val sockets = mutableListOf(harness.socket)
        fun reconnect() {
            val next = ScriptedSocket().also { it.responder = responder }
            harness.opener.enqueue(next)
            sockets.last().drop()
            sockets.add(next)
            runCurrent()
            advanceTimeBy(RelayTiming().firstBackoff)
            runCurrent()
            next.deliver(FakeHost.hostsFrame)
            runCurrent()
        }
        fun sent(call: String) = sockets.flatMap { it.calls(call) }.map { it.getValue("args").jsonObject.getValue("action").jsonObject }
            .filter { it.getValue("action").jsonPrimitive.content == "send" }
            .map { it.getValue("request").jsonPrimitive.content to it.getValue("delivery").jsonPrimitive.content }
        fun saved() = PhoneStorage(directory, harness.relay.url).readOutbox().map { it.send.id to it.send.delivery }

        // To a computer the phone sees, it joins the turn: one call, and nothing kept to send again.
        assertTrue(store.queuesSends(key), "this computer takes kept sends, and a steer still is not one")
        val receipts = mutableListOf<SendReceipt>()
        store.send(key.host, key.thread, "now", request = "steer", delivery = Delivery.Steer) { receipts += it; true }
        assertEquals(listOf(SendReceipt.OnlineOnly), receipts)
        runCurrent()
        assertEquals(listOf("steer" to "steer"), sent("act"))
        assertTrue(sent("command").isEmpty() && saved().isEmpty())

        // The computer never confirms it and the connection drops. When it returns, perhaps after a
        // Stop, the phone does not send the steer again on its own: it would lift that Stop's pause.
        reconnect()
        assertEquals(1, sent("act").size)
        assertTrue(sent("command").isEmpty())
        assertNotNull(store.pending.value[key]?.single()?.error, "it shows as not sent")

        // Retry is the user's word again.
        answering = true
        store.retryPending(key, "steer")
        runCurrent()
        assertEquals(listOf("steer" to "steer", "steer" to "steer"), sent("act"))

        // A message for a computer out of reach is kept, and a kept message waits for the turn.
        store.apply(RelayUpdate.Hosts(emptyList()))
        answering = false
        store.send(key.host, key.thread, "later", request = "held", delivery = Delivery.Steer)
        runCurrent()
        assertEquals(listOf("held" to Delivery.Queue), saved())
        sockets.last().deliver(FakeHost.hostsFrame)
        runCurrent()
        assertEquals(listOf("held" to "queue"), sent("command"))
        // So does one sent behind it while the computer has not confirmed it: they arrive in order.
        store.send(key.host, key.thread, "after", request = "behind", delivery = Delivery.Steer)
        runCurrent()
        assertEquals(listOf("held" to Delivery.Queue, "behind" to Delivery.Queue), saved())
        assertEquals(2, sent("act").size)
        // Unconfirmed, both are sent again in order on the next connection, once the outbox's
        // backoff after the failed call has passed, and confirmed there.
        answering = true
        reconnect()
        advanceTimeBy(2_000)
        runCurrent()
        assertEquals(listOf("held" to "queue", "behind" to "queue"), sent("command").distinct())

        // A send saved by a build from before steering has no delivery, and waits for the turn as it did.
        val old = RiverPilotJson.parseToJsonElement("""{"item":{"id":"old","threadId":"t","kind":"user","text":"hi","state":"complete"},"commandId":"c","queuedAt":1}""")
        assertEquals(Delivery.Queue, old.decode<PendingSend>().delivery)
    }

    @Test
    fun anOlderBuildNeverReplaysASendItWouldSendAsSomethingElse() {
        val directory = temporary.newFolder()
        val storage = PhoneStorage(directory, "wss://relay.test/client")
        fun send(id: String, delivery: Delivery = Delivery.Queue, files: List<Attachment>? = null) = PhoneStorage.Envelope(
            key.host,
            PendingSend(item(id, kind = ItemKind.User, thread = key.thread, text = id).copy(attachments = files), commandId = "c-$id", queuedAt = 1L, delivery = delivery),
        )
        val saved = listOf(
            send("plain-1"),
            send("steer", Delivery.Steer),
            send("plain-2"),
            send("files", files = listOf(Attachment("/data/attachments/ab.png", "ab.png", "image/png"))),
        )
        storage.writeOutbox(saved)
        assertEquals(saved, storage.readOutbox(), "this build reads them back in order")

        // A sidecar from before the ordering hint still opens at its recorded positions.
        val sidecar = directory.walkTopDown().single { it.name == "outbox-2.json" }
        val oldSidecar = RiverPilotJson.parseToJsonElement(sidecar.readText()).decode<List<OriginalPlaced>>()
        sidecar.writeText(oldSidecar.toJson().toString())
        assertEquals(saved, storage.readOutbox())

        // A build from before steering reads `outbox.json` alone, as a list of envelopes whose sends wait for the turn.
        val legacy = directory.walkTopDown().single { it.name == "outbox.json" }
        val seenByOlderBuild = RiverPilotJson.parseToJsonElement(legacy.readText()).jsonArray.map { it.jsonObject.getValue("send").jsonObject.getValue("item").jsonObject.getValue("id").jsonPrimitive.content }
        assertEquals(listOf("plain-1", "plain-2"), seenByOlderBuild, "it finds no send it would replay as a different action under the same command")

        // That build delivers what it sees and rewrites its file; the others wait for the upgrade.
        legacy.writeText("[]")
        assertEquals(listOf("steer", "files"), storage.readOutbox().map { it.send.id })
        storage.writeOutbox(emptyList())
        assertTrue(storage.readOutbox().isEmpty())
        assertFalse(directory.walkTopDown().any { it.name == "outbox-2.json" })
    }

    @Test
    fun upgradeKeepsAttachmentsAheadOfLaterPlainSendsAfterAnOlderBuildDrainsTheQueue() {
        val directory = temporary.newFolder()
        val storage = PhoneStorage(directory, "relay")
        val attachment = Attachment("/attachments/picture.png", "picture.png", "image/png")
        fun entry(id: String, hasFile: Boolean = false) = PhoneStorage.Envelope(
            key.host,
            PendingSend(item(id, kind = ItemKind.User, thread = key.thread).copy(attachments = listOf(attachment).takeIf { hasFile }), commandId = "c-$id"),
        )
        val first = entry("first")
        val file = entry("file", hasFile = true)
        val next = entry("next")
        val secondFile = entry("second-file", hasFile = true)
        val later = entry("later")
        storage.writeOutbox(listOf(first, file, next, secondFile, later))

        // The older build delivers first and next, retries later under a fresh command ID and adds a message.
        val retried = later.copy(send = later.send.copy(commandId = "new-command"))
        val added = entry("added")
        val plain = directory.walkTopDown().single { it.name == "outbox.json" }
        plain.writeText(listOf(retried, added).toJson().toString())
        assertEquals(listOf(file, secondFile, retried, added), PhoneStorage(directory, "relay").readOutbox())
    }

    @Test
    fun expiredHeadNeedsExplicitRetryOrDeletionAndRetryKeepsRequestId() = runTest {
        val directory = temporary.newFolder()
        val storage = PhoneStorage(directory, "wss://relay.test/client")
        storage.writeOutbox(listOf("first", "second").map {
            PhoneStorage.Envelope(key.host, PendingSend(item(it, kind = ItemKind.User, thread = key.thread, text = it), commandId = it, queuedAt = 0L))
        })
        val harness = Harness(this, storageDirectory = directory, startMillis = 86_400_001L, responder = responder { FakeHost.result(it, empty) })
        harness.connect(this)
        assertTrue(harness.socket.calls("command").isEmpty())
        assertTrue(harness.store.pending.value.getValue(key).all { it.error != null })
        harness.store.retryPending(key, "second")
        runCurrent()
        assertTrue(harness.socket.calls("command").isEmpty(), "an expired head holds later messages")
        harness.store.discardPending(key, "first")
        runCurrent()
        val args = harness.socket.calls("command").single().getValue("args").jsonObject
        assertEquals("second", args.getValue("action").jsonObject.getValue("request").jsonPrimitive.content)
        assertNotEquals("second", args.getValue("command").jsonObject.getValue("id").jsonPrimitive.content)
        assertTrue(storage.readOutbox().isEmpty())
    }

    @Test
    fun oldHostsStillSendOnlineAndDoNotGetNewCalls() = runTest {
        val snapshot = Fixtures.legacySnapshot().let { it.copy(capabilities = Capabilities()) }.toJson()
        val other = FakeHost.responder()
        val harness = Harness(this, storageDirectory = temporary.newFolder(), responder = { frame ->
            if (frame["call"]?.jsonPrimitive?.content == "snapshot") FakeHost.result(frame, snapshot) else other(frame)
        })
        harness.connect(this)
        assertFalse(harness.store.queuesSends(key))
        harness.store.send(key.host, key.thread, "hello", "old-host")
        runCurrent()
        assertEquals(1, harness.socket.calls("act").size)
        assertTrue(harness.socket.calls("command").isEmpty())
    }

    @Test
    fun reconnectDropsOnlySendsWhoseOwnerNoLongerListsTheirThread() = runTest {
        val directory = temporary.newFolder()
        val storage = PhoneStorage(directory, "wss://relay.test/client")
        val threads = listOf("deleted", "retired", "importing", "created")
        storage.writeOutbox(threads.map { id ->
            PhoneStorage.Envelope(key.host, PendingSend(item("send-$id", kind = ItemKind.User, thread = id), commandId = id))
        })
        val harness = Harness(this, storageDirectory = directory, responder = { frame ->
            if (frame["call"]?.jsonPrimitive?.content == "command") FakeHost.result(frame, empty) else null
        })
        harness.connect(this)
        val snapshotCall = harness.socket.calls("snapshot").single { it.getValue("host").jsonPrimitive.content == key.host }
        val snapshot = Fixtures.snapshot().copy(threads = listOf(thread("importing")), retiredTitles = mapOf("retired" to "Archive"))
        fun event(value: RuntimeEvent) = harness.socket.deliver(FakeHost.event(value.toJson().jsonObject))
        event(RuntimeEvent(kind = "threadDeleted", threadId = "importing"))
        event(RuntimeEvent(kind = "thread", threadId = "created", thread = thread("created")))
        harness.socket.deliver(FakeHost.result(snapshotCall, snapshot.toJson()))
        runCurrent()

        fun sent() = harness.socket.calls("command").map {
            it.getValue("args").jsonObject.getValue("action").jsonObject.getValue("request").jsonPrimitive.content
        }.toSet()
        assertEquals(setOf("send-created", "send-retired"), sent())
        assertEquals(listOf("send-importing"), storage.readOutbox().map { it.send.id })
        event(RuntimeEvent(kind = "thread", threadId = "importing", thread = thread("importing")))
        runCurrent()
        assertEquals(setOf("send-created", "send-retired", "send-importing"), sent())
        assertTrue(harness.store.pending.value.isEmpty())
        assertTrue(storage.readOutbox().isEmpty())
    }

    @Test
    fun clearingCacheDuringACoalescedWritePreservesQueuedCommands() = runTest {
        val directory = temporary.newFolder()
        val harness = Harness(this, storageDirectory = directory)
        harness.connect(this)
        harness.store.ensureTranscript(key)
        runCurrent()
        harness.store.apply(RelayUpdate.Hosts(emptyList()))
        harness.store.send(key.host, key.thread, "Keep this pending command", "saved")
        runCurrent()
        harness.store.clearSavedCache()
        advanceTimeBy(501)
        runCurrent()
        assertEquals(0L, harness.store.savedCacheBytes())
        val storage = PhoneStorage(directory, harness.relay.url)
        assertTrue(storage.readCache().hosts.isEmpty())
        assertEquals(listOf("saved"), storage.readOutbox().map { it.send.id })
    }

    @Test
    fun failedWriteKeepsThePromptForExplicitRetryBeforeAnyDelivery() = runTest {
        val directory = temporary.newFolder()
        val storage = PhoneStorage(directory, "wss://relay.test/client")
        storage.writeOutbox(emptyList())
        val pendingFile = directory.walkTopDown().single { it.name == "outbox.json" }.resolveSibling("outbox.json.tmp")
        assertTrue(pendingFile.mkdir())
        val harness = Harness(this, storageDirectory = directory, responder = responder { FakeHost.result(it, empty) })
        harness.connect(this)
        harness.store.send(key.host, key.thread, "my unsaved prompt", "request").join()
        runCurrent()
        val failed = harness.store.pending.value.getValue(key).single()
        assertEquals("my unsaved prompt", failed.item.text)
        assertNotNull(failed.error)
        assertTrue(harness.socket.calls("act").isEmpty())
        assertTrue(harness.socket.calls("command").isEmpty())
        assertTrue(storage.readOutbox().isEmpty())

        assertTrue(pendingFile.delete())
        harness.store.retryPending(key, failed.id)?.join()
        runCurrent()
        val args = harness.socket.calls("command").single().getValue("args").jsonObject
        assertEquals(failed.id, args.getValue("action").jsonObject.getValue("request").jsonPrimitive.content)
        assertTrue(harness.store.pending.value.isEmpty())
    }

    @Test
    fun failedDeletionRemainsVisibleUntilDiskAcceptsIt() = runTest {
        val directory = temporary.newFolder()
        val harness = Harness(this, storageDirectory = directory)
        harness.connect(this)
        harness.store.apply(RelayUpdate.Hosts(emptyList()))
        harness.store.send(key.host, key.thread, "Keep until deleted", "saved")
        runCurrent()
        val file = directory.walkTopDown().single { it.name == "outbox.json" }
        val blocked = file.resolveSibling("outbox.json.tmp")
        assertTrue(blocked.mkdir())
        harness.store.discardPending(key, "saved")
        runCurrent()
        assertNotNull(harness.store.pending.value.getValue(key).single().error)
        assertEquals("saved", PhoneStorage(directory, harness.relay.url).readOutbox().single().send.id)
        assertTrue(blocked.delete())
        harness.store.discardPending(key, "saved")
        runCurrent()
        assertTrue(harness.store.pending.value.isEmpty())
        assertTrue(PhoneStorage(directory, harness.relay.url).readOutbox().isEmpty())
    }

    @Test
    fun cachedConversationsAreBoundedAndScopedToTheirRelay() {
        val directory = temporary.newFolder()
        val storage = PhoneStorage(directory, "relay-a")
        for (i in 0..11) {
            val thread = "thread-$i"
            val items = (0..180).map { n -> item("item-$n", text = "x".repeat(5000), seq = n.toLong(), thread = thread) }
            storage.saveConversation(ThreadKey("host", thread), TranscriptState(loaded = true).withItems(items))
        }
        val cached = storage.readCache().transcripts
        assertEquals(8, cached.size)
        for (state in cached.values) {
            assertEquals("item-180", state.items.last().id)
            assertTrue(state.items.size <= 160)
            assertNotNull(state.before)
        }
        assertTrue(PhoneStorage(directory, "relay-b").readCache().transcripts.isEmpty())
    }

    @Test
    fun legacyCachedSidebarRemainsReadableAfterUpgrade() {
        val directory = temporary.newFolder()
        val relay = "wss://relay.example/client"
        val hostId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
        val relayDir = java.util.UUID.nameUUIDFromBytes(relay.toByteArray()).toString()
        val hostFile = java.util.UUID.nameUUIDFromBytes(hostId.toByteArray()).toString()
        val sidebarDir = java.io.File(java.io.File(directory, relayDir), "sidebar")
        assertTrue(sidebarDir.mkdirs())
        val legacyJson =
            """
            {
              "id": "$hostId",
              "name": "Studio Mac",
              "lastSeen": 1700000000000,
              "snapshot": {
                "threads": [
                  {
                    "id": "t-legacy",
                    "title": "Legacy thread",
                    "cwd": "/workspace",
                    "model": "test-model",
                    "placement": "active",
                    "position": 0,
                    "status": "idle",
                    "unread": false,
                    "warp": "w-1"
                  }
                ],
                "items": [],
                "queued": [],
                "alerts": {},
                "warps": [{"id": "w-1", "name": "Shipping", "color": 2}],
                "capabilities": {"sidebarOrder": true},
                "sidebarThreads": [
                  {
                    "id": "t-legacy",
                    "host": "$hostId",
                    "title": "Legacy thread",
                    "placement": "active",
                    "position": 0,
                    "warp": "w-1",
                    "status": "idle",
                    "unread": false
                  }
                ]
              }
            }
            """
                .trimIndent()
        java.io.File(sidebarDir, hostFile).writeText(legacyJson)

        val restored = PhoneStorage(directory, relay).readCache().hosts.single()
        assertEquals(hostId, restored.id)
        assertEquals("Studio Mac", restored.name)
        assertFalse(restored.online)
        assertEquals(listOf("Shipping"), restored.warps.map { it.name })
        assertEquals(listOf("t-legacy"), restored.snapshot?.sidebarThreads?.map { it.id })
        assertEquals("Legacy thread", restored.thread("t-legacy")?.title)
    }

    @Test
    fun oversizedSnapshotUsesProgressiveFallbackInsteadOfDeletingCachedSidebar() {
        val directory = temporary.newFolder()
        val storage = PhoneStorage(directory, "wss://relay.example/client")
        val hostId = "b38929d5-fe84-478d-b119-971680a759c5"
        val warps = listOf(Warp("w-build", "Build", 1))
        val caps = Capabilities(sidebarOrder = true, commands = true)
        val sidebarRow =
            SidebarThread(
                id = "t-vm-1",
                host = hostId,
                title = "Keep cached sidebar",
                placement = Placement.Active,
                position = 0,
                warp = "w-build",
                status = ThreadStatus.Waiting,
                unread = true,
            )
        val pendingQuestion =
            item(
                "q-pending",
                kind = ItemKind.Question,
                state = ItemState.Pending,
                thread = "t-vm-1",
                text = "Ship it?",
            )
        val hugePayload = "x".repeat(9 * 1024 * 1024)
        // Seed a small cached sidebar so a regression to `Files.deleteIfExists` would wipe it.
        storage.saveSidebar(
            HostState(
                id = hostId,
                name = "Build VM",
                online = true,
                lastSeen = 100L,
                snapshot =
                    Snapshot(
                        threads = emptyList(),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = warps,
                        capabilities = caps,
                        sidebarThreads = listOf(sidebarRow),
                    ),
                warps = warps,
            )
        )

        // Tier 3: >8 MiB full snapshot (threads + queued + non-pending tool) keeps lightweight
        // sidebarThreads, warps, capabilities, retiredTitles, alerts, and pending requests.
        val hugeSnapshot =
            Snapshot(
                threads =
                    listOf(
                        thread("t-vm-1", warp = "w-build", status = ThreadStatus.Waiting)
                            .copy(cwd = hugePayload)
                    ),
                items =
                    listOf(
                        pendingQuestion,
                        item(
                            "tool-1",
                            kind = ItemKind.Tool,
                            state = ItemState.Running,
                            thread = "t-vm-1",
                            text = hugePayload,
                        ),
                    ),
                queued = listOf(QueuedMessage("qm-1", "t-vm-1", hugePayload, "queued")),
                alerts = mapOf("t-vm-1" to 1, "t-other" to 2),
                warps = warps,
                capabilities = caps,
                sidebarThreads = listOf(sidebarRow),
                retiredTitles = mapOf("t-old" to "Shipped earlier"),
            )
        storage.saveSidebar(
            HostState(
                id = hostId,
                name = "Build VM",
                online = true,
                lastSeen = 200L,
                snapshot = hugeSnapshot,
                warps = warps,
            )
        )

        val restored = storage.readCache().hosts.single()
        assertEquals(hostId, restored.id)
        assertEquals(200L, restored.lastSeen)
        assertEquals(warps, restored.warps)
        assertEquals(caps, restored.snapshot?.capabilities)
        assertEquals(listOf(sidebarRow), restored.snapshot?.sidebarThreads)
        assertEquals(mapOf("t-old" to "Shipped earlier"), restored.snapshot?.retiredTitles)
        assertEquals(mapOf("t-vm-1" to 1, "t-other" to 2), restored.snapshot?.alerts)
        assertEquals(listOf("q-pending"), restored.snapshot?.items?.map { it.id })
        assertTrue(restored.snapshot?.threads.orEmpty().isEmpty())
        assertTrue(storage.cacheBytes() in 1L..(8L * 1024L * 1024L))

        // Tier 4: oversized pending request dropped while keeping sidebarThreads and retiredTitles.
        storage.saveSidebar(
            HostState(
                id = hostId,
                name = "Build VM",
                online = true,
                lastSeen = 300L,
                snapshot =
                    hugeSnapshot.copy(items = listOf(pendingQuestion.copy(text = hugePayload))),
                warps = warps,
            )
        )
        val restoredWithoutPending = storage.readCache().hosts.single()
        assertEquals(300L, restoredWithoutPending.lastSeen)
        assertEquals(listOf(sidebarRow), restoredWithoutPending.snapshot?.sidebarThreads)
        assertEquals(
            mapOf("t-old" to "Shipped earlier"),
            restoredWithoutPending.snapshot?.retiredTitles,
        )
        assertTrue(restoredWithoutPending.snapshot?.items.orEmpty().isEmpty())
        assertTrue(storage.cacheBytes() in 1L..(8L * 1024L * 1024L))

        // Tier 5: oversized retiredTitles dropped while scoping alerts to visible sidebar rows.
        storage.saveSidebar(
            HostState(
                id = hostId,
                name = "Build VM",
                online = true,
                lastSeen = 350L,
                snapshot =
                    hugeSnapshot.copy(
                        items = emptyList(),
                        retiredTitles = mapOf("t-huge-retired" to hugePayload),
                    ),
                warps = warps,
            )
        )
        val restoredWithoutRetired = storage.readCache().hosts.single()
        assertEquals(350L, restoredWithoutRetired.lastSeen)
        assertEquals(listOf(sidebarRow), restoredWithoutRetired.snapshot?.sidebarThreads)
        assertEquals(null, restoredWithoutRetired.snapshot?.retiredTitles)
        assertEquals(mapOf("t-vm-1" to 1), restoredWithoutRetired.snapshot?.alerts)
        assertTrue(storage.cacheBytes() in 1L..(8L * 1024L * 1024L))

        // Tier 7: oversized titles capped safely at UTF-16 surrogate boundaries and active first.
        val backlogOversized =
            sidebarRow.copy(
                id = "t-backlog",
                title = hugePayload,
                placement = Placement.Backlog,
                position = 0,
            )
        val activeSurrogateSplit =
            sidebarRow.copy(
                id = "t-active-split",
                title = "A".repeat(511) + "\uD83D\uDE80" + "B".repeat(500),
                placement = Placement.Active,
                position = 0,
            )
        val activeSurrogateIntact =
            sidebarRow.copy(
                id = "t-active-intact",
                title = "A".repeat(510) + "\uD83D\uDE80" + "B".repeat(500),
                placement = Placement.Active,
                position = 1,
            )
        storage.saveSidebar(
            HostState(
                id = hostId,
                name = "Build VM",
                online = true,
                lastSeen = 375L,
                snapshot =
                    hugeSnapshot.copy(
                        items = emptyList(),
                        retiredTitles = null,
                        sidebarThreads =
                            listOf(backlogOversized, activeSurrogateIntact, activeSurrogateSplit),
                    ),
                warps = warps,
            )
        )
        val restoredCapped = storage.readCache().hosts.single()
        assertEquals(375L, restoredCapped.lastSeen)
        val cappedRows = restoredCapped.snapshot?.sidebarThreads.orEmpty()
        assertEquals(
            listOf("t-active-split", "t-active-intact", "t-backlog"),
            cappedRows.map { it.id },
        )
        assertTrue(cappedRows.all { it.title.length <= 512 })
        assertEquals("A".repeat(511), cappedRows[0].title)
        assertFalse(Character.isHighSurrogate(cappedRows[0].title.last()))
        assertEquals("A".repeat(510) + "\uD83D\uDE80", cappedRows[1].title)
        assertTrue(storage.cacheBytes() in 1L..(8L * 1024L * 1024L))

        // Legacy daemon without `sidebarThreads` also survives >8 MiB via synthesized rows.
        storage.saveSidebar(
            HostState(
                id = hostId,
                name = "Build VM",
                online = true,
                lastSeen = 400L,
                snapshot =
                    hugeSnapshot.copy(
                        sidebarThreads = null,
                        items = emptyList(),
                        threads =
                            listOf(
                                thread(
                                        "t-old-daemon",
                                        warp = "w-build",
                                        status = ThreadStatus.Running,
                                    )
                                    .copy(title = "Legacy VM thread", cwd = hugePayload),
                                thread("t-retired", placement = Placement.Retired),
                            ),
                    ),
                warps = warps,
            )
        )
        val restoredLegacy = storage.readCache().hosts.single()
        assertEquals(400L, restoredLegacy.lastSeen)
        assertEquals(listOf("t-old-daemon"), restoredLegacy.snapshot?.sidebarThreads?.map { it.id })
        assertEquals("Legacy VM thread", restoredLegacy.thread("t-old-daemon")?.title)
        assertTrue(storage.cacheBytes() in 1L..(8L * 1024L * 1024L))

        // Active-first prefix truncation when even title-capped rows exceed 8 MiB.
        val title512 = "T".repeat(512)
        val manyRows =
            (0 until 14_000).map { index ->
                SidebarThread(
                    id = "t-backlog-%05d".format(index),
                    host = hostId,
                    title = title512,
                    placement = Placement.Backlog,
                    position = index,
                    warp = "w-build",
                    status = ThreadStatus.Idle,
                    unread = false,
                )
            } +
                listOf(
                    SidebarThread(
                        id = "t-active-priority",
                        host = hostId,
                        title = title512,
                        placement = Placement.Active,
                        position = 0,
                        warp = "w-build",
                        status = ThreadStatus.Running,
                        unread = true,
                    )
                )
        storage.saveSidebar(
            HostState(
                id = hostId,
                name = "Build VM",
                online = true,
                lastSeen = 500L,
                snapshot =
                    Snapshot(
                        threads = emptyList(),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = warps,
                        capabilities = caps,
                        sidebarThreads = manyRows,
                    ),
                warps = warps,
            )
        )
        val restoredPrefix = storage.readCache().hosts.single()
        val prefixRows = restoredPrefix.snapshot?.sidebarThreads.orEmpty()
        assertEquals(500L, restoredPrefix.lastSeen)
        assertTrue(prefixRows.isNotEmpty() && prefixRows.size < manyRows.size)
        assertEquals("t-active-priority", prefixRows.first().id)
        assertTrue(storage.cacheBytes() in 1L..(8L * 1024L * 1024L))
    }
}
