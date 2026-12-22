package ai.river.pilot.kit

import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertTrue
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

class PlacementUndoTest {
    private val first = ThreadKey(Fixtures.MAC, "a")
    private val second = ThreadKey(Fixtures.MINI, "a")
    private val other = ThreadKey(Fixtures.MAC, "b")
    private var capable = setOf(Fixtures.MAC, Fixtures.MINI)
    private var stalled: String? = null

    private fun TestScope.connected() =
        Harness(
                this,
                responder = { call ->
                    when (call.text("call")) {
                        "snapshot" -> {
                            val reply =
                                Fixtures.legacySnapshot()
                                    .copy(
                                        capabilities =
                                            Capabilities(
                                                placementEdits = true,
                                                placementUndo =
                                                    true.takeIf { call.text("host") in capable },
                                            ),
                                        threads =
                                            listOf(
                                                thread("a"),
                                                thread("b"),
                                                thread("child", parent = "b"),
                                            ),
                                        sidebarThreads = null,
                                    )
                            if (call.text("host") == stalled) null
                            else FakeHost.result(call, reply.toJson())
                        }
                        "command" -> null
                        else -> FakeHost.responder()(call)
                    }
                },
            )
            .also { it.connect(this) }

    private fun JsonObject.text(key: String) = getValue(key).jsonPrimitive.content

    private val JsonObject.args
        get() = getValue("args").jsonObject

    private val JsonObject.action
        get() = args.getValue("action").jsonObject

    private val Harness.commands
        get() = socket.calls("command")

    private val Harness.history
        get() = store.placementUndo

    private val Harness.moves
        get() = history.moves.value

    private fun Harness.place(key: ThreadKey, target: Placement = Placement.Backlog) =
        history.place(key, Placement.Active, target) { false }

    private fun Harness.accept(call: JsonObject, placement: Placement) =
        socket.deliver(
            FakeHost.result(call, thread(call.action.text("id"), placement = placement).toJson())
        )

    private fun Harness.refuse(call: JsonObject) =
        socket.deliver(FakeHost.result(call, buildJsonObject { put("placementRefused", true) }))

    private fun TestScope.backlogThenRetire(h: Harness) {
        h.place(first)
        runCurrent()
        h.accept(h.commands.single(), Placement.Backlog)
        h.socket.deliver(
            FakeHost.event(
                buildJsonObject {
                    put("kind", "thread")
                    put("threadId", first.thread)
                    put("thread", thread(first.thread, placement = Placement.Backlog).toJson())
                }
            )
        )
        runCurrent()
        h.history.place(first, Placement.Backlog, Placement.Retired) { false }
        runCurrent()
        assertEquals("backlog", h.commands.last().action.text("from"))
    }

    @Test
    fun rapidUndoReservesInTapOrderEvenBeforeOwnerReceipts() = runTest {
        val h = connected()
        val events = mutableListOf<UsageEvent>()
        h.store.usage = UsageSink { events += it }
        h.place(first)
        h.place(first)
        h.place(second, Placement.Retired)
        runCurrent()
        val (a, b) = h.commands
        assertEquals(2, h.commands.size)
        assertEquals(listOf(second, first), h.moves.map { it.key })
        assertTrue(h.moves.all { it.pending })
        assertEquals(Fixtures.MINI, b.text("host"))
        assertEquals(setOf("action", "id", "from", "placement", "token"), b.action.keys)
        assertEquals("place_with_undo", b.action.text("action"))
        assertEquals("active", b.action.text("from"))
        assertEquals("retired", b.action.text("placement"))
        assertEquals("backlog", a.action.text("placement"))
        assertEquals(UUID.fromString(b.action.text("token")).toString(), h.moves.first().token)
        assertNotEquals(a.action.text("token"), b.action.text("token"))
        assertTrue(h.history.undoLatest())
        assertTrue(h.history.undoLatest())
        assertFalse(h.history.undoLatest())
        h.accept(a, Placement.Backlog)
        runCurrent()
        val undoA = h.commands.last()
        assertEquals(Fixtures.MAC, undoA.text("host"))
        assertEquals(a.action.text("token"), undoA.action.text("token"))
        assertEquals("undo_placement", undoA.action.text("action"))
        h.accept(b, Placement.Retired)
        runCurrent()
        val undoB = h.commands.last()
        assertEquals(Fixtures.MINI, undoB.text("host"))
        assertEquals(setOf("action", "id", "token"), undoB.action.keys)
        assertEquals("undo_placement", undoB.action.text("action"))
        assertEquals(b.action.text("token"), undoB.action.text("token"))
        assertNotEquals(b.args["command"], undoB.args["command"])
        h.accept(undoB, Placement.Active)
        h.accept(undoA, Placement.Active)
        runCurrent()
        assertTrue(h.moves.isEmpty())
        assertTrue(h.socket.calls("act").isEmpty())
        assertEquals(
            listOf<UsageEvent>(
                UsageEvent.ThreadMenuAction(UsageEvent.ThreadAction.MoveBacklog),
                UsageEvent.ThreadMenuAction(UsageEvent.ThreadAction.Retire),
            ),
            events,
        )
    }

    @Test
    fun countdownResetsAndPausesButEachTokenExpiresEvenWhileExpanded() = runTest {
        val h = connected()
        h.place(first)
        runCurrent()
        h.accept(h.commands.last(), Placement.Backlog)
        runCurrent()
        advanceTimeBy(6_000)
        assertEquals(.25f, h.history.fraction())
        h.place(other, Placement.Retired)
        runCurrent()
        h.accept(h.commands.last(), Placement.Retired)
        runCurrent()
        advanceTimeBy(4_000)
        h.history.pause(true)
        advanceTimeBy(20_000)
        assertEquals(.5f, h.history.fraction())
        h.history.pause(false)
        advanceTimeBy(3_999)
        assertTrue(h.moves.all { it.visible })
        advanceTimeBy(2)
        assertTrue(h.moves.none { it.visible })
        h.history.review()
        h.history.pause(true)
        advanceTimeBy(300_001 - testScheduler.currentTime)
        assertEquals(other, h.moves.single().key)
        assertTrue(h.moves.single().visible)
        h.history.dismiss()
        assertFalse(h.moves.single().visible)
        assertTrue(h.history.undoLatest())
        runCurrent()
        assertEquals("undo_placement", h.commands.last().action.text("action"))
        h.socket.deliver(FakeHost.error(h.commands.last(), "Busy"))
        runCurrent()
        assertTrue(h.moves.single().visible && h.moves.single().retryUndo)
        assertTrue(h.history.errors.value.isEmpty())
        advanceTimeBy(6_000)
        assertFalse(h.history.undoLatest())
        assertTrue(h.moves.isEmpty())
    }

    @Test
    fun ownerDowngradeDuringDraftCheckAndUnpairDuringCommandCannotFallBackOrResurrect() = runTest {
        val h = connected()
        val gate = CompletableDeferred<Boolean>()
        h.history.place(other, Placement.Active, Placement.Retired) { family ->
            assertTrue(ThreadKey(Fixtures.MAC, "child") in family)
            gate.await()
        }
        runCurrent()
        capable = setOf(Fixtures.MINI)
        h.store.resync(Fixtures.MAC)
        runCurrent()
        gate.complete(false)
        runCurrent()
        assertTrue(h.moves.isEmpty())
        assertTrue(h.history.errors.value.isNotEmpty())
        assertTrue(h.commands.isEmpty())
        h.place(second)
        runCurrent()
        h.store.forgetHosts(setOf(Fixtures.MINI))
        h.accept(h.commands.single(), Placement.Backlog)
        runCurrent()
        assertTrue(h.moves.isEmpty())
        assertTrue(h.socket.calls("act").isEmpty())
    }

    @Test
    fun unsentDraftBlocksRetireAndMalformedReceiptsRequireRetryWithSameId() = runTest {
        val h = connected()
        h.history.place(other, Placement.Active, Placement.Retired) { family ->
            family.any { it.thread == "child" }
        }
        runCurrent()
        assertEquals(listOf(PlacementUndo.UNSENT_WORK), h.history.errors.value)
        assertTrue(h.commands.isEmpty())
        h.place(first)
        runCurrent()
        val a = h.commands.single()
        h.accept(a, Placement.Active)
        runCurrent()
        assertTrue(h.moves.single().uncertain)
        assertTrue(h.history.undoLatest())
        runCurrent()
        assertEquals(a.args, h.commands.last().args)
        h.accept(h.commands.last(), Placement.Backlog)
        runCurrent()
        val undo = h.commands.last()
        assertEquals("undo_placement", undo.action.text("action"))
        h.socket.deliver(FakeHost.result(undo, JsonObject(emptyMap())))
        runCurrent()
        assertFalse(h.moves.single().undoing)
        assertFalse(h.history.undoLatest())
        assertTrue(h.history.undo(h.moves.single().token))
        runCurrent()
        assertEquals(undo.args, h.commands.last().args)
        h.socket.deliver(
            FakeHost.result(h.commands.last(), buildJsonObject { put("repeated", true) })
        )
        runCurrent()
        assertTrue(h.moves.isEmpty())
    }

    @Test
    fun timeoutBeforeDelayedCommitReplaysForwardReceiptBeforePendingUndo() = runTest {
        val h = connected()
        h.place(first, Placement.Retired)
        runCurrent()
        val original = h.commands.single()
        assertTrue(h.history.undoLatest())
        advanceTimeBy(20_001)
        runCurrent()
        val replay = h.commands.last()
        assertEquals(2, h.commands.size)
        assertEquals(original.args, replay.args)
        assertTrue(h.moves.single().undoing)
        // The delayed command commits after the owner's refresh still showed Active.
        h.accept(original, Placement.Retired)
        runCurrent()
        assertEquals(2, h.commands.size)
        h.socket.deliver(
            FakeHost.result(
                replay,
                buildJsonObject {
                    put("repeated", true)
                    put("id", first.thread)
                    put("rev", 4)
                },
            )
        )
        runCurrent()
        val undo = h.commands.last()
        assertEquals("undo_placement", undo.action.text("action"))
        assertEquals(original.action["token"], undo.action["token"])
        h.accept(undo, Placement.Active)
        runCurrent()
        assertTrue(h.moves.isEmpty())
    }

    @Test
    fun forwardedErrorAndStaleSnapshotRetainTokenUntilOriginalReceiptSettles() = runTest {
        val h = connected()
        h.place(other, Placement.Retired)
        runCurrent()
        val original = h.commands.single()
        h.socket.deliver(FakeHost.error(original, "Forwarded call failed"))
        runCurrent()
        assertEquals(
            Placement.Active,
            h.store.host(other.host)?.snapshot?.threadById(other.thread)?.placement,
        )
        assertTrue(h.moves.single().uncertain)
        assertTrue(h.history.undoLatest())
        runCurrent()
        assertEquals(original.args, h.commands.last().args)
        h.socket.deliver(FakeHost.error(h.commands.last(), "Forwarded call failed again"))
        runCurrent()
        assertTrue(h.moves.single().retryUndo)
        assertTrue(h.history.undo(h.moves.single().token))
        runCurrent()
        assertEquals(original.args, h.commands.last().args)
        h.accept(h.commands.last(), Placement.Retired)
        runCurrent()
        assertEquals("undo_placement", h.commands.last().action.text("action"))
        h.accept(h.commands.last(), Placement.Active)
        runCurrent()
        assertTrue(h.moves.isEmpty())
    }

    @Test
    fun refusedForwardReleasesThePreviousMoveOnTheSameThread() = runTest {
        val h = connected()
        backlogThenRetire(h)
        val older = h.moves.last()
        h.refuse(h.commands.last())
        runCurrent()
        assertEquals(older, h.moves.single())
        assertTrue(h.history.undoLatest())
        runCurrent()
        assertEquals(older.token, h.commands.last().action.text("token"))
        h.accept(h.commands.last(), Placement.Active)
        runCurrent()
        assertTrue(h.moves.isEmpty())
    }

    @Test
    fun refusalOnForwardReplaySkipsItsInverseAndDrainsOlderQueuedUndo() = runTest {
        val h = connected()
        backlogThenRetire(h)
        val original = h.commands.last()
        h.socket.deliver(FakeHost.error(original, "placementRefused"))
        runCurrent()
        assertTrue(h.moves.first().uncertain)
        h.moves.forEach { assertTrue(h.history.undo(it.token)) }
        runCurrent()
        val replay = h.commands.last()
        assertEquals(original.args, replay.args)
        h.refuse(replay)
        runCurrent()
        assertEquals(4, h.commands.size)
        val inverse = h.commands.last()
        assertEquals("undo_placement", inverse.action.text("action"))
        assertEquals(h.commands.first().action["token"], inverse.action["token"])
        h.accept(inverse, Placement.Active)
        runCurrent()
        assertTrue(h.moves.isEmpty())
    }

    @Test
    fun onlyAnOwnerRefusalReplacesTheInverseReceipt() = runTest {
        val h = connected()
        h.place(first)
        runCurrent()
        h.accept(h.commands.single(), Placement.Backlog)
        runCurrent()
        val token = h.moves.single().token
        assertTrue(h.history.undo(token))
        runCurrent()
        val undo = h.commands.last()
        h.socket.deliver(FakeHost.error(undo, "placementRefused"))
        advanceTimeBy(100)
        assertTrue(h.moves.single().uncertain)
        assertTrue(h.history.undo(token))
        runCurrent()
        assertEquals(undo.args, h.commands.last().args)
        fun retryMalformed(reply: JsonObject) {
            h.socket.deliver(FakeHost.result(h.commands.last(), reply))
            advanceTimeBy(100)
            assertTrue(h.moves.single().uncertain)
            assertTrue(h.history.undo(token))
            runCurrent()
            assertEquals(undo.args, h.commands.last().args)
        }
        retryMalformed(buildJsonObject { put("placementRefused", "true") })
        retryMalformed(
            buildJsonObject {
                put("placementRefused", true)
                put("id", first.thread)
            }
        )
        retryMalformed(
            buildJsonObject {
                put("placementRefused", true)
                put("repeated", true)
            }
        )
        h.refuse(h.commands.last())
        advanceTimeBy(100)
        assertTrue(h.moves.single().retryUndo)
        assertFalse(h.moves.single().uncertain)
        assertTrue(h.history.undo(token))
        runCurrent()
        val fresh = h.commands.last()
        assertEquals(undo.action, fresh.action)
        val previous = undo.args.getValue("command").jsonObject
        val next = fresh.args.getValue("command").jsonObject
        assertNotEquals(previous["id"], next["id"])
        assertNotEquals(previous["at"], next["at"])
        h.accept(fresh, Placement.Active)
        runCurrent()
        assertTrue(h.moves.isEmpty())
    }

    @Test
    fun acceptedUndoSurvivesLocalDeadlineWhileReplayingAnUnconfirmedMove() = runTest {
        val h = connected()
        backlogThenRetire(h)
        val forward = h.commands.last()
        h.socket.deliver(FakeHost.error(forward, "Forwarding failed"))
        advanceTimeBy(299_999)
        assertTrue(h.history.undoLatest())
        assertTrue(h.history.undoLatest())
        runCurrent()
        val replay = h.commands.last()
        assertEquals(forward.args, replay.args)
        advanceTimeBy(2)
        assertEquals(2, h.moves.size)
        assertTrue(h.moves.all { it.undoing })
        h.accept(replay, Placement.Retired)
        runCurrent()
        val undo = h.commands.last()
        assertEquals("undo_placement", undo.action.text("action"))
        assertEquals(forward.action["token"], undo.action["token"])
        h.accept(undo, Placement.Backlog)
        runCurrent()
        assertEquals(h.commands.first().action["token"], h.commands.last().action["token"])
        h.accept(h.commands.last(), Placement.Active)
        runCurrent()
        assertTrue(h.moves.isEmpty())
        assertTrue(h.history.errors.value.isEmpty())
    }

    @Test
    fun pendingForwardCheckDoesNotBlockAnotherThreadOnTheSameComputer() = runTest {
        val h = connected()
        h.place(first)
        runCurrent()
        h.accept(h.commands.single(), Placement.Backlog)
        val check = CompletableDeferred<Boolean>()
        h.history.place(other, Placement.Active, Placement.Retired) { check.await() }
        runCurrent()
        h.moves.forEach { assertTrue(h.history.undo(it.token)) }
        runCurrent()
        val undo = h.commands.last()
        assertEquals(first.thread, undo.action.text("id"))
        assertEquals("undo_placement", undo.action.text("action"))
        h.accept(undo, Placement.Active)
        runCurrent()
        assertEquals(other, h.moves.single().key)
        check.complete(false)
        runCurrent()
        h.accept(h.commands.last(), Placement.Retired)
        runCurrent()
        assertEquals("undo_placement", h.commands.last().action.text("action"))
        assertEquals(other.thread, h.commands.last().action.text("id"))
        h.accept(h.commands.last(), Placement.Active)
        runCurrent()
        assertTrue(h.moves.isEmpty())
        assertTrue(h.history.errors.value.isEmpty())
    }

    @Test
    fun stalledSnapshotDoesNotBlockUndoOnAnotherComputer() = runTest {
        val h = connected()
        h.place(first)
        h.place(second)
        runCurrent()
        h.commands.forEach { h.accept(it, Placement.Backlog) }
        runCurrent()
        stalled = second.host
        h.store.resync(second.host)
        runCurrent()
        h.moves.forEach { assertTrue(h.history.undo(it.token)) }
        runCurrent()
        val undo = h.commands.last()
        assertEquals(first.host, undo.text("host"))
        assertEquals("undo_placement", undo.action.text("action"))
        h.accept(undo, Placement.Active)
        runCurrent()
        assertEquals(second, h.moves.single().key)
        assertTrue(h.moves.single().undoing)
        advanceTimeBy(5_001)
        assertTrue(h.moves.single().retryUndo)
    }

    @Test
    fun wrongThreadRepeatStaysRetryableWhileShortcutsContinueOnTheOtherComputer() = runTest {
        val h = connected()
        h.place(first)
        h.place(second)
        runCurrent()
        h.commands.forEach { h.accept(it, Placement.Backlog) }
        runCurrent()
        fun repeatUndo(id: String) {
            val receipt = buildJsonObject {
                put("repeated", true)
                put("id", id)
                put("rev", 32)
            }
            h.socket.deliver(FakeHost.result(h.commands.last(), receipt))
            runCurrent()
        }
        assertTrue(h.history.undoLatest())
        runCurrent()
        val undo = h.commands.last()
        repeatUndo(other.thread)
        assertTrue(h.moves.first().retryUndo && h.moves.first().uncertain)
        assertTrue(h.history.errors.value.isEmpty())
        assertTrue(h.history.undoLatest())
        runCurrent()
        assertEquals(first.host, h.commands.last().text("host"))
        h.accept(h.commands.last(), Placement.Active)
        runCurrent()
        assertTrue(h.history.undo(h.moves.single().token))
        runCurrent()
        assertEquals(undo.args, h.commands.last().args)
        repeatUndo(second.thread)
        assertTrue(h.moves.isEmpty())
    }

    @Test
    fun readyUndosOnTheSameComputerStartNewestFirstWithoutWaitingForUnrelatedReceipts() = runTest {
        val h = connected()
        h.place(first)
        h.place(other)
        runCurrent()
        h.commands.forEach { h.accept(it, Placement.Backlog) }
        runCurrent()
        h.moves.forEach { h.history.undo(it.token) }
        runCurrent()
        val inverses = h.commands.drop(2)
        assertEquals(listOf(other.thread, first.thread), inverses.map { it.action.text("id") })
        inverses.reversed().forEach { h.accept(it, Placement.Active) }
        runCurrent()
        assertTrue(h.moves.isEmpty())
    }

    @Test
    fun proxyLostCommittedRetireUndoReplaysItsReceiptBeforeOlderBacklogUndo() = runTest {
        val h = connected()
        backlogThenRetire(h)
        h.accept(h.commands.last(), Placement.Retired)
        runCurrent()
        h.moves.forEach { assertTrue(h.history.undo(it.token)) }
        runCurrent()
        assertEquals(3, h.commands.size)
        val committed = h.commands.last()
        assertEquals(h.moves.first().token, committed.action.text("token"))
        // Core restored Backlog, but its success did not reach the forwarding computer.
        h.socket.deliver(FakeHost.error(committed, "Forwarding failed"))
        advanceTimeBy(1_000)
        assertTrue(h.moves.first().retryUndo)
        assertTrue(h.moves.none { it.undoing })
        assertFalse(h.history.undoLatest())
        h.moves.forEach { assertTrue(h.history.undo(it.token)) }
        runCurrent()
        assertEquals(4, h.commands.size)
        val replay = h.commands.last()
        assertEquals(committed.args, replay.args)
        h.socket.deliver(
            FakeHost.result(
                replay,
                buildJsonObject {
                    put("repeated", true)
                    put("id", first.thread)
                    put("rev", 41)
                },
            )
        )
        runCurrent()
        assertEquals(5, h.commands.size)
        assertEquals(h.commands.first().action["token"], h.commands.last().action["token"])
        assertEquals(first.thread, h.commands.last().action.text("id"))
        assertEquals("undo_placement", h.commands.last().action.text("action"))
        h.accept(h.commands.last(), Placement.Active)
        runCurrent()
        assertTrue(h.moves.isEmpty())
        assertTrue(h.history.errors.value.isEmpty())
    }

    @Test
    fun pendingApprovalBlocksRetireNotBacklogAndQuestionsRemainEligible() {
        val snapshot = Fixtures.snapshot()
        fun canMove(id: String, target: Placement): Boolean {
            val thread = snapshot.threads.single { it.id == id }
            return placementActions(thread, true, id in snapshot.threadsWithApproval)
                .single { it.placement == target }
                .enabled
        }
        assertFalse(canMove(Fixtures.JANITOR, Placement.Retired))
        assertTrue(canMove(Fixtures.JANITOR, Placement.Backlog))
        assertTrue(canMove(Fixtures.REVIEW, Placement.Retired))
        assertFalse(canMove(Fixtures.SHIP, Placement.Retired))
    }

    @Test
    fun cannotUndoOlderMoveOnSameThreadUntilNewerMoveRestored() = runTest {
        val h = connected()
        backlogThenRetire(h)
        h.accept(h.commands.last(), Placement.Retired)
        runCurrent()
        val (latest, older) = h.moves
        assertFalse(h.history.undo(older.token))
        h.moves.forEach { h.history.undo(it.token) }
        runCurrent()
        assertEquals(latest.token, h.commands.last().action.text("token"))
        val declined = h.commands.last()
        h.refuse(declined)
        runCurrent()
        assertEquals(3, h.commands.size)
        assertEquals(listOf(latest.token, older.token), h.moves.map { it.token })
        assertTrue(h.moves.none { it.undoing })
        assertFalse(h.history.undoLatest())
        h.moves.forEach { h.history.undo(it.token) }
        runCurrent()
        assertNotEquals(declined.args["command"], h.commands.last().args["command"])
        assertEquals(declined.action, h.commands.last().action)
        h.accept(h.commands.last(), Placement.Backlog)
        runCurrent()
        assertEquals(older.token, h.commands.last().action.text("token"))
        h.accept(h.commands.last(), Placement.Active)
        runCurrent()
        assertTrue(h.moves.isEmpty())
    }
}
