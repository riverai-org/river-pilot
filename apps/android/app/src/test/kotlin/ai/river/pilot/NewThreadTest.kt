package ai.river.pilot

import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.HostInfo
import ai.river.pilot.kit.NewThreadOptions
import ai.river.pilot.kit.RelayError
import ai.river.pilot.kit.RelayTransport
import ai.river.pilot.kit.RelayUpdate
import ai.river.pilot.kit.RemoteFolder
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStore
import ai.river.pilot.kit.UsageEvent
import ai.river.pilot.kit.UsageSink
import ai.river.pilot.kit.toJson
import java.io.File
import java.util.UUID
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

@OptIn(ExperimentalCoroutinesApi::class)
class NewThreadTest {
    @get:Rule val temporary = TemporaryFolder()
    private val options =
        NewThreadOptions("desktop", "warp", "/repo", true, " branch ", "model", "high", 200_000)
    private val files = listOf(Attachment("/saved/item", "a.pdf", "application/pdf"))

    @Test
    fun restartAfterLostReplyPinsTheWholeRequestBeforeCallingTheComputer() = runTest {
        fun reopen(): MessageDraft {
            val drafts =
                MessageDrafts(
                    temporary.root,
                    "relay",
                    backgroundScope,
                    StandardTestDispatcher(testScheduler),
                )
            return drafts.editor(null).also {
                it.enter()
                runCurrent()
            }
        }
        val first = reopen()
        first.creation = options
        first.attachments = files
        first.text = "Prompt\nwith two lines"
        val original = options.request(first.requestId, first.text, files)
        val lost = runCatching {
            first.startThread(options) { start ->
                val disk = readDraft(temporary.root.walk().single { it.name == "new-message" })
                assertEquals(first.requestId, disk.request)
                assertEquals(options, disk.content.creation)
                assertTrue(disk.content.attempted)
                assertEquals(original, start)
                throw RelayError.ConnectionLost(start.call, start.host)
            }
        }
        assertTrue(lost.exceptionOrNull() is RelayError.ConnectionLost)
        first.leave()
        val retry = reopen()
        assertTrue(retry.attempted)
        val redirected = runCatching {
            retry.startThread(NewThreadOptions("other")) { throw AssertionError("redirected") }
        }
        assertTrue(redirected.exceptionOrNull() is IllegalStateException)
        retry.text += " "
        retry.startThread(checkNotNull(retry.creation)) { repeated ->
            assertEquals(original, repeated)
            ThreadKey(repeated.host, repeated.id)
        }
        assertEquals("", retry.text)
        assertNull(retry.creation)
        assertTrue(retry.attachments.isEmpty())
    }

    @Test
    fun failedCheckpointNeverInvokesHostAndChangedSettingsRotateIds() = runTest {
        val draft =
            MessageDrafts(
                    temporary.root,
                    "relay",
                    backgroundScope,
                    StandardTestDispatcher(testScheduler),
                    maxFiles = 0,
                )
                .editor(null)
        draft.enter()
        runCurrent()
        draft.text = "Prompt"
        val result = runCatching {
            draft.startThread(options) { throw AssertionError("sent before saving") }
        }
        assertTrue(result.exceptionOrNull() is IllegalStateException)
        assertEquals(DraftProblem.Full, draft.problem)
        assertEquals("Prompt", draft.text)
        val before = draft.requestId
        draft.creation = options.copy(branch = "other")
        assertFalse(draft.attempted)
        assertNotEquals(before, draft.requestId)
    }

    @Test
    fun optionsAreNotDowngradedAndAttachmentOnlyStartsAreValid() {
        val start = options.request("draft", "", files)
        assertEquals("create_thread_with_options", start.call)
        assertEquals(
            buildJsonObject {
                put("id", start.id)
                put("request", start.request)
                put("prompt", "")
                put("warp", "warp")
                put("cwd", "/repo")
                put("createWorktree", true)
                put("branch", "branch")
                put("model", "model")
                put("effort", "high")
                put("contextWindow", 200_000)
                put("attachments", files.toJson())
            },
            start.args(),
        )
        val plain =
            NewThreadOptions("host", "warp", branch = "inactive")
                .request("draft", "message", emptyList())
        assertEquals("create_thread", plain.call)
        assertEquals(setOf("id", "request", "prompt", "warp"), plain.args().keys)
        assertEquals(
            "create_thread_with_options",
            plain.copy(prompt = "", attachments = files).call,
        )
    }

    private class Relay : RelayTransport {
        override val url = "relay"
        override val updates = Channel<RelayUpdate>(Channel.UNLIMITED)
        override val hostConnections = MutableStateFlow(emptyMap<String, ConnectionState>())
        override val openUpdate = RelayUpdate.State(ConnectionState.Open)

        override suspend fun start() {
            updates.send(openUpdate)
        }

        override suspend fun close() {
            updates.close()
        }

        override suspend fun networkSwitched() = false

        override suspend fun reconnectNow(fresh: Boolean) = false

        val calls = mutableListOf<Triple<String, String, JsonElement>>()
        var fail: Exception? = null
        var nextAnswer: CompletableDeferred<Unit>? = null
        var capable = true
        var attachments = true
        var modelSettings = true

        override suspend fun callOn(
            host: String,
            name: String,
            args: JsonElement,
            on: RelayUpdate.State?,
        ): JsonElement {
            assertTrue(on === openUpdate)
            return call(host, name, args)
        }

        suspend fun hosts(vararg ids: String) {
            updates.send(RelayUpdate.Hosts(ids.map { HostInfo(it, it, 1, "1") }))
        }

        override suspend fun call(host: String, name: String, args: JsonElement): JsonElement {
            if (name == "snapshot")
                return Snapshot(
                        emptyList(),
                        emptyList(),
                        emptyList(),
                        emptyMap(),
                        capabilities =
                            Capabilities(
                                newThreads = capable,
                                attachments = attachments,
                                modelSettings = modelSettings,
                            ),
                    )
                    .toJson()
            if (name == "list_dir") {
                assertEquals("desktop", host)
                assertEquals(JsonObject(mapOf("path" to JsonPrimitive("/repo"))), args)
                return RemoteFolder("/repo", listOf(RemoteFolder.Entry("src", "/repo/src", true)))
                    .toJson()
            }
            if (name == "create_thread" || name == "create_thread_with_options") {
                calls += Triple(host, name, args)
                nextAnswer?.also { nextAnswer = null }?.await()
                fail?.let { throw it }
            }
            return JsonObject(emptyMap())
        }
    }

    private fun TestScope.open(relay: Relay): ThreadStore =
        ThreadStore(
                relay,
                backgroundScope,
                StandardTestDispatcher(testScheduler),
                storageDirectory = temporary.root,
            )
            .also {
                it.start()
                runCurrent()
            }

    @Test
    fun startsCountOnceAfterDurableQueueOrAcceptanceNotRefusalOrReplay() = runTest {
        val events = mutableListOf<UsageEvent>()
        val relay = Relay()
        val store = open(relay)
        store.usage = UsageSink { events += it }
        val start = options.request("draft", "private", files)
        repeat(2) { store.threadStarts.submit(start) }
        assertEquals(listOf(UsageEvent.ThreadStarted(true)), events)
        relay.hosts(start.host)
        runCurrent()
        assertTrue(store.threadStarts.queued.value.isEmpty())
        val online = options.request("next", "private", files)
        relay.fail = RelayError.HostError(online.call, online.host, "Unsupported")
        assertTrue(runCatching { store.threadStarts.submit(online) }.isFailure)
        relay.fail = null
        assertEquals(online.host, store.threadStarts.submit(online)?.host)
        assertEquals(
            listOf(UsageEvent.ThreadStarted(true), UsageEvent.ThreadStarted(false)),
            events,
        )
    }

    @Test
    fun onlyTheTargetSnapshotReplaysAfterRestartAndRefusalRequiresExplicitRetry() = runTest {
        val one = options.request("one", "", files)
        val two = NewThreadOptions("desktop").request("two", "later", emptyList())
        val first = open(Relay()).threadStarts
        assertNull(first.submit(one))
        assertNull(first.submit(one))
        assertNull(first.submit(two))
        val relay = Relay()
        val store = open(relay)
        val starts = store.threadStarts
        assertEquals(listOf(one, two), starts.queued.value.map { it.start })
        relay.hosts("laptop")
        runCurrent()
        assertTrue(relay.calls.isEmpty())
        starts.discard(two.id)
        runCurrent()
        relay.fail = RelayError.HostError(one.call, one.host, "Unsupported")
        relay.hosts("laptop", "desktop")
        runCurrent()
        assertEquals(Triple(one.host, one.call, one.args()), relay.calls.single())
        assertTrue(starts.queued.value.single().failed)
        assertEquals("Unsupported", starts.queued.value.single().refusal)
        assertEquals("/repo/src", store.listFolder(one.host, "/repo").entries.single().path)
        val next = Relay()
        val restored = open(next).threadStarts
        assertEquals("Unsupported", restored.queued.value.single().refusal)
        next.hosts("desktop")
        runCurrent()
        assertTrue(next.calls.isEmpty())
        restored.retry(one.id)
        runCurrent()
        assertEquals(relay.calls, next.calls)
        assertTrue(open(Relay()).threadStarts.queued.value.isEmpty())
    }

    @Test
    fun hubCopyCannotStartAThreadAndPruningItDoesNotForgetTheQueuedRequest() = runTest {
        val relay = Relay()
        val store = open(relay)
        val start = options.request("draft", "work", files)
        store.threadStarts.submit(start)
        relay.updates.send(
            RelayUpdate.Hosts(listOf(HostInfo(start.host, "Desktop", 1, "1", online = false)))
        )
        runCurrent()
        assertTrue(store.host(start.host)?.hubCopy == true)
        assertTrue(relay.calls.isEmpty())
        relay.hosts()
        runCurrent()
        store.pruneUnownedCachedHosts(emptySet())
        runCurrent()
        assertNull(store.host(start.host))
        assertFalse(store.threadStarts.queued.value.single().failed)
        relay.hosts(start.host)
        runCurrent()
        assertEquals(Triple(start.host, start.call, start.args()), relay.calls.single())
        assertTrue(store.threadStarts.queued.value.isEmpty())
    }

    @Test
    fun lostQueuedReplyWaitsForReconnectAndNeverDowngradesOnAnOldHost() = runTest {
        val relay = Relay()
        val starts = open(relay).threadStarts
        val start = options.request("draft", "work", files)
        starts.submit(start)
        relay.fail = RelayError.ConnectionLost(start.call, start.host)
        relay.hosts("desktop")
        runCurrent()
        assertEquals(1, relay.calls.size)
        assertFalse(starts.queued.value.single().failed)
        relay.hosts("laptop")
        runCurrent()
        relay.fail = null
        relay.capable = false
        relay.hosts("desktop")
        runCurrent()
        assertEquals(1, relay.calls.size)
        assertTrue(starts.queued.value.single().failed)
        relay.hosts()
        runCurrent()
        relay.capable = true
        starts.retry(start.id)
        runCurrent()
        relay.hosts("desktop")
        runCurrent()
        assertEquals(2, relay.calls.size)
        assertEquals(relay.calls.first(), relay.calls.last())
        assertTrue(starts.queued.value.isEmpty())
    }

    @Test
    fun slowHostDoesNotBlockAnotherAndReconnectDuringItsLostReplyResumesInOrder() = runTest {
        val relay = Relay()
        val starts = open(relay).threadStarts
        val first = options.request("one", "first", files)
        val second = options.request("two", "second", files)
        val other = NewThreadOptions("laptop").request("three", "third", emptyList())
        listOf(first, second, other).forEach { starts.submit(it) }
        val answer = CompletableDeferred<Unit>()
        relay.nextAnswer = answer
        relay.hosts("desktop", "laptop")
        runCurrent()
        assertEquals(listOf(first.args(), other.args()), relay.calls.map { it.third })
        assertEquals(setOf(first.id), starts.busy.value)
        relay.hosts("laptop")
        runCurrent()
        relay.hosts("desktop", "laptop")
        runCurrent()
        assertEquals(2, relay.calls.size)
        answer.completeExceptionally(RelayError.HostError(first.call, first.host, "Lost route"))
        runCurrent()
        assertEquals(
            listOf(first.args(), other.args(), first.args(), second.args()),
            relay.calls.map { it.third },
        )
        assertTrue(starts.queued.value.isEmpty())
    }

    @Test
    fun forgettingRequiresDurableExplicitRetryEvenIfTheSameComputerIsPairedAgain() = runTest {
        val store = open(Relay())
        val start = options.request("draft", "work", files)
        store.threadStarts.submit(start)
        store.forgetHosts(setOf("desktop"))
        runCurrent()
        val repaired = Relay()
        val queue = open(repaired).threadStarts
        repaired.hosts("desktop")
        runCurrent()
        assertTrue(repaired.calls.isEmpty())
        assertTrue(queue.queued.value.single().failed)
        queue.retry(start.id)
        runCurrent()
        assertEquals(Triple(start.host, start.call, start.args()), repaired.calls.single())
    }

    @Test
    fun changedPairingAndRemovedCapabilitiesEachBlockReplayUntilRetry() = runTest {
        val relay = Relay()
        val starts = open(relay).threadStarts
        val start = options.request("draft", "work", files)
        starts.pairedDevice = { "first" }
        starts.submit(start)
        starts.pairedDevice = { "replacement" }
        relay.hosts("desktop")
        runCurrent()
        assertTrue(starts.queued.value.single().failed)
        for (attachments in listOf(true, false)) {
            relay.hosts()
            runCurrent()
            relay.attachments = attachments
            relay.modelSettings = !attachments
            starts.retry(start.id)
            runCurrent()
            relay.hosts("desktop")
            runCurrent()
            assertTrue(starts.queued.value.single().failed)
        }
        assertTrue(relay.calls.isEmpty())
    }

    @Test
    fun failedQueueWriteDoesNotPublishOrReplayAnUncommittedStart() = runTest {
        val relay = Relay()
        val starts = open(relay).threadStarts
        val directory =
            File(temporary.root, UUID.nameUUIDFromBytes(relay.url.toByteArray()).toString())
        assertTrue(File(directory, "thread-starts.json.tmp").mkdirs())
        assertTrue(runCatching { starts.submit(options.request("draft", "work", files)) }.isFailure)
        assertTrue(starts.storageProblem.value)
        relay.hosts("desktop")
        runCurrent()
        assertTrue(starts.queued.value.isEmpty())
        assertTrue(relay.calls.isEmpty())
    }

    @Test
    fun folderParentStopsAtTheRemoteRoot() {
        assertNull(RemoteFolder("/").parent)
        assertEquals("/", RemoteFolder("/repo").parent)
        assertEquals("C:\\", RemoteFolder("C:\\repo").parent)
        assertNull(RemoteFolder("C:\\").parent)
    }
}
