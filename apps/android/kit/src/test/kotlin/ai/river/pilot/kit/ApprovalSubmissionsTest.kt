package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Rule
import org.junit.rules.TemporaryFolder

class ApprovalSubmissionsTest {
    @get:Rule val temporary = TemporaryFolder()

    private val thread = ThreadKey(Fixtures.MAC, Fixtures.JANITOR)
    private val key = ApprovalKey(thread, "req-ap1")

    @Test
    fun aSuccessfulReplyChecksTheHostWhenTheResolutionEventIsLost() = runTest {
        val harness = Harness(this)
        harness.connect(this)
        harness.socket.responder = { null }
        val store = harness.store
        store.approvals.respond(key, true)
        runCurrent()
        harness.socket.deliver(
            FakeHost.result(harness.socket.calls("act").single(), JsonObject(emptyMap()))
        )
        runCurrent()
        val check = harness.socket.calls("snapshot").last()
        assertEquals(3, harness.socket.calls("snapshot").size)
        assertEquals(Fixtures.MAC, check.getValue("host").jsonPrimitive.content)
        store.approvals.respond(key, false)
        runCurrent()
        assertEquals(1, harness.socket.calls("act").size)
        val snapshot = Fixtures.legacySnapshot()
        val resolved =
            snapshot.copy(
                items =
                    snapshot.items.filterNot {
                        it.threadId == thread.thread && it.request?.id == key.request
                    }
            )
        harness.socket.deliver(FakeHost.result(check, resolved.toJson()))
        runCurrent()
        assertNull(store.approvals.pending.value[key])
        assertFalse(key.isPendingOn(harness.mac()))
    }

    @Test
    fun aRecreatedStoreCannotDecideFromACachedApproval() = runTest {
        val directory = temporary.newFolder()
        val previous = Harness(this, storageDirectory = directory)
        previous.connect(this)
        advanceTimeBy(501)
        runCurrent()
        previous.socket.responder = { null }
        previous.store.approvals.respond(key, true)
        runCurrent()
        assertEquals(1, previous.socket.calls("act").size)
        previous.relay.close()

        val reopened = Harness(this, storageDirectory = directory, responder = { null })
        reopened.store.start()
        runCurrent()
        assertTrue(key.isPendingOn(reopened.mac()))
        fun tryDeny() {
            reopened.store.approvals.respond(key, false)
            runCurrent()
            assertTrue(reopened.socket.calls("act").isEmpty())
        }
        tryDeny()
        reopened.socket.deliver(FakeHost.hostsFrame)
        runCurrent()
        tryDeny()
        val check =
            reopened.socket.calls("snapshot").single {
                it.getValue("host").jsonPrimitive.content == thread.host
            }
        val snapshot = Fixtures.legacySnapshot()
        val resolved =
            snapshot.copy(
                items =
                    snapshot.items.filterNot {
                        it.threadId == thread.thread && it.request?.id == key.request
                    }
            )
        reopened.socket.deliver(FakeHost.result(check, resolved.toJson()))
        runCurrent()
        assertTrue(reopened.mac().hasCurrentSnapshot)
        tryDeny()
    }

    @Test
    fun anUnknownDecisionNeedsAFreshSnapshotFromItsOwnHostBeforeRetry() = runTest {
        val harness = Harness(this)
        harness.connect(this)
        val store = harness.store
        val base = FakeHost.responder()
        harness.socket.responder = { frame ->
            if (frame.getValue("call").jsonPrimitive.content in setOf("act", "snapshot")) null
            else base(frame)
        }
        store.approvals.respond(key, true)
        runCurrent()
        val firstCall = harness.socket.calls("act").single()
        // A second decision while the first is unanswered sends nothing.
        store.approvals.respond(key, false)
        runCurrent()
        assertEquals(1, harness.socket.calls("act").size)

        harness.socket.deliver(FakeHost.error(firstCall, "Lost acknowledgement"))
        runCurrent()
        assertEquals(ActionFeedback.Unknown, store.approvals.pending.value[key]?.feedback)
        val refresh = harness.socket.calls("snapshot").last()
        assertEquals(Fixtures.MAC, refresh.getValue("host").jsonPrimitive.content)
        store.approvals.respond(key, false)
        store.resync(Fixtures.MINI)
        runCurrent()
        val otherRefresh = harness.socket.calls("snapshot").last()
        harness.socket.deliver(FakeHost.result(otherRefresh, Fixtures.legacySnapshotJson()))
        runCurrent()
        assertEquals(ActionFeedback.Unknown, store.approvals.pending.value[key]?.feedback)
        assertEquals(1, harness.socket.calls("act").size)

        harness.socket.deliver(FakeHost.result(refresh, Fixtures.legacySnapshotJson()))
        runCurrent()
        assertEquals(ActionFeedback.Unconfirmed, store.approvals.pending.value[key]?.feedback)
        store.approvals.respond(key, false)
        runCurrent()
        val retry = harness.socket.calls("act").last()
        assertEquals(
            Action.Approve(thread.thread, key.request, false).json,
            retry.getValue("args").jsonObject["action"],
        )
        val resolved =
            checkNotNull(harness.mac().snapshot)
                .items
                .single { it.threadId == thread.thread && it.kind == ItemKind.Approval }
                .copy(state = ItemState.Resolved)
        val event = RuntimeEvent(kind = "item", threadId = thread.thread, item = resolved)
        harness.socket.deliver(FakeHost.event(event.toJson().jsonObject))
        harness.socket.deliver(FakeHost.error(retry, "Late failure after resolution"))
        runCurrent()
        assertNull(store.approvals.pending.value[key])
        store.approvals.respond(key, true)
        runCurrent()
        assertEquals(2, harness.socket.calls("act").size)
    }
}
