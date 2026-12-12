package ai.river.pilot.kit

import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The decoders and encoders against the frames the Rust host writes for the iOS app. */
class FixtureTest {
    @Test
    fun hostsListMacs() {
        val hosts = Fixtures.hosts()
        assertEquals(listOf("Ada's MacBook Pro", "Mac mini"), hosts.map { it.name })
        assertEquals(1, hosts[0].protocolVersion)
    }

    @Test
    fun snapshotCarriesThreadsWarpsControlItemsAndCapabilities() {
        val snapshot = Fixtures.snapshot()
        val ship = snapshot.threads.first { it.id == Fixtures.SHIP }
        assertEquals(4, snapshot.threads.size)
        assertEquals("River Pilot iOS: first-class native client", ship.title)
        assertEquals("a1b2c3d4-0001-4000-8000-000000000001", ship.warp)
        assertEquals(listOf("t2"), ship.runningTools)
        assertEquals(Placement.Retired, snapshot.threads.first { it.id == Fixtures.RETIRED }.placement)
        assertEquals(ThreadStatus.Waiting, snapshot.threads.first { it.id == Fixtures.REVIEW }.status)
        assertEquals(listOf("River Pilot"), snapshot.warps?.map { it.name })
        assertEquals(true, snapshot.capabilities?.questionBatches)
        assertEquals(1, snapshot.alerts[Fixtures.JANITOR])
        assertEquals("https://github.com/acme/app", snapshot.repoUrls?.get(Fixtures.SHIP))
        assertEquals(listOf("Also add a settings screen."), snapshot.queued.map { it.prompt })
        val kinds = snapshot.items.map { it.kind }.toSet()
        assertTrue(kinds.containsAll(setOf(ItemKind.Tool, ItemKind.Question, ItemKind.Approval, ItemKind.System)))
        val question = snapshot.items.first { it.kind == ItemKind.Question }
        assertEquals(listOf("Roots", "Leaf"), question.request?.questions?.first()?.options)
        val approval = snapshot.items.first { it.kind == ItemKind.Approval }
        assertEquals("req-ap1", approval.request?.id)
        assertTrue(approval.isPendingRequest)
    }

    @Test
    fun transcriptPageKeepsSeqOrderAndToolCalls() {
        val page = Fixtures.transcriptPage()
        assertEquals(Fixtures.SHIP, page.threadId)
        assertNull(page.before)
        assertEquals(page.items.map { it.seq ?: 0 }.sorted(), page.items.map { it.seq ?: 0 })
        val tool = page.items.first { it.id == "t1" }.tool
        assertEquals("bash", tool?.name)
        assertEquals("swift test", tool?.arguments?.jsonObject?.get("command")?.jsonPrimitive?.content)
        assertTrue(tool?.output?.contains("24 tests") == true)
        assertEquals(ItemState.Running, page.items.first { it.id == "t2" }.state)
    }

    @Test
    fun everyEventDecodesWithItsKind() {
        val frames = Fixtures.events()
        assertEquals(20, frames.size)
        val kinds = Fixtures.runtimeEvents().map { it.kind }.toSet()
        assertTrue(
            kinds.containsAll(
                setOf("status", "item", "notification", "thread", "threadDeleted", "retry", "tools", "compacting", "queue"),
            ),
        )
        assertEquals("river-pilot-warps", frames[18].event)
        assertEquals(listOf("River Pilot", "Infra"), frames[18].payload.decode<List<Warp>>().map { it.name })
        assertEquals("river-pilot-changed", frames[19].event)
        assertEquals(Fixtures.SHIP, frames[19].payload.jsonPrimitive.content)
    }

    @Test
    fun errorFramesNameTheHost() {
        val error = Fixtures.frame("result_error.json") as RelayToClient.Error
        assertEquals(Fixtures.MAC, error.host)
        assertEquals(3, error.id)
        assertTrue(error.error.contains("Thread not found"))
    }

    @Test
    fun framesOfAnUnknownTypeAreRefused() {
        assertTrue(runCatching { RelayToClient.parse("""{"type":"later","host":"h"}""") }.isFailure)
        assertTrue(runCatching { RelayToClient.parse("not json") }.isFailure)
    }

    /** The calls the phone encodes must be what the host parsed for the iOS app, key for key. */
    @Test
    fun clientCallsMatchWhatTheHostAccepts() {
        val expected = Fixtures.json("client_calls.json").jsonArray
        val ship = Fixtures.SHIP

        fun act(action: Action) = buildJsonObject { put("action", action.json) }
        val calls =
            listOf(
                ClientCall(Fixtures.MAC, 1, "snapshot", JsonObject(emptyMap())),
                ClientCall(Fixtures.MAC, 2, "transcript_page", buildJsonObject { put("threadId", ship) }),
                ClientCall(
                    Fixtures.MAC,
                    3,
                    "transcript_page",
                    buildJsonObject {
                        put("threadId", ship)
                        put("before", 42L)
                    },
                ),
                ClientCall(
                    Fixtures.MAC,
                    4,
                    "act",
                    act(
                        Action.Send(
                            ship,
                            "5d1a9c2e-0000-4000-8000-000000000005",
                            "Add a settings screen",
                            Delivery.Steer,
                        ),
                    ),
                ),
                ClientCall(Fixtures.MAC, 5, "act", act(Action.Stop(ship))),
                ClientCall(Fixtures.MAC, 6, "act", act(Action.Approve(Fixtures.JANITOR, "req-ap1", allow = true))),
                ClientCall(Fixtures.MAC, 7, "act", act(Action.SetUnread(ship, unread = false))),
                ClientCall(Fixtures.MAC, 8, "act", act(Action.CancelTool(ship, "t2"))),
                ClientCall(
                    Fixtures.MAC,
                    9,
                    "answer_question",
                    buildJsonObject {
                        put("threadId", Fixtures.REVIEW)
                        put("id", "q1")
                        put("answers", mapOf("q1" to Answer(selected = listOf("Roots"))).toJson())
                    },
                ),
            )
        for ((index, call) in calls.withIndex()) {
            assertEquals(expected[index], call.json, "call ${call.id} ${call.call}")
        }
        assertEquals(expected.size, calls.size, "every call the fixture holds is one this client makes")
    }

    @Test
    fun sidebarBatchesDecodeAndUpdateOnlySidebarRows() {
        val frames = Fixtures.json("sidebar_events.json").jsonArray.map { RelayToClient.from(it) as RelayToClient.Event }
        val events = frames.map { it.payload.decode<RuntimeEvent>() }
        assertTrue(events.isNotEmpty() && events.all { it.kind == "sidebar" && it.sidebar != null })
        val owned = Fixtures.snapshot()
        var snapshot = owned.copy(sidebarThreads = emptyList())
        for (event in events) snapshot = SnapshotReducer.applyMetadata(snapshot, event)
        assertEquals(owned.threads, snapshot.threads)
        assertEquals(owned.items, snapshot.items)
        assertFalse(snapshot.sidebarThreads.isNullOrEmpty())
        val legacy = owned.copy(sidebarThreads = null)
        assertEquals(legacy, SnapshotReducer.applyMetadata(legacy, events[0]), "a host without sidebar rows ignores batches")
    }

    @Test
    fun sidebarOrderMatchesTheOrderTheDesktopWrote() {
        val fixture = Fixtures.json("sidebar_order.json").jsonObject
        val id = fixture.getValue("host").jsonPrimitive.content
        val rows = fixture.getValue("sidebarThreads").decode<List<SidebarThread>>()
        val host =
            HostState(
                id = id,
                name = "Mac mini",
                online = true,
                lastSeen = 0,
                snapshot = Snapshot(emptyList(), emptyList(), emptyList(), emptyMap(), sidebarThreads = rows),
            )
        val shown = ThreadGrouping.byWarp(listOf(host), orderingHost = id).flatMap { section -> section.rows.map { it.thread.id } }
        assertEquals(fixture.getValue("expectedOrder").jsonArray.map { (it as JsonPrimitive).content }, shown)
        val replica = ThreadGrouping.byWarp(listOf(host)).flatMap { it.rows }.first { it.thread.id == Fixtures.REVIEW }
        assertEquals(Fixtures.MAC, replica.hostId, "a replicated row opens on its owner")
        assertNotNull(host.thread(Fixtures.REVIEW))
    }
}
