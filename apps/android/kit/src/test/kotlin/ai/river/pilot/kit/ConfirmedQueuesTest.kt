package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertSame
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Rule
import org.junit.rules.TemporaryFolder

class ConfirmedQueuesTest {
    @get:Rule val temporary = TemporaryFolder()
    private val key = ThreadKey(Fixtures.MAC, Fixtures.SHIP)
    private val snapshot = Fixtures.legacySnapshot()
    private val queued = snapshot.queued.single()

    @Test
    fun cachedAndPeerQueuesCannotConfirmAnEditAndAResyncSuspendsItsOwnerEvidence() = runTest {
        val directory = temporary.newFolder()
        PhoneStorage(directory, "wss://relay.test/client")
            .saveSidebar(
                HostState(key.host, "Mac", online = true, lastSeen = 1, snapshot = snapshot)
            )
        val peer = snapshot.copy(threads = emptyList(), retiredTitles = emptyMap())
        var hold = false
        val harness =
            Harness(
                this,
                storageDirectory = directory,
                responder = { frame ->
                    when {
                        frame.getValue("call").jsonPrimitive.content != "snapshot" ->
                            FakeHost.responder()(frame)
                        frame.getValue("host").jsonPrimitive.content != key.host ->
                            FakeHost.result(frame, peer.toJson())
                        hold -> null
                        else -> FakeHost.result(frame, snapshot.toJson())
                    }
                },
            )
        val store = harness.store
        fun present(thread: ThreadKey = key) =
            store.confirmedQueues.value.contains(thread, queued.id)
        store.start()
        runCurrent()
        assertNotNull(harness.mac().snapshot)
        assertNull(present())

        harness.socket.deliver(FakeHost.hostsFrame)
        runCurrent()
        assertEquals(true, present())
        val peerThread = ThreadKey(Fixtures.MINI, key.thread)
        assertNull(present(peerThread))
        store.apply(
            RelayUpdate.Event(
                peerThread.host,
                "river-pilot-event",
                RuntimeEvent("queue", key.thread, queued = emptyList()).toJson(),
            )
        )
        assertNull(present(peerThread))
        assertEquals(true, present())
        val before = store.confirmedQueues.value
        store.apply(
            RelayUpdate.Event(
                key.host,
                "river-pilot-event",
                RuntimeEvent("status", key.thread, status = ThreadStatus.Running).toJson(),
            )
        )
        store.apply(
            RelayUpdate.Event(
                key.host,
                "river-pilot-event",
                RuntimeEvent(
                        "queue",
                        key.thread,
                        queued = listOf(queued.copy(prompt = "a host edit")),
                    )
                    .toJson(),
            )
        )
        assertSame(before, store.confirmedQueues.value)
        store.apply(
            RelayUpdate.Event(
                key.host,
                "river-pilot-event",
                RuntimeEvent("queue", key.thread, queued = emptyList()).toJson(),
            )
        )
        assertEquals(false, present())

        hold = true
        store.resync(key.host)
        runCurrent()
        assertNull(present())
        val call =
            harness.socket.calls("snapshot").last {
                it.getValue("host").jsonPrimitive.content == key.host
            }
        harness.socket.deliver(FakeHost.error(call, "snapshot failed"))
        runCurrent()
        assertNull(present())
        hold = false
        store.resync(key.host)
        runCurrent()
        assertEquals(true, present())
        store.apply(RelayUpdate.Hosts(emptyList()))
        assertNull(present())
    }

    @Test
    fun anImportResetAndReplacementAreUnknownUntilTheOwnerReportsItsQueue() = runTest {
        var hold = false
        val harness =
            Harness(
                this,
                responder = { frame ->
                    if (hold && frame.getValue("call").jsonPrimitive.content == "snapshot") null
                    else FakeHost.responder()(frame)
                },
            )
        harness.connect(this)
        val store = harness.store
        fun present() = store.confirmedQueues.value.contains(key, queued.id)
        fun event(change: RuntimeEvent) =
            store.apply(RelayUpdate.Event(key.host, "river-pilot-event", change.toJson()))
        val reset = RuntimeEvent("threadDeleted", key.thread)
        val restored =
            RuntimeEvent(
                "thread",
                key.thread,
                thread = snapshot.threads.single { it.id == key.thread },
            )
        event(reset)
        assertNull(store.confirmedQueues.value.threadExists(key))
        event(restored)
        assertEquals(true, store.confirmedQueues.value.threadExists(key))
        assertNull(present())
        event(RuntimeEvent("queue", key.thread, queued = listOf(queued)))
        assertEquals(true, present())

        hold = true
        store.resync(key.host)
        runCurrent()
        event(reset)
        event(restored)
        val call =
            harness.socket.calls("snapshot").last {
                it.getValue("host").jsonPrimitive.content == key.host
            }
        harness.socket.deliver(FakeHost.result(call, snapshot.toJson()))
        runCurrent()
        assertNull(present())
        event(RuntimeEvent("queue", key.thread, queued = emptyList()))
        assertEquals(false, present())

        event(
            RuntimeEvent("sidebar", "", sidebar = listOf(SidebarUpdate(key.thread, deleted = true)))
        )
        store.apply(RelayUpdate.Hosts(emptyList()))
        assertEquals(false, present())
        assertEquals(false, store.confirmedQueues.value.threadExists(key))
    }
}
