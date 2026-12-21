package ai.river.pilot.kit

import java.time.Instant
import java.time.ZoneId
import java.time.ZonedDateTime
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RequestSnoozesTest {
    private val zone = ZoneId.of("America/New_York")
    private val baseTime =
        ZonedDateTime.of(2026, 6, 15, 14, 30, 0, 0, zone).toInstant().toEpochMilli()

    @Test
    fun presetsComputeExpectedDeadlines() {
        assertEquals(baseTime + 3_600_000L, SnoozePreset.OneHour.untilMillis(baseTime, zone))
        assertEquals(baseTime + 3 * 3_600_000L, SnoozePreset.ThreeHours.untilMillis(baseTime, zone))
        val expectedTomorrow =
            ZonedDateTime.of(2026, 6, 16, 9, 0, 0, 0, zone).toInstant().toEpochMilli()
        assertEquals(expectedTomorrow, SnoozePreset.TomorrowMorning.untilMillis(baseTime, zone))
    }

    @Test
    fun snoozesPersistExpirePruneResolvedAndUnsnooze() {
        var now = baseTime
        var saved: String? = null
        val store = RequestSnoozes(save = { saved = it }, nowMillis = { now })

        store.snooze("host-a", "chief", "q1", SnoozePreset.OneHour, zone)
        store.snooze("host-a", "chief", "q2", SnoozePreset.ThreeHours, zone)
        assertTrue(store.isSnoozed("host-a", "chief", "q1"))
        assertTrue(store.isSnoozed("host-a", "chief", "q2"))
        assertEquals(baseTime + 3_600_000L, store.nextExpiryMillis())

        // Persisted state restores cleanly across launches.
        val restored = RequestSnoozes(saved = saved, nowMillis = { now })
        assertTrue(restored.isSnoozed("host-a", "chief", "q1"))
        assertTrue(restored.isSnoozed("host-a", "chief", "q2"))

        // Advancing past q1's deadline expires only q1.
        now = baseTime + 3_600_000L
        assertFalse(store.isSnoozed("host-a", "chief", "q1"))
        assertTrue(store.isSnoozed("host-a", "chief", "q2"))
        store.pruneExpired()
        assertEquals(baseTime + 3 * 3_600_000L, store.nextExpiryMillis())

        // Non-current (cached/offline) snapshots must not discard persisted snoozes.
        store.snooze("host-b", "t2", "q9", baseTime + 10 * 3_600_000L)
        val cachedOfflineHost =
            HostState(
                id = "host-a",
                name = "Mac",
                online = false,
                lastSeen = 0,
                syncGeneration = 0,
                snapshot =
                    Snapshot(
                        threads = emptyList(),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                    ),
            )
        store.pruneResolved(listOf(cachedOfflineHost))
        assertTrue(store.isSnoozed("host-a", "chief", "q2"))

        // Authoritative live snapshots prune resolved items; unloaded hosts keep theirs.
        val liveHost =
            HostState(
                id = "host-a",
                name = "Mac",
                online = true,
                lastSeen = 0,
                syncGeneration = 1,
                snapshot =
                    Snapshot(
                        threads = emptyList(),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                    ),
            )
        val unloadedHost = HostState(id = "host-b", name = "Linux", online = false, lastSeen = 0)
        store.pruneResolved(listOf(liveHost, unloadedHost))
        assertFalse(store.isSnoozed("host-a", "chief", "q2"))
        assertTrue(store.isSnoozed("host-b", "t2", "q9"))

        // Unsnoozing a thread or forgetting a host clears its entries.
        store.unsnoozeThread("host-b", "t2")
        assertFalse(store.isSnoozed("host-b", "t2", "q9"))
        assertNull(store.nextExpiryMillis())
    }

    @Test
    fun expiryLoopReschedulesWhenWakePrecedesWallClockDeadline() = runBlocking {
        var now = 500L
        val sleeps = mutableListOf<Long>()
        val store = RequestSnoozes(nowMillis = { now })
        store.snooze("host-a", "chief", "q1", untilEpochMillis = 1_000L)

        val job = launch {
            store.awaitAndPruneExpired { waitMillis ->
                sleeps.add(waitMillis)
                now = if (sleeps.size == 1) 900L else 1_000L
            }
        }
        store.state.first { it.until.isEmpty() }
        job.cancel()

        assertEquals(listOf(500L, 100L), sleeps)
        assertFalse(store.isSnoozed("host-a", "chief", "q1"))
        assertNull(store.nextExpiryMillis())
    }

    @Test
    fun advanceRequestRollsForwardAndWrapsAround() {
        assertEquals(
            1,
            ThreadTriage.advanceRequest("q2", listOf("q1", "q2", "q3"), listOf("q1", "q2", "q3")),
        )
        // Removing middle item advances to the next surviving item (q3, now at index 1).
        assertEquals(
            1,
            ThreadTriage.advanceRequest("q2", listOf("q1", "q2", "q3"), listOf("q1", "q3")),
        )
        // Removing last item wraps to the first surviving item (q1, index 0).
        assertEquals(
            0,
            ThreadTriage.advanceRequest("q3", listOf("q1", "q2", "q3"), listOf("q1", "q2")),
        )
        // Empty list stays at 0.
        assertEquals(0, ThreadTriage.advanceRequest("q1", listOf("q1"), emptyList()))
    }

    @Test
    fun needsInboxSeparatesSnoozedQuestionsFromOpenCount() {
        val question1 =
            Item(
                id = "q1",
                threadId = "chief",
                kind = ItemKind.Question,
                text = "First decision?",
                state = ItemState.Pending,
                at = Instant.ofEpochMilli(baseTime - 60_000L).toString(),
                request = ItemRequest("r1", false, listOf(Question("q1", "First decision?"))),
            )
        val question2 =
            Item(
                id = "q2",
                threadId = "chief",
                kind = ItemKind.Question,
                text = "Second decision?",
                state = ItemState.Pending,
                at = Instant.ofEpochMilli(baseTime - 30_000L).toString(),
                request = ItemRequest("r2", false, listOf(Question("q2", "Second decision?"))),
            )
        val host =
            HostState(
                id = "mac",
                name = "Mac",
                online = true,
                lastSeen = 0,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(
                                RiverPilotThread(
                                    id = "chief",
                                    title = "Chief of Staff",
                                    cwd = "/tmp",
                                    model = "m",
                                    placement = Placement.Active,
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                    delegate = true,
                                )
                            ),
                        items = listOf(question1, question2),
                        queued = emptyList(),
                        alerts = emptyMap(),
                    ),
            )
        val snoozed = SnoozedRequests().snooze("mac", "chief", "q1", baseTime + 3_600_000L)
        assertEquals(1, NeedsInbox.openCount(listOf(host), emptyMap(), snoozed, baseTime))
        val inbox = NeedsInbox.of(listOf(host), emptyMap(), snoozed, baseTime)
        assertEquals(listOf("q2"), inbox.requests.mapNotNull { it.item?.id })
        assertEquals(listOf("q1"), inbox.snoozed.mapNotNull { it.item?.id })
        assertFalse(inbox.isEmpty)

        // Once expired, q1 returns to open requests.
        val afterExpiry = NeedsInbox.of(listOf(host), emptyMap(), snoozed, baseTime + 3_600_000L)
        assertEquals(listOf("q1", "q2"), afterExpiry.requests.mapNotNull { it.item?.id })
        assertTrue(afterExpiry.snoozed.isEmpty())
    }

    @Test
    fun recheckPrunesExpiredAndReschedulesRemainingAfterDeepSleep() = runBlocking {
        var now = 0L
        val sleeps = mutableListOf<Long>()
        val firstSleepStarted = CompletableDeferred<Unit>()
        val secondSleepStarted = CompletableDeferred<Unit>()
        val store = RequestSnoozes(nowMillis = { now })
        store.snooze("host-a", "chief", "q1", untilEpochMillis = 1_000L)
        store.snooze("host-a", "chief", "q2", untilEpochMillis = 3_000L)

        val job = launch {
            store.awaitAndPruneExpired { waitMillis ->
                sleeps.add(waitMillis)
                if (sleeps.size == 1) {
                    firstSleepStarted.complete(Unit)
                    // Simulates deep sleep where an uptime-based Handler timer never fires.
                    CompletableDeferred<Unit>().await()
                } else {
                    secondSleepStarted.complete(Unit)
                    CompletableDeferred<Unit>().await()
                }
            }
        }
        firstSleepStarted.await()
        assertEquals(listOf(1_000L), sleeps)

        // Device sleeps past q1's deadline (1000) and halfway to q2's (3000), then foregrounds.
        now = 2_000L
        store.recheck()
        secondSleepStarted.await()

        assertFalse(store.isSnoozed("host-a", "chief", "q1"))
        assertTrue(store.isSnoozed("host-a", "chief", "q2"))
        assertEquals(listOf(1_000L, 1_000L), sleeps)
        job.cancel()
    }
}
