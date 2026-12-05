package ai.river.pilot.kit

import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** A snapshot asked for with `retired: false`: retired threads with nothing open come as titles. */
class RetiredTitlesTest {
    private val retired = ThreadKey(Fixtures.MAC, Fixtures.RETIRED)

    /** The fixture snapshot as a host answers `retired: false`: its retired thread is a title, not a row. */
    private fun lean(): JsonObject {
        val snapshot = Fixtures.snapshotJson()
        val threads = snapshot.getValue("threads").jsonArray.filter { it.jsonObject.getValue("id").jsonPrimitive.content != Fixtures.RETIRED }
        return JsonObject(
            snapshot + ("threads" to JsonArray(threads)) + ("retired" to JsonPrimitive(false)) +
                ("retiredTitles" to buildJsonObject { put(Fixtures.RETIRED, "Old work") }),
        )
    }

    @Test
    fun theThreadListIsAskedForWithoutRetiredRows() =
        runTest {
            val harness = Harness(this)
            harness.connect(this)
            val asked = harness.socket.calls("snapshot")
            assertEquals(2, asked.size)
            assertTrue(asked.all { it.getValue("args").jsonObject["retired"] == JsonPrimitive(false) })
        }

    @Test
    fun aRetiredThreadSentAsATitleIsStillAThreadOfItsHost() =
        runTest {
            val harness = Harness(this, responder = FoldedHost(snapshot = lean()))
            harness.connect(this)
            val mac = harness.mac()
            assertTrue(mac.snapshot?.threads?.none { it.id == Fixtures.RETIRED } == true)

            val row = mac.thread(Fixtures.RETIRED)
            assertEquals("Old work", row?.title)
            assertEquals(Placement.Retired, row?.placement)
            assertEquals(ThreadStatus.Idle, row?.status)
            assertEquals(false, row?.unread)
            assertEquals("Old work", mac.snapshot?.titles?.get(Fixtures.RETIRED))
            assertTrue(Fixtures.RETIRED in mac.snapshot?.owned.orEmpty())
            assertEquals(Fixtures.MAC, harness.store.hosts.value.owner(Fixtures.RETIRED, fallback = "none"))
            assertTrue(SidebarOrdering.threads(mac).none { it.id == Fixtures.RETIRED }, "it is not in the thread list")
            assertNotEquals(ThreadSyncStatus.Gone, harness.store.currentSyncStatus(retired))

            // Opening it asks its host for its messages, as for a thread with a row.
            harness.store.ensureTranscript(retired)
            runCurrent()
            assertTrue(harness.socket.calls("turns").any { it.getValue("args").jsonObject["threadId"] == JsonPrimitive(Fixtures.RETIRED) })
        }

    @Test
    fun aDeletedRetiredThreadLosesItsTitle() =
        runTest {
            val harness = Harness(this, responder = FoldedHost(snapshot = lean()))
            harness.connect(this)
            harness.socket.deliver(
                FakeHost.event(
                    buildJsonObject {
                        put("kind", "threadDeleted")
                        put("threadId", Fixtures.RETIRED)
                        put("deleted", true)
                    },
                ),
            )
            runCurrent()
            assertNull(harness.mac().thread(Fixtures.RETIRED))
            assertNull(harness.mac().snapshot?.retiredTitles?.get(Fixtures.RETIRED))
        }

    @Test
    fun aHostThatSendsEveryRowIsReadAsBefore() =
        runTest {
            // A host from before `retired: false` ignores the argument and sends each retired thread as a row.
            val harness = Harness(this)
            harness.connect(this)
            assertNull(harness.mac().snapshot?.retiredTitles)
            assertEquals(Placement.Retired, harness.mac().thread(Fixtures.RETIRED)?.placement)
        }
}
