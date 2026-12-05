package ai.river.pilot.kit

import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The store loads the threads the user is likely to open next before they are opened. */
class PrefetchTest {
    private fun JsonObject.call(): String = getValue("call").jsonPrimitive.content

    private fun JsonObject.host(): String = getValue("host").jsonPrimitive.content

    private fun JsonObject.thread(): String = getValue("args").jsonObject.getValue("threadId").jsonPrimitive.content

    private fun ScriptedSocket.pages(host: String = Fixtures.MAC): List<String> =
        calls("transcript_page").filter { it.host() == host }.map { it.thread() }

    /**
     * Both hosts answer with `threads`, plus a pending question on `quiet-waiting`,
     * and a one-message page for whichever thread is asked.
     */
    private fun host(
        threads: List<RiverPilotThread>,
        failing: Set<String> = emptySet(),
    ): (JsonObject) -> JsonElement? {
        val template = Fixtures.legacySnapshot()
        val question = item("q", ItemKind.Question, ItemState.Pending, seq = 1, thread = "quiet-waiting")
        val snapshot = template.copy(threads = threads, items = listOf(question), queued = emptyList())
        return { frame ->
            when {
                frame.call() in failing -> FakeHost.error(frame, "${frame.call()} failed on purpose")
                frame.call() == "snapshot" -> FakeHost.result(frame, snapshot.toJson())
                frame.call() == "transcript_page" -> {
                    val thread = frame.thread()
                    FakeHost.result(frame, TranscriptPage(thread, listOf(item("m-$thread", ItemKind.User, seq = 5, thread = thread))).toJson())
                }
                else -> FakeHost.result(frame, JsonObject(emptyMap()))
            }
        }
    }

    private fun thread(
        id: String,
        status: ThreadStatus = ThreadStatus.Idle,
        unread: Boolean = false,
        placement: Placement = Placement.Active,
        lastUsedAt: String = "2026-10-19T17:00:00.000Z",
    ) = Fixtures.legacySnapshot().threads[0].copy(
        id = id,
        status = status,
        unread = unread,
        placement = placement,
        lastUsedAt = lastUsedAt,
        runningTools = null,
        compacting = null,
    )

    private val mixed =
        listOf(
            thread("quiet"),
            thread("unread", unread = true),
            thread("busy", status = ThreadStatus.Running, lastUsedAt = "2026-10-19T18:00:00.000Z"),
            thread("quiet-waiting"),
            thread("backlog-unread", unread = true, placement = Placement.Backlog),
        )

    @Test
    fun afterTheSnapshotThreadsWaitingOnTheUserThenUnreadThenBusyLoadWithoutBeingRead() =
        runTest {
            val harness = Harness(this, responder = host(mixed), prefetchLimit = 4)
            harness.connect(this)
            runCurrent()
            assertEquals(listOf("quiet-waiting", "unread", "busy"), harness.socket.pages())
            val unread = harness.store.transcript(ThreadKey(Fixtures.MAC, "unread"))
            assertTrue(unread.loaded)
            assertEquals(listOf("m-unread"), unread.items.map { it.id })
            assertEquals(true, harness.mac().thread("unread")?.unread, "loading a thread ahead does not read it")
            assertTrue(harness.socket.calls("act").isEmpty())
            assertFalse(ThreadKey(Fixtures.MAC, "quiet") in harness.store.transcripts.value)
        }

    @Test
    fun eachHostLoadsAtMostTheLimitAndOpeningOneUsesTheCache() =
        runTest {
            val threads = List(6) { thread("t$it", unread = true) }
            val harness = Harness(this, responder = host(threads), prefetchLimit = 2)
            harness.connect(this)
            runCurrent()
            assertEquals(2, harness.socket.pages(Fixtures.MAC).size)
            assertEquals(2, harness.socket.pages(Fixtures.MINI).size)
            val key = ThreadKey(Fixtures.MAC, harness.socket.pages().first())
            harness.store.ensureTranscript(key)
            runCurrent()
            assertEquals(4, harness.socket.calls("transcript_page").size, "an opened prefetched thread is not asked again")
            assertTrue(harness.store.transcript(key).loaded)
        }

    @Test
    fun prefetchedTranscriptsAreEvictedBeforeOpenedOnes() =
        runTest {
            val threads = List(12) { thread("t$it", unread = it < 4) }
            val harness = Harness(this, responder = host(threads), prefetchLimit = 4)
            val store = harness.store
            harness.connect(this)
            runCurrent()
            val prefetched = store.transcripts.value.keys.toSet()
            assertEquals(8, prefetched.size, "four per host fill the cache")
            val opened = (4 until 8).map { ThreadKey(Fixtures.MAC, "t$it") }
            for (key in opened) {
                store.ensureTranscript(key)
                runCurrent()
                store.releaseTranscript(key)
            }
            val cached = store.transcripts.value.keys
            assertEquals(8, cached.size)
            assertTrue(cached.containsAll(opened), "every thread the user opened is kept")
            assertEquals(4, cached.count { it in prefetched })
        }

    @Test
    fun aThreadThatTurnsBusyOrUnreadLoadsOnce() =
        runTest {
            val harness = Harness(this, responder = host(listOf(thread("quiet"))), prefetchLimit = 4)
            harness.connect(this)
            runCurrent()
            assertTrue(harness.socket.pages().isEmpty())
            val running =
                FakeHost.event(
                    buildJsonObject {
                        put("kind", "status")
                        put("threadId", "quiet")
                        put("status", "running")
                    },
                )
            harness.socket.deliver(running)
            runCurrent()
            harness.socket.deliver(running)
            runCurrent()
            assertEquals(listOf("quiet"), harness.socket.pages())
            assertTrue(harness.store.transcript(ThreadKey(Fixtures.MAC, "quiet")).loaded)
        }

    @Test
    fun aResyncRefreshesClosedTranscriptsWithoutClearingThem() =
        runTest {
            val harness = Harness(this, responder = host(listOf(thread("quiet"))), prefetchLimit = 4)
            val store = harness.store
            val key = ThreadKey(Fixtures.MAC, "quiet")
            harness.connect(this)
            store.ensureTranscript(key)
            runCurrent()
            store.releaseTranscript(key)
            store.resync(Fixtures.MAC)
            runCurrent()
            assertEquals(listOf("quiet", "quiet"), harness.socket.pages())
            assertEquals(2, store.transcript(key).generation)
            assertEquals(listOf("m-quiet"), store.transcript(key).items.map { it.id })
        }

    @Test
    fun aFailedPrefetchLeavesNothingBehindAndOpeningTriesAgain() =
        runTest {
            val harness = Harness(this, responder = host(mixed, failing = setOf("transcript_page")), prefetchLimit = 4)
            val store = harness.store
            harness.connect(this)
            runCurrent()
            assertEquals(3, harness.socket.pages().size)
            assertTrue(store.transcripts.value.keys.none { it.host == Fixtures.MAC })
            assertNull(store.error.value)
            harness.socket.responder = host(mixed)
            val key = ThreadKey(Fixtures.MAC, "unread")
            store.ensureTranscript(key)
            runCurrent()
            assertNotNull(store.transcript(key).items.firstOrNull { it.id == "m-unread" })
        }
}
