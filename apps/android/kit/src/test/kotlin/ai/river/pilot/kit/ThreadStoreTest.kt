package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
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
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject

class ThreadStoreTest {
    private val ship = ThreadKey(Fixtures.MAC, Fixtures.SHIP)
    private val frames = Fixtures.eventFrames()

    @Test
    fun delayedHostsCannotRequestSnapshotsOnAReplacementSocket() = runTest {
        val harness = Harness(this)
        val relay = harness.relay
        relay.start()
        harness.socket.deliver(FakeHost.hostsFrame)
        runCurrent()
        val oldOpen = relay.updates.receive()
        val oldHosts = relay.updates.receive()

        val second = ScriptedSocket().also { it.responder = FakeHost.responder() }
        harness.opener.enqueue(second)
        relay.reconnectNow(fresh = true)
        runCurrent()
        second.deliver(FakeHost.hostsFrame)
        runCurrent()
        harness.store.apply(oldOpen)
        harness.store.apply(oldHosts)
        runCurrent()
        assertTrue(second.calls("snapshot").isEmpty())

        harness.store.start()
        runCurrent()
        assertEquals(setOf(Fixtures.MAC, Fixtures.MINI), second.calls("snapshot").map { it.host() }.toSet())
        assertTrue(harness.mac().hasCurrentSnapshot)
    }

    @Test
    fun aStalledStoreAppliesTombstonesAfterReconnectRejectsItsSnapshot() = runTest {
        val harness = Harness(this)
        val store = harness.store
        val relay = harness.relay
        relay.start()
        harness.socket.deliver(FakeHost.hostsFrame)
        runCurrent()
        // Consume the initial Open and Hosts, then leave the store stalled across the disconnect.
        repeat(2) { store.apply(relay.updates.receive()) }
        runCurrent()
        store.ensureTranscript(ship)
        runCurrent()
        assertEquals(1, store.transcript(ship).generation)
        assertNotNull(harness.mac().thread(Fixtures.JANITOR))

        store.apply(RelayUpdate.Hosts(Fixtures.hosts().filter { it.id == Fixtures.MAC }))
        val offline = assertNotNull(store.host(Fixtures.MINI))
        assertFalse(offline.online)
        assertNotNull(offline.thread(Fixtures.JANITOR))
        val snapshot = Gate({ it.call() == "snapshot" && it.host() == Fixtures.MAC })
        harness.socket.responder = snapshot
        store.resync(Fixtures.MAC)
        runCurrent()
        assertEquals(1, snapshot.waiting.size)

        val deletion = RuntimeEvent(kind = "threadDeleted", threadId = Fixtures.JANITOR, deleted = true)
        val sidebar = RuntimeEvent("sidebar", ship.thread, sidebar = listOf(SidebarUpdate(Fixtures.REVIEW, deleted = true)))
        repeat(7) { harness.socket.deliver(frames[19]) }
        for (source in listOf("unknown", Fixtures.MINI)) {
            harness.socket.deliver(FakeHost.event(deletion.copy(threadId = ship.thread).toJson().jsonObject, host = source))
        }
        harness.socket.deliver(FakeHost.event(deletion.toJson().jsonObject))
        harness.socket.deliver(FakeHost.event(sidebar.toJson().jsonObject))
        harness.socket.deliver(FakeHost.hostsFrame)
        runCurrent()
        val second = ScriptedSocket().also { it.responder = FakeHost.responder() }
        harness.opener.enqueue(second)
        harness.socket.pingFails = true
        relay.reconnectNow()
        runCurrent()
        assertNotNull(harness.mac().error, "the old snapshot failed before the store consumed the deletion")
        advanceTimeBy(RelayTiming().firstBackoff)
        runCurrent()
        second.deliver(FakeHost.hostsFrame)
        store.start()
        runCurrent()

        assertTrue(store.isDeleted(Fixtures.JANITOR), "a stale sidebar in the next snapshot cannot resurrect a deleted thread")
        assertTrue(store.isDeleted(Fixtures.REVIEW), "explicit sidebar tombstones apply to every host too")
        for (host in store.hosts.value) {
            assertNull(host.thread(Fixtures.JANITOR))
            assertNull(host.thread(Fixtures.REVIEW))
            assertNotNull(host.thread(ship.thread), "the unlisted sender cannot delete a thread")
        }
        assertEquals(7, store.dashboardRevision.value)
        assertEquals(setOf(Fixtures.MAC, Fixtures.MINI), second.calls("snapshot").map { it.host() }.toSet())
        assertEquals(2, harness.mac().syncGeneration)
        assertEquals(2, store.transcript(ship).generation)
        assertEquals(1, second.calls("transcript_page").size)
    }

    @Test
    fun conversationObserversOnlyPublishChangesForTheirThread() = runTest {
        val harness = Harness(this)
        val store = harness.store
        harness.connect(this)
        val transcripts = mutableListOf<TranscriptState>()
        val sends = mutableListOf<List<PendingSend>>()
        backgroundScope.launch { store.observeTranscript(ship).toList(transcripts) }
        backgroundScope.launch { store.observePending(ship).toList(sends) }
        runCurrent()
        val other = ThreadKey(Fixtures.MAC, Fixtures.REVIEW)
        store.ensureTranscript(other)
        store.send(other.host, other.thread, "Another conversation")
        runCurrent()
        assertEquals(listOf(TranscriptState()), transcripts)
        assertEquals(listOf(emptyList<PendingSend>()), sends)
        store.ensureTranscript(ship)
        store.send(ship.host, ship.thread, "Visible send")
        runCurrent()
        assertTrue(transcripts.last().loaded)
        assertEquals("Visible send", sends.last().single().item.text)
    }

    private fun JsonObject.call(): String = getValue("call").jsonPrimitive.content

    private fun JsonObject.host(): String = getValue("host").jsonPrimitive.content

    private fun JsonObject.args(): JsonObject = getValue("args").jsonObject

    /** Holds the answers to the calls `held` picks until the test releases them. */
    private class Gate(
        val held: (JsonObject) -> Boolean,
        val answer: (JsonObject) -> JsonElement? = FakeHost.responder(),
    ) : (JsonObject) -> JsonElement? {
        val waiting = ArrayList<JsonObject>()

        override fun invoke(frame: JsonObject): JsonElement? {
            if (!held(frame)) return answer(frame)
            waiting.add(frame)
            return null
        }

        fun release(socket: ScriptedSocket) {
            for (frame in waiting) answer(frame)?.let(socket::deliver)
            waiting.clear()
        }
    }

    private fun itemEvent(
        id: String,
        kind: String,
        text: String,
        seq: Long,
        state: String = "complete",
    ) = FakeHost.event(
        buildJsonObject {
            put("kind", "item")
            put("threadId", Fixtures.SHIP)
            putJsonObject("item") {
                put("id", id)
                put("threadId", Fixtures.SHIP)
                put("kind", kind)
                put("text", text)
                put("state", state)
                put("seq", seq)
            }
        },
    )

    @Test
    fun loadsSnapshotsOnConnect() =
        runTest {
            val harness = Harness(this)
            harness.connect(this)
            assertEquals(ConnectionState.Open, harness.store.connection.value)
            assertEquals(listOf(Fixtures.MAC, Fixtures.MINI), harness.store.hosts.value.map { it.id })
            assertTrue(harness.store.hosts.value.all { it.online && it.snapshot != null && it.syncGeneration == 1 })
            assertTrue(harness.mac().questionBatches)
            assertEquals(
                listOf(Fixtures.MAC to "snapshot", Fixtures.MINI to "snapshot"),
                harness.socket.sent.map { it.host() to it.call() },
                "nothing but the snapshots is asked for",
            )
            assertEquals("River Pilot", ThreadGrouping.byWarp(harness.store.hosts.value).first().title)
        }

    @Test
    fun accountLimitsAreOnDemandAndDoNotSurviveAHostOrSignInChange() = runTest {
        val snapshot = Fixtures.snapshotJson()
        val capable = JsonObject(snapshot + ("capabilities" to buildJsonObject { put("accountLimits", true) }))
        val limits = RiverPilotJson.parseToJsonElement(
            """{"providers":[
                {"provider":"Hosted","windows":[{"label":"5h","pool":"Pool 1","remainingPercent":72,"resetsAt":"2026-12-04T01:00:00Z"},{"label":"7d","remainingPercent":0}]},
                {"provider":"ChatGPT","windows":[],"credits":{"unlimited":false,"hasCredits":true,"balance":"42.50"}}
            ]}"""
        )
        var answer = limits
        val gate = Gate(held = { it.call() == "account_limits" }) { frame ->
            when (frame.call()) {
                "snapshot" -> FakeHost.result(frame, if (frame.host() == Fixtures.MAC) capable else snapshot)
                "account_limits" -> FakeHost.result(frame, answer)
                else -> FakeHost.responder()(frame)
            }
        }
        val harness = Harness(this, responder = gate)
        harness.connect(this)
        val store = harness.store
        assertNull(store.accountLimits(Fixtures.MINI))
        assertTrue(gate.waiting.isEmpty())
        val reading = async { store.accountLimits(Fixtures.MAC) }
        runCurrent()
        assertEquals(Fixtures.MAC, gate.waiting.single().host())
        gate.release(harness.socket)
        val providers = assertNotNull(reading.await())
        assertEquals(listOf("Hosted", "ChatGPT"), providers.map { it.provider })
        assertEquals("42.50", providers.last().credits?.balance)
        val windows = assertNotNull(providers.first().windows)
        assertEquals(listOf(72, 0), windows.map { it.remainingPercent })
        assertEquals("Pool 1", windows.first().pool)
        assertEquals("2026-12-04T01:00:00Z", windows.first().reset.toString())
        assertNull(windows.last().reset)

        for (rows in listOf(
            "null",
            """[{"label":"Daily","remainingPercent":110}]""",
            """[{"label":"$12","remainingPercent":20}]""",
            """[{"label":"Daily","remainingPercent":20,"resetsAt":"invalid"}]""",
            "[]",
        )) {
            answer = RiverPilotJson.parseToJsonElement("""{"providers":[{"provider":"Hosted","windows":$rows}]}""")
            val result = async { store.accountLimits(Fixtures.MAC) }
            runCurrent()
            gate.release(harness.socket)
            assertEquals(if (rows == "[]") 0 else null, result.await()?.single()?.windows?.size)
        }
        answer = RiverPilotJson.parseToJsonElement(
            """{"providers":[{"provider":"ChatGPT","windows":[],"credits":{"unlimited":false,"hasCredits":true,"balance":"not-a-balance"}}]}"""
        )
        val invalid = async { store.accountLimits(Fixtures.MAC) }
        runCurrent()
        gate.release(harness.socket)
        assertNull(invalid.await())
        answer = limits
        for (signOut in listOf(true, false)) {
            val stale = async { store.accountLimits(Fixtures.MAC) }
            runCurrent()
            assertEquals(1, gate.waiting.size)
            if (signOut) {
                harness.socket.deliver(FakeHost.event(buildJsonObject {}, event = "river-pilot-limits-changed"))
                runCurrent()
                assertEquals(1, harness.mac().limitsRevision)
                assertEquals(0, store.host(Fixtures.MINI)?.limitsRevision)
            } else {
                store.resync(Fixtures.MAC)
                runCurrent()
            }
            gate.release(harness.socket)
            assertNull(stale.await())
        }
    }

    @Test
    fun eventsBeforeTheSnapshotAreBufferedAndApplied() =
        runTest {
            val gate = Gate({ it.call() == "snapshot" && it.host() == Fixtures.MAC })
            val harness = Harness(this, responder = gate)
            harness.connect(this)
            harness.socket.deliver(frames[0])
            harness.socket.deliver(frames[6])
            harness.socket.deliver(frames[18])
            runCurrent()
            assertNull(harness.mac().snapshot)
            gate.release(harness.socket)
            runCurrent()
            val thread = harness.mac().thread(Fixtures.SHIP)
            assertEquals(ThreadStatus.Running, thread?.status)
            assertEquals(true, thread?.compacting)
            assertEquals(listOf("River Pilot", "Infra"), harness.mac().warps.map { it.name })
        }

    @Test
    fun aWarpRenamedLiveNamesItsThreadsWithoutANewSnapshot() =
        runTest {
            val harness = Harness(this)
            harness.connect(this)
            val warp = checkNotNull(harness.mac().snapshot?.threads?.single { it.id == Fixtures.SHIP }?.warp)
            harness.socket.deliver(
                """{"type":"event","host":"${Fixtures.MAC}","event":"river-pilot-warps","payload":[{"id":"$warp","name":"Billing","color":3}]}""",
            )
            runCurrent()
            assertEquals("Billing", harness.mac().warps.single { it.id == warp }.name)
            assertNotEquals("Billing", harness.mac().snapshot?.warps?.single { it.id == warp }?.name, "no new snapshot came")
            val row = ThreadTriage.fleet(harness.store.hosts.value).single { it.key == ThreadKey(Fixtures.MAC, Fixtures.SHIP) }
            assertEquals("Billing", row.warpName, "Search and New message name the warp as the host now does")
        }

    @Test
    fun repositoryUrlsComeWithTheSnapshotAndFollowTheHost() =
        runTest {
            val gate = Gate({ it.call() == "snapshot" && it.host() == Fixtures.MAC })
            val harness = Harness(this, responder = gate)
            harness.connect(this)
            val moved = buildJsonObject { put(Fixtures.SHIP, "https://github.com/acme/other") }
            harness.socket.deliver(FakeHost.event(moved, event = "river-pilot-repo-urls"))
            runCurrent()
            gate.release(harness.socket)
            runCurrent()
            assertEquals(mapOf(Fixtures.SHIP to "https://github.com/acme/other"), harness.mac().repoUrls, "an update before the snapshot wins")

            harness.socket.deliver(FakeHost.event(JsonObject(emptyMap()), event = "river-pilot-repo-urls"))
            runCurrent()
            assertEquals(emptyMap(), harness.mac().repoUrls)
            harness.store.resync(Fixtures.MAC)
            runCurrent()
            gate.release(harness.socket)
            runCurrent()
            assertEquals("https://github.com/acme/app", harness.mac().repoUrls[Fixtures.SHIP])
        }

    @Test
    fun aThreadsOwnerIsTheHostWhoseSnapshotHasIt() {
        val snapshot = Fixtures.legacySnapshot()
        val owner = HostState(Fixtures.MAC, "Mac", online = true, lastSeen = 0, snapshot = snapshot)
        val display =
            HostState(
                "display",
                "Mini",
                online = true,
                lastSeen = 0,
                snapshot = Snapshot(emptyList(), emptyList(), emptyList(), emptyMap(), sidebarThreads = snapshot.sidebarThreads),
            )
        assertEquals(Fixtures.MAC, listOf(display, owner).owner(Fixtures.SHIP, "display"))
        assertEquals(Fixtures.MAC, listOf(display).owner(Fixtures.SHIP, "display"), "a sidebar row names its owner")
        assertEquals("display", listOf(display, owner).owner("unknown", "display"))
    }

    @Test
    fun liveEventsUpdateThreadsAndTranscripts() =
        runTest {
            val harness = Harness(this)
            val store = harness.store
            harness.connect(this)
            store.ensureTranscript(ship)
            assertTrue(store.transcript(ship).loading)
            runCurrent()
            assertTrue(store.transcript(ship).loaded && !store.transcript(ship).loading)
            assertEquals(listOf("u1", "r1", "t1", "a1", "t2"), store.transcript(ship).items.map { it.id })

            harness.socket.deliver(frames[1])
            harness.socket.deliver(frames[2])
            runCurrent()
            assertEquals("Looking at the Origin check", store.transcript(ship).items.last().text)
            harness.socket.deliver(frames[10])
            runCurrent()
            assertEquals(ThreadStatus.Idle, harness.mac().thread(Fixtures.SHIP)?.status)
            assertEquals(ItemState.Complete, store.transcript(ship).items.last().state)
            harness.socket.deliver(frames[17])
            harness.socket.deliver(frames[18])
            harness.socket.deliver(frames[19])
            runCurrent()
            assertNull(harness.mac().thread(Fixtures.RETIRED))
            assertEquals(listOf("River Pilot", "Infra"), harness.mac().warps.map { it.name })
            assertEquals(1, store.dashboardRevision.value)
        }

    @Test
    fun notificationEventsMarkTheirItemSoItStaysInTheConversation() =
        runTest {
            val harness = Harness(this)
            harness.connect(this)
            harness.store.ensureTranscript(ship)
            runCurrent()
            harness.socket.deliver(frames[9])
            runCurrent()
            val transcript = harness.store.transcript(ship)
            assertEquals(true, transcript.items.first { it.id == "n1" }.notification)
            assertTrue(transcript.entries.any { it is TranscriptEntry.Message && it.item.id == "n1" })
        }

    @Test
    fun sendsShowAsPendingUntilEchoedAndKeepFailures() =
        runTest {
            val harness = Harness(this)
            val store = harness.store
            harness.connect(this)
            store.ensureTranscript(ship)
            runCurrent()

            store.send(Fixtures.MAC, Fixtures.SHIP, "hello", request = "send-1")
            assertEquals(listOf("hello"), store.pending.value[ship]?.map { it.item.text }, "shown before the host answers")
            runCurrent()
            val sent = harness.socket.calls("act").single().args().getValue("action")
            assertEquals(Action.Send(Fixtures.SHIP, "send-1", "hello").json, sent)
            harness.socket.deliver(itemEvent("send-1", "user", "hello", seq = 50))
            runCurrent()
            assertNull(store.pending.value[ship])
            assertEquals("send-1", store.transcript(ship).items.last().id)

            harness.socket.responder = FakeHost.responder(failing = setOf("act"))
            store.send(Fixtures.MAC, Fixtures.SHIP, "again", request = "send-2")
            runCurrent()
            assertEquals("act on host ${Fixtures.MAC} failed: act failed on purpose", store.pending.value[ship]?.single()?.error)
            store.discardPending(ship, "send-2")
            assertNull(store.pending.value[ship])
        }

    @Test
    fun aSendTheHostQueuedLeavesThePendingList() =
        runTest {
            val harness = Harness(this)
            harness.connect(this)
            harness.store.send(Fixtures.MAC, Fixtures.SHIP, "later", request = "send-3")
            runCurrent()
            harness.socket.deliver(
                FakeHost.event(
                    RiverPilotJson.parseToJsonElement(
                        """{"kind":"queue","threadId":"${Fixtures.SHIP}","queued":[{"id":"send-3","threadId":"${Fixtures.SHIP}","prompt":"later","state":"queued"}]}""",
                    ).jsonObject,
                ),
            )
            runCurrent()
            assertNull(harness.store.pending.value[ship])
            assertEquals(listOf("send-3"), harness.mac().snapshot?.queued?.map { it.id })
        }

    @Test
    fun aQueuedMessageIsSentNowOrDeletedByItsRequest() =
        runTest {
            val harness = Harness(this)
            harness.connect(this)
            val store = harness.store
            store.changeQueued(Fixtures.MAC, QueuedMessage("send-3", Fixtures.SHIP, "later", "queued"), QueuedChange.Sending)
            store.changeQueued(Fixtures.MAC, QueuedMessage("send-4", Fixtures.SHIP, "never", "queued"), QueuedChange.Deleting)
            assertEquals(mapOf("send-3" to QueuedChange.Sending, "send-4" to QueuedChange.Deleting), store.queuedChanges.value)
            assertNull(store.changeQueued(Fixtures.MAC, QueuedMessage("send-3", Fixtures.SHIP, "later", "queued"), QueuedChange.Deleting))
            runCurrent()
            assertEquals(
                listOf(
                    """{"action":"send_queued","id":"${Fixtures.SHIP}","request":"send-3","delivery":"steer"}""",
                    """{"action":"delete_queued","id":"${Fixtures.SHIP}","request":"send-4"}""",
                ).map(RiverPilotJson::parseToJsonElement),
                harness.socket.calls("act").map { it.args().getValue("action") },
            )
        }

    @Test
    fun aQueuedMessageTheHostKeepsCanBeSentAgain() =
        runTest {
            val harness = Harness(this)
            harness.connect(this)
            val store = harness.store
            val message = QueuedMessage("send-3", Fixtures.SHIP, "later", "queued")
            // The host accepts the call, fails to deliver, and leaves the message queued.
            store.changeQueued(Fixtures.MAC, message, QueuedChange.Sending)
            runCurrent()
            assertEquals(emptyMap(), store.queuedChanges.value)
            // A call the host refuses frees the message the same way.
            harness.socket.responder = FakeHost.responder(failing = setOf("act"))
            store.changeQueued(Fixtures.MAC, message, QueuedChange.Deleting)
            runCurrent()
            assertEquals(emptyMap(), store.queuedChanges.value)
            assertEquals(2, harness.socket.calls("act").size)
        }

    @Test
    fun aDeletedThreadNeverReturnsAfterItsTombstone() =
        runTest {
            val harness = Harness(this)
            val store = harness.store
            harness.connect(this)
            store.ensureTranscript(ship)
            runCurrent()
            harness.socket.deliver(
                FakeHost.event(
                    buildJsonObject {
                        put("kind", "threadDeleted")
                        put("threadId", Fixtures.SHIP)
                        put("deleted", true)
                    },
                ),
            )
            runCurrent()
            assertNull(harness.mac().thread(Fixtures.SHIP))
            assertTrue(store.isDeleted(Fixtures.SHIP))
            assertNull(store.transcripts.value[ship])
            assertNull(store.host(Fixtures.MINI)?.thread(Fixtures.SHIP), "the id is gone on every host")

            harness.socket.deliver(frames[11])
            harness.socket.deliver(frames[0])
            harness.socket.deliver(frames[15])
            runCurrent()
            assertEquals(ThreadStatus.Failed, harness.mac().thread(Fixtures.JANITOR)?.status)
            assertNull(harness.mac().thread(Fixtures.SHIP))
            store.resync(Fixtures.MAC)
            runCurrent()
            assertEquals(2, harness.mac().syncGeneration)
            assertNull(harness.mac().thread(Fixtures.SHIP))
            assertFalse(harness.mac().snapshot!!.items.any { it.threadId == Fixtures.SHIP })
            store.ensureTranscript(ship)
            runCurrent()
            assertNull(store.transcripts.value[ship])
        }

    @Test
    fun silenceBelongsToTheAdvertisedLinkAndIsNotCachedOnDisconnect() = runTest {
        val harness = Harness(this)
        harness.connect(this)
        val store = harness.store
        val since = "2026-01-01T00:00:00Z"
        val hosts = Fixtures.hosts()
        val quiet = hosts.map { if (it.id == Fixtures.MAC) it.copy(silentSince = since) else it }
        store.apply(RelayUpdate.Hosts(quiet))
        assertEquals(mapOf(Fixtures.MAC to since), store.silentSince.value)
        store.apply(RelayUpdate.Hosts(hosts))
        assertTrue(store.silentSince.value.isEmpty())
        store.apply(RelayUpdate.Hosts(quiet))
        store.apply(RelayUpdate.State(ConnectionState.Connecting))
        assertTrue(store.silentSince.value.isEmpty())
    }

    @Test
    fun offlineHostsKeepTheirSnapshotAndResyncOnReturn() =
        runTest {
            val harness = Harness(this)
            harness.connect(this)
            advanceTimeBy(5_000)
            harness.socket.deliver("""{"type":"hosts","hosts":[]}""")
            runCurrent()
            assertFalse(harness.mac().online)
            assertEquals(5_000, harness.mac().lastSeen)
            assertEquals(4, harness.mac().snapshot?.threads?.size)
            harness.socket.deliver(FakeHost.hostsFrame)
            runCurrent()
            assertTrue(harness.mac().online)
            assertEquals(2, harness.mac().syncGeneration)
        }

    @Test
    fun aReconnectKeepsCachedDataThenReloadsHostsAndTheOpenTranscript() =
        runTest {
            val harness = Harness(this)
            val store = harness.store
            harness.connect(this)
            store.ensureTranscript(ship)
            runCurrent()
            val second = ScriptedSocket().also { it.responder = FakeHost.responder() }
            harness.opener.enqueue(second)

            harness.socket.drop()
            runCurrent()
            assertEquals(ConnectionState.Offline("connection reset"), store.connection.value)
            assertTrue(store.hosts.value.none { it.online })
            assertEquals(4, harness.mac().snapshot?.threads?.size)
            assertTrue(store.transcript(ship).loaded)
            assertEquals(5, store.transcript(ship).items.size)
            assertFailsWith<StoreError.HostNotReady> { store.answer(Fixtures.MAC, Fixtures.REVIEW, "q1", mapOf("q1" to Answer(text = "x"))) }

            advanceTimeBy(RelayTiming().firstBackoff)
            runCurrent()
            second.deliver(FakeHost.hostsFrame)
            runCurrent()
            assertEquals(ConnectionState.Open, store.connection.value)
            assertEquals(2, harness.mac().syncGeneration)
            assertEquals(2, store.transcript(ship).generation)
            assertEquals(1, second.calls("transcript_page").size, "the visible transcript is refreshed once")
        }

    @Test
    fun answersUseBatchesWhenTheHostSupportsThemAndOneAnswerOtherwise() =
        runTest {
            val legacy =
                JsonObject(Fixtures.legacySnapshotJson() - "capabilities")
            val responder = FakeHost.responder()
            val harness =
                Harness(this, responder = { frame ->
                    if (frame.call() == "snapshot" && frame.host() == Fixtures.MINI) FakeHost.result(frame, legacy) else responder(frame)
                })
            val store = harness.store
            harness.connect(this)
            val events = mutableListOf<UsageEvent>()
            store.usage = UsageSink { events += it }
            val answers = mapOf("q1" to Answer(selected = listOf("Roots")))

            store.answer(Fixtures.MAC, Fixtures.REVIEW, "q1", answers)
            assertEquals(Fixtures.json("client_calls.json").decode<List<JsonObject>>()[8].args(), harness.socket.calls("answer_question")[0].args())

            store.answer(Fixtures.MINI, Fixtures.REVIEW, "q1", answers)
            val single = harness.socket.calls("answer_question")[1].args()
            assertEquals(setOf("threadId", "id", "answer"), single.keys)
            assertEquals(answers.getValue("q1").toJson(), single["answer"])
            assertFailsWith<StoreError.BatchesUnsupported> {
                store.answer(Fixtures.MINI, Fixtures.REVIEW, "batch", answers + ("q2" to Answer(text = "x")))
            }
            assertFailsWith<StoreError.DismissUnsupported> { store.dismiss(Fixtures.MINI, Fixtures.REVIEW, "q1") }
            assertEquals(List<UsageEvent>(2) { UsageEvent.QuestionAnswered }, events)
        }

    @Test
    fun dismissalsCloseAQuestionWhenTheHostSupportsThem() =
        runTest {
            val base = Fixtures.legacySnapshotJson()
            val snapshot = JsonObject(base + ("capabilities" to RiverPilotJson.parseToJsonElement("""{"questionBatches":true,"questionDismiss":true}""")))
            val responder = FakeHost.responder()
            val harness = Harness(this, responder = { if (it.call() == "snapshot") FakeHost.result(it, snapshot) else responder(it) })
            harness.connect(this)
            assertTrue(harness.mac().questionDismiss)
            harness.store.dismiss(Fixtures.MAC, Fixtures.REVIEW, "q1")
            assertEquals(
                buildJsonObject {
                    put("threadId", Fixtures.REVIEW)
                    put("id", "q1")
                },
                harness.socket.calls("dismiss_question").single().args(),
            )
        }

    @Test
    fun actionsReportFailuresAndStopAndApproveEncodeAsTheHostExpects() =
        runTest {
            val harness = Harness(this)
            val store = harness.store
            harness.connect(this)
            val events = mutableListOf<UsageEvent>()
            store.usage = UsageSink { events += it }
            assertTrue(store.act(Fixtures.MAC, Action.Stop(Fixtures.SHIP)))
            assertTrue(store.act(Fixtures.MAC, Action.Approve(Fixtures.JANITOR, "req-ap1", allow = false)))
            val sent = harness.socket.calls("act").map { it.args().getValue("action") }
            assertEquals(listOf(Action.Stop(Fixtures.SHIP).json, Action.Approve(Fixtures.JANITOR, "req-ap1", false).json), sent)
            harness.socket.responder = FakeHost.responder(failing = setOf("act"))
            assertFalse(store.act(Fixtures.MAC, Action.Stop(Fixtures.SHIP)))
            assertEquals("act on host ${Fixtures.MAC} failed: act failed on purpose", store.error.value)
            assertFalse(store.act(Fixtures.MAC, Action.Approve(Fixtures.JANITOR, "req-ap1", allow = true)))
            assertEquals(listOf(UsageEvent.ThreadMenuAction(UsageEvent.ThreadAction.Stop), UsageEvent.ApprovalAnswered(false)), events)
        }

    @Test
    fun repeatedOpensUseTheCacheWithoutAnotherPageRequest() =
        runTest {
            val harness = Harness(this)
            val store = harness.store
            harness.connect(this)
            store.ensureTranscript(ship)
            runCurrent()
            store.releaseTranscript(ship)
            store.ensureTranscript(ship)
            runCurrent()
            assertEquals(1, harness.socket.calls("transcript_page").size)
            assertEquals(5, store.transcript(ship).items.size)

            store.releaseTranscript(ship)
            store.resync(Fixtures.MAC)
            runCurrent()
            assertEquals(1, harness.socket.calls("transcript_page").size, "a transcript nobody looks at is not refreshed")
            store.ensureTranscript(ship)
            assertEquals(5, store.transcript(ship).items.size, "cached messages stay visible during the refresh")
            runCurrent()
            assertEquals(2, harness.socket.calls("transcript_page").size)
            assertEquals(2, store.transcript(ship).generation)
        }

    @Test
    fun coldLoadsShowPendingRequestsBeforeThePageArrivesAndReplayEventsReceivedMeanwhile() =
        runTest {
            val gate = Gate({ it.call() == "transcript_page" })
            val harness = Harness(this, responder = gate)
            val store = harness.store
            harness.connect(this)
            val review = ThreadKey(Fixtures.MAC, Fixtures.REVIEW)
            store.ensureTranscript(review)
            assertTrue(store.transcript(review).items.any { it.isPendingRequest }, "the snapshot's question shows at once")
            assertTrue(store.transcript(review).loading)

            store.ensureTranscript(ship)
            runCurrent()
            harness.socket.deliver(itemEvent("a9", "assistant", "streamed while loading", seq = 99))
            runCurrent()
            gate.release(harness.socket)
            runCurrent()
            assertEquals(listOf("u1", "r1", "t1", "a1", "t2", "a9"), store.transcript(ship).items.map { it.id })
            assertNotNull(store.transcript(review).error, "the page of another thread is refused")
            assertTrue(store.transcript(review).items.any { it.isPendingRequest })
        }

    @Test
    fun aFailedLoadKeepsCachedMessagesAndIsRetriedOnTheNextSync() =
        runTest {
            val harness = Harness(this)
            val store = harness.store
            harness.connect(this)
            store.ensureTranscript(ship)
            runCurrent()
            harness.socket.responder = FakeHost.responder(failing = setOf("transcript_page"))
            store.resync(Fixtures.MAC)
            runCurrent()
            val failed = store.transcript(ship)
            assertEquals("Could not load messages: transcript_page on host ${Fixtures.MAC} failed: transcript_page failed on purpose", failed.error)
            assertEquals(5, failed.items.size)
            assertFalse(failed.loading)
            harness.socket.responder = FakeHost.responder()
            store.resync(Fixtures.MAC)
            runCurrent()
            assertNull(store.transcript(ship).error)
            assertEquals(3, store.transcript(ship).generation)
        }

    @Test
    fun snapshotFailuresSurfaceOnTheHostAndCanBeRetried() =
        runTest {
            val harness = Harness(this, responder = FakeHost.responder(failing = setOf("snapshot")))
            harness.connect(this)
            assertEquals("Could not load threads: snapshot on host ${Fixtures.MAC} failed: snapshot failed on purpose", harness.mac().error)
            assertNull(harness.mac().snapshot)
            harness.socket.responder = FakeHost.responder()
            harness.store.resync(Fixtures.MAC)
            assertNull(harness.mac().error)
            runCurrent()
            assertNotNull(harness.mac().snapshot)
        }

    /** A host whose threads are `t0…` and whose pages hold one message of `size` characters. */
    private fun manyThreads(
        count: Int,
        size: Int = 10,
        older: Boolean = false,
    ): (JsonObject) -> JsonElement? {
        val template = Fixtures.legacySnapshot()
        val snapshot =
            template.copy(
                threads = List(count) { template.threads[0].copy(id = "t$it", position = it) },
                items = emptyList(),
                queued = emptyList(),
            )
        return { frame ->
            when (frame.call()) {
                "snapshot" -> FakeHost.result(frame, snapshot.toJson())
                "transcript_page" -> {
                    val thread = frame.args().getValue("threadId").jsonPrimitive.content
                    val before = frame.args()["before"]?.jsonPrimitive?.content?.toLong()
                    val seq = (before ?: 11) - 1
                    val message = item("m$seq", ItemKind.User, seq = seq, text = "x".repeat(size), thread = thread)
                    FakeHost.result(frame, TranscriptPage(thread, listOf(message), before = if (older && seq > 8) seq else null).toJson())
                }
                else -> FakeHost.result(frame, JsonObject(emptyMap()))
            }
        }
    }

    @Test
    fun loadEarlierPagesBackwardsUntilTheHostHasNoMore() =
        runTest {
            val harness = Harness(this, responder = manyThreads(1, older = true))
            val store = harness.store
            harness.connect(this)
            val key = ThreadKey(Fixtures.MAC, "t0")
            store.ensureTranscript(key)
            runCurrent()
            assertEquals(10L, store.transcript(key).before)
            assertTrue(store.loadEarlier(key), "a read began")
            assertFalse(store.loadEarlier(key), "one read at a time")
            runCurrent()
            assertTrue(store.loadEarlier(key))
            runCurrent()
            assertEquals(listOf("m8", "m9", "m10"), store.transcript(key).items.map { it.id })
            assertNull(store.transcript(key).before)
            assertFalse(store.loadEarlier(key), "nothing earlier to read")
            runCurrent()
            assertEquals(listOf(null, "10", "9"), harness.socket.calls("transcript_page").filter { it.host() == Fixtures.MAC }.map { it.args()["before"]?.jsonPrimitive?.content })
        }

    @Test
    fun theCacheEvictsLeastRecentlyOpenedTranscriptsButNotTheVisibleOne() =
        runTest {
            val harness = Harness(this, responder = manyThreads(10))
            val store = harness.store
            harness.connect(this)
            val keys = List(10) { ThreadKey(Fixtures.MAC, "t$it") }
            store.ensureTranscript(keys[0])
            runCurrent()
            for (key in keys.drop(1)) {
                store.ensureTranscript(key)
                runCurrent()
                store.releaseTranscript(key)
            }
            assertEquals(setOf(keys[0]) + keys.takeLast(8), store.transcripts.value.keys, "eight released transcripts and the visible one")
            store.releaseTranscript(keys[0])
            assertEquals(keys.drop(3).toSet() + keys[0], store.transcripts.value.keys)
        }

    @Test
    fun theCacheKeepsAtMostEightMebibytesOfReleasedTranscripts() =
        runTest {
            val harness = Harness(this, responder = manyThreads(4, size = 3 * 1024 * 1024))
            val store = harness.store
            harness.connect(this)
            val keys = List(4) { ThreadKey(Fixtures.MAC, "t$it") }
            for (key in keys) {
                store.ensureTranscript(key)
                runCurrent()
                store.releaseTranscript(key)
            }
            assertEquals(keys.takeLast(2).toSet(), store.transcripts.value.keys)
        }

    @Test
    fun dashboardsMergeHostsAndASettledCopyRetiresAnOlderOpenOne() =
        runTest {
            val base = Fixtures.legacySnapshotJson()
            val snapshot = JsonObject(base + ("capabilities" to RiverPilotJson.parseToJsonElement("""{"dashboard":true}""")))

            fun pr(
                url: String,
                checked: String,
            ) = DashboardPR(url, url, 7, Fixtures.SHIP, null, "Ship", "Title", "open", autoMerge = false, lastCheckedAt = checked)
            val boards =
                mapOf(
                    Fixtures.MAC to MobileDashboard(listOf(pr("https://github.com/o/r/pull/1", "2026-01-01"), pr("https://github.com/o/r/pull/2", "2026-01-01")), emptyList(), null, 2, moreHistory = false, truncated = false),
                    Fixtures.MINI to
                        MobileDashboard(
                            listOf(pr("https://github.com/o/r/pull/1", "2026-01-02")),
                            listOf(HistoryEntry("h1", Fixtures.SHIP, null, "Ship", "2026-01-02T00:00:00Z", "reply", "done")),
                            listOf(SettledPR("https://github.com/o/r/pull/2", "2026-01-03")),
                            1,
                            moreHistory = false,
                            truncated = false,
                        ),
                )
            val harness =
                Harness(this, responder = { frame ->
                    when (frame.call()) {
                        "snapshot" -> FakeHost.result(frame, snapshot)
                        "dashboard" -> FakeHost.result(frame, boards.getValue(frame.host()).toJson())
                        else -> null
                    }
                })
            harness.connect(this)
            val dashboard = DashboardStore()
            dashboard.refresh(harness.store)
            val rows = dashboard.pullRequests(harness.store)
            assertEquals(listOf(Fixtures.MINI to "https://github.com/o/r/pull/1"), rows.map { it.hostId to it.pr.url })
            assertEquals(ThreadKey(Fixtures.MINI, Fixtures.SHIP), rows.single().threadKey)
            val asked = harness.socket.calls("dashboard").filter { it.host() == Fixtures.MAC }.map { it.args().getValue("open").decode<List<String>>() }
            assertEquals(listOf(emptyList(), listOf("https://github.com/o/r/pull/1", "https://github.com/o/r/pull/2")), asked, "hosts are asked once more about URLs first seen in this refresh")
            assertEquals(listOf(null, "2026-01-03"), SettledPR("u", null).let { listOf(it, SettledPR("u", "2026-01-03")) }.map { it.toJson().decode<SettledPR>().lastCheckedAt })
            assertTrue(dashboard.errors.value.isEmpty())
        }

    @Test
    fun aQuestionDraftOutlivesItsCardAndASubmissionIsSentOnce() =
        runTest {
            val harness = Harness(this)
            harness.connect(this)
            val question = harness.mac().snapshot!!.items.first { it.kind == ItemKind.Question }
            val drafts = QuestionDrafts(harness.store, backgroundScope + StandardTestDispatcher(testScheduler))
            val key = drafts.key(Fixtures.MAC, question)

            drafts.set(Fixtures.MAC, question, "q1", Answer(text = "half an ans"))
            drafts.set(Fixtures.MAC, question, "q1", Answer(selected = listOf("Roots"), text = "half an answer"))
            assertEquals(QuestionDraft(mapOf("q1" to Answer(listOf("Roots"), "half an answer"))), drafts.drafts.value[key])

            harness.socket.responder = FakeHost.responder(failing = setOf("answer_question"))
            drafts.answer(Fixtures.MAC, question)
            drafts.answer(Fixtures.MAC, question)
            assertEquals(true, drafts.drafts.value[key]?.sending, "shown as sending before the host answers")
            runCurrent()
            assertEquals(1, harness.socket.calls("answer_question").size, "a second tap while sending is not a second answer")
            val failed = drafts.drafts.value.getValue(key)
            assertFalse(failed.sending)
            assertTrue(failed.error!!.contains("failed on purpose"))
            assertEquals("half an answer", failed.answers.getValue("q1").text, "a failure keeps what was typed")

            harness.socket.responder = FakeHost.responder()
            drafts.answer(Fixtures.MAC, question)
            runCurrent()
            assertEquals(QuestionDraft(failed.answers, sending = true), drafts.drafts.value[key], "sending until the host resolves the item")
            assertEquals(failed.answers.toJson(), harness.socket.calls("answer_question").last().args()["answers"])

            harness.socket.deliver("""{"type":"hosts","hosts":[]}""")
            runCurrent()
            assertEquals(1, drafts.drafts.value.size, "a host that went offline still lists the request")
            harness.socket.deliver(FakeHost.hostsFrame)
            runCurrent()
            assertEquals(1, drafts.drafts.value.size)
            val resolved = RiverPilotJson.encodeToJsonElement(Item.serializer(), question.copy(state = ItemState.Resolved))
            harness.socket.deliver(
                FakeHost.event(
                    buildJsonObject {
                        put("kind", "item")
                        put("threadId", question.threadId)
                        put("item", resolved)
                    },
                ),
            )
            runCurrent()
            assertTrue(drafts.drafts.value.isEmpty(), "the host resolved the request, so its draft is gone without a card")
        }

    @Test
    fun aDraftOfADeletedThreadIsDroppedAndALateFailureDoesNotBringItBack() =
        runTest {
            val gate = Gate({ it.call() == "answer_question" }, FakeHost.responder(failing = setOf("answer_question")))
            val harness = Harness(this, responder = gate)
            harness.connect(this)
            val question = harness.mac().snapshot!!.items.first { it.kind == ItemKind.Question }
            val drafts = QuestionDrafts(harness.store, backgroundScope + StandardTestDispatcher(testScheduler))
            drafts.set(Fixtures.MAC, question, "q1", Answer(text = "typed"))
            drafts.answer(Fixtures.MAC, question)
            runCurrent()
            harness.socket.deliver(
                FakeHost.event(
                    buildJsonObject {
                        put("kind", "threadDeleted")
                        put("threadId", question.threadId)
                        put("deleted", true)
                    },
                ),
            )
            runCurrent()
            assertTrue(drafts.drafts.value.isEmpty())
            gate.release(harness.socket)
            runCurrent()
            assertTrue(drafts.drafts.value.isEmpty())
        }

    @Test
    fun aHostWithoutTheDashboardCapabilityIsNotAsked() =
        runTest {
            val legacy = JsonObject(Fixtures.legacySnapshotJson() - "capabilities")
            val harness = Harness(this, responder = { if (it.call() == "snapshot") FakeHost.result(it, legacy) else null })
            harness.connect(this)
            assertFailsWith<StoreError.DashboardUnsupported> { harness.store.dashboard(Fixtures.MAC) }
            DashboardStore().refresh(harness.store)
            assertTrue(harness.socket.calls("dashboard").isEmpty())
        }

    @Test
    fun anOpenThreadSaysItIsCheckingUntilItShowsTheHostsNewestMessages() =
        runTest {
            val gate = Gate({ it.host() == Fixtures.MAC && it.call() in setOf("snapshot", "transcript_page") })
            val harness = Harness(this, responder = gate)

            fun status() = ThreadSyncStatus.of(harness.store.connection.value, harness.store.host(Fixtures.MAC), Fixtures.SHIP, harness.store.transcript(ship))
            assertEquals(ThreadSyncStatus.Reconnecting(null), status())

            harness.connect(this)
            harness.store.ensureTranscript(ship)
            assertTrue(harness.mac().syncing)
            assertEquals(ThreadSyncStatus.Checking, status(), "the thread list is on its way")

            gate.release(harness.socket)
            runCurrent()
            assertFalse(harness.mac().syncing)
            assertTrue(harness.store.transcript(ship).loading)
            assertEquals(ThreadSyncStatus.Checking, status(), "the thread's messages are on their way")

            gate.release(harness.socket)
            runCurrent()
            assertEquals(ThreadSyncStatus.UpToDate, status())
            assertTrue(status().let { !it.isBusy })
            assertNull(harness.store.lastFailure.value)
        }

    @Test
    fun aLostConnectionShowsItsReasonAtOnceAndKeepsItAfterRecovery() =
        runTest {
            val harness = Harness(this)
            harness.connect(this)
            harness.store.ensureTranscript(ship)
            runCurrent()

            harness.opener.enqueue(ScriptedSocket().also { it.responder = FakeHost.responder() })
            harness.socket.drop()
            runCurrent()
            val offline = ThreadSyncStatus.of(harness.store.connection.value, harness.store.host(Fixtures.MAC), Fixtures.SHIP, harness.store.transcript(ship))
            val reason = assertNotNull((offline as? ThreadSyncStatus.Reconnecting)?.reason, "$offline")
            assertTrue(offline.isBusy)
            assertFalse(harness.mac().syncing)
            assertEquals(ConnectionFailure(reason, testScheduler.currentTime), harness.store.lastFailure.value)

            advanceTimeBy(RelayTiming().firstBackoff)
            runCurrent()
            assertEquals(ConnectionState.Open, harness.store.connection.value)
            assertEquals(
                ThreadSyncStatus.Reconnecting(null),
                ThreadSyncStatus.of(ConnectionState.Connecting, harness.store.host(Fixtures.MAC), Fixtures.SHIP, harness.store.transcript(ship)),
            )
            assertEquals(reason, harness.store.lastFailure.value?.reason, "Settings still says why it dropped")
        }

    @Test
    fun aDesktopThatLeftAndAFailedLoadAreNotShownAsChecking() {
        val away = HostState(Fixtures.MAC, "Mac", online = false, lastSeen = 5)
        assertEquals(ThreadSyncStatus.HostAway("Mac", 5), ThreadSyncStatus.of(ConnectionState.Open, away, Fixtures.SHIP, TranscriptState()))
        assertEquals(
            ThreadSyncStatus.HostAway(null, null),
            ThreadSyncStatus.of(ConnectionState.Open, null, Fixtures.SHIP, TranscriptState()),
            "a connection that does not list the desktop is not one still connecting",
        )
        assertFalse(ThreadSyncStatus.HostAway(null, null).isBusy)
        val failed = HostState(Fixtures.MAC, "Mac", online = true, lastSeen = 5, error = "Could not load threads: no")
        assertEquals(
            ThreadSyncStatus.Failed("Could not load threads: no"),
            ThreadSyncStatus.of(ConnectionState.Open, failed, Fixtures.SHIP, TranscriptState()),
        )
    }

    @Test
    fun aThreadTheHostNoLongerListsIsGoneAndNotChecking() =
        runTest {
            val harness = Harness(this)
            harness.connect(this)
            harness.store.ensureTranscript(ship)
            runCurrent()
            val statuses = ArrayList<ThreadSyncStatus>()
            backgroundScope.launch(StandardTestDispatcher(testScheduler)) { harness.store.syncStatus(ship).collect(statuses::add) }
            runCurrent()
            assertEquals(listOf<ThreadSyncStatus>(ThreadSyncStatus.UpToDate), statuses)

            harness.socket.deliver(
                FakeHost.event(
                    buildJsonObject {
                        put("kind", "threadDeleted")
                        put("threadId", Fixtures.SHIP)
                        put("deleted", true)
                    },
                ),
            )
            runCurrent()
            assertEquals(ThreadSyncStatus.Gone, statuses.last())
            assertFalse(statuses.last().isBusy)
        }

    @Test
    fun aRefreshThatCannotReachTheVisibleMessageFailsAndKeepsTheMessages() =
        runTest {
            var far = false
            val template = Fixtures.legacySnapshot()
            val snapshot = template.copy(threads = listOf(template.threads[0].copy(id = "t0")), items = emptyList(), queued = emptyList())
            val harness =
                Harness(this, responder = { frame ->
                    when (frame.call()) {
                        "snapshot" -> FakeHost.result(frame, snapshot.toJson())
                        "transcript_page" -> {
                            // Near, the thread is one message. Far, every page is one newer message and there is always an older one.
                            val seq = if (far) (frame.args()["before"]?.jsonPrimitive?.content?.toLong() ?: 1001) - 1 else 1
                            val page = TranscriptPage("t0", listOf(item("m$seq", ItemKind.User, seq = seq, thread = "t0")), before = seq.takeIf { far })
                            FakeHost.result(frame, page.toJson())
                        }
                        else -> FakeHost.result(frame, JsonObject(emptyMap()))
                    }
                })
            val store = harness.store
            val key = ThreadKey(Fixtures.MAC, "t0")
            harness.connect(this)
            store.ensureTranscript(key)
            runCurrent()
            store.setTranscriptAnchor(key, store.transcript(key).entries.single().id)
            assertNotNull(store.transcript(key).scrollAnchor)

            far = true
            store.resync(Fixtures.MAC)
            runCurrent()
            val transcript = store.transcript(key)
            assertEquals(listOf("m1"), transcript.items.map { it.id })
            assertFalse(transcript.loading)
            assertEquals(ThreadSyncStatus.Failed(StoreError.VisibleHistoryLimit().message!!), ThreadSyncStatus.of(store.connection.value, harness.mac(), "t0", transcript))
            assertNotNull(store.error.value)
        }

    @Test
    fun aRefreshLeavesARunningCheckToFinishAndReloadsOnceItHas() =
        runTest {
            val gate = Gate({ it.host() == Fixtures.MAC && it.call() in setOf("snapshot", "transcript_page") })
            val harness = Harness(this, responder = gate)
            val store = harness.store

            fun calls(name: String) = harness.socket.calls(name).count { it.host() == Fixtures.MAC }
            harness.connect(this)
            store.ensureTranscript(ship)

            store.refresh(ship)
            store.refresh(ship)
            runCurrent()
            assertEquals(1, calls("snapshot"), "a pull while the thread list loads does not start it again")

            gate.release(harness.socket)
            runCurrent()
            assertTrue(store.transcript(ship).loading)
            store.refresh(ship)
            runCurrent()
            assertEquals(1, calls("snapshot"), "nor while the thread's messages load")
            assertEquals(1, calls("transcript_page"))

            gate.release(harness.socket)
            runCurrent()
            assertEquals(ThreadSyncStatus.UpToDate, store.currentSyncStatus(ship))

            store.refresh(ship)
            runCurrent()
            assertEquals(2, calls("snapshot"), "an up to date thread is loaded again")
            assertEquals(ThreadSyncStatus.Checking, store.currentSyncStatus(ship))
            gate.release(harness.socket)
            runCurrent()
            gate.release(harness.socket)
            runCurrent()
            assertEquals(ThreadSyncStatus.UpToDate, store.currentSyncStatus(ship))
            assertEquals(2, calls("transcript_page"))
        }

    /**
     * One thread, `t0`, whose newest page is a prompt at seq 30. `older` answers each earlier
     * page from the `before` it was asked with.
     */
    private fun history(older: (Long) -> TranscriptPage): (JsonObject) -> JsonElement? {
        val template = Fixtures.legacySnapshot()
        val snapshot = template.copy(threads = listOf(template.threads[0].copy(id = "t0")), items = emptyList(), queued = emptyList())
        return { frame ->
            when (frame.call()) {
                "snapshot" -> FakeHost.result(frame, snapshot.toJson())
                "transcript_page" -> {
                    val before = frame.args()["before"]?.jsonPrimitive?.content?.toLong()
                    val page =
                        if (before == null) TranscriptPage("t0", listOf(item("u30", ItemKind.User, seq = 30, thread = "t0")), before = 30) else older(before)
                    FakeHost.result(frame, page.toJson())
                }
                else -> FakeHost.result(frame, JsonObject(emptyMap()))
            }
        }
    }

    private fun work(seq: Long) = item("tool$seq", ItemKind.Tool, seq = seq, thread = "t0")

    @Test
    fun loadEarlierReadsPastPagesOfToolCallsToTheMessageBeforeThem() =
        runTest {
            val harness =
                Harness(this, responder = history { before ->
                    when (before) {
                        30L -> TranscriptPage("t0", listOf(work(20), work(21)), before = 20)
                        20L -> TranscriptPage("t0", listOf(work(10)), before = 10)
                        else -> TranscriptPage("t0", listOf(item("u5", ItemKind.User, seq = 5, thread = "t0"), work(6)), before = null)
                    }
                })
            val store = harness.store
            val key = ThreadKey(Fixtures.MAC, "t0")
            harness.connect(this)
            store.ensureTranscript(key)
            runCurrent()
            assertEquals(listOf("u30"), store.transcript(key).entries.map { it.id })

            store.loadEarlier(key)
            runCurrent()
            val transcript = store.transcript(key)
            assertEquals(listOf("u5", "tool6", "tool10", "tool20", "tool21", "u30"), transcript.items.map { it.id })
            assertEquals(3, transcript.entries.size, "the prompt, one Working row for every tool call, and the newest prompt")
            assertTrue(transcript.entries.first() is TranscriptEntry.Message, "one tap reached a message")
            assertNull(transcript.before)
            assertFalse(transcript.earlierWorkOnly)
            assertNull(transcript.error)
            assertEquals(listOf(null, "30", "20", "10"), harness.socket.calls("transcript_page").filter { it.host() == Fixtures.MAC }.map { it.args()["before"]?.jsonPrimitive?.content })
        }

    @Test
    fun loadEarlierStopsAtItsLimitSaysOnlyWorkWasFoundAndGoesOnWithTheNextTap() =
        runTest {
            val harness = Harness(this, responder = history { before -> TranscriptPage("t0", listOf(work(before - 1)), before = before - 1) })
            val store = harness.store
            val key = ThreadKey(Fixtures.MAC, "t0")

            fun pages() = harness.socket.calls("transcript_page").count { it.host() == Fixtures.MAC }
            harness.connect(this)
            store.ensureTranscript(key)
            runCurrent()
            assertFalse(store.transcript(key).earlierWorkOnly)

            store.loadEarlier(key)
            runCurrent()
            var transcript = store.transcript(key)
            assertEquals(11, pages(), "the newest page and ten earlier ones")
            assertTrue(transcript.earlierWorkOnly)
            assertEquals(20L, transcript.before)
            assertNull(transcript.error, "reaching the limit is not a failure")
            assertFalse(transcript.loading)
            assertEquals(2, transcript.entries.size, "the tool calls are one Working row above the prompt")

            store.loadEarlier(key)
            runCurrent()
            transcript = store.transcript(key)
            assertEquals(21, pages())
            assertEquals(10L, transcript.before)
            assertTrue(transcript.earlierWorkOnly)
        }

    @Test
    fun loadEarlierThatEndsTheHistoryWithOnlyToolCallsLeavesNoNote() =
        runTest {
            val harness = Harness(this, responder = history { TranscriptPage("t0", listOf(work(20)), before = null) })
            val store = harness.store
            val key = ThreadKey(Fixtures.MAC, "t0")
            harness.connect(this)
            store.ensureTranscript(key)
            runCurrent()
            store.loadEarlier(key)
            runCurrent()
            assertNull(store.transcript(key).before, "nothing is left to load, so the button goes")
            assertFalse(store.transcript(key).earlierWorkOnly)
            assertEquals(listOf("tool20", "u30"), store.transcript(key).items.map { it.id })
        }

    @Test
    fun loadEarlierDoesNotStopAtAQuestionTheConversationAlreadyShows() =
        runTest {
            // The snapshot carries the pending question, so it is a row before any earlier page holds it.
            val question = item("q8", ItemKind.Question, ItemState.Pending, seq = 8, thread = "t0")
            val template = Fixtures.legacySnapshot()
            val snapshot = template.copy(threads = listOf(template.threads[0].copy(id = "t0")), items = listOf(question), queued = emptyList())
            val pages = history { before ->
                when (before) {
                    30L -> TranscriptPage("t0", listOf(question, work(20)), before = 8)
                    else -> TranscriptPage("t0", listOf(item("u5", ItemKind.User, seq = 5, thread = "t0")), before = null)
                }
            }
            val harness = Harness(this, responder = { frame -> if (frame.call() == "snapshot") FakeHost.result(frame, snapshot.toJson()) else pages(frame) })
            val store = harness.store
            val key = ThreadKey(Fixtures.MAC, "t0")
            harness.connect(this)
            store.ensureTranscript(key)
            runCurrent()
            assertEquals(listOf("q8", "u30"), store.transcript(key).entries.map { it.id })

            store.loadEarlier(key)
            runCurrent()
            assertEquals(listOf("u5", "q8", "tool20", "u30"), store.transcript(key).items.map { it.id }, "the page with the known question did not end the tap")
            assertFalse(store.transcript(key).earlierWorkOnly)
        }

    @Test
    fun loadEarlierNeverHidesARowAlreadyShown() =
        runTest {
            // The snapshot's pending question is older than every page, so it shows above the newest
            // page; the next "Load earlier" puts its page under it and must not hide it, or the next
            // tap reveals it and reads nothing.
            val question = item("q3", ItemKind.Question, ItemState.Pending, seq = 3, thread = "t0")
            val template = Fixtures.legacySnapshot()
            val snapshot = template.copy(threads = listOf(template.threads[0].copy(id = "t0")), items = listOf(question), queued = emptyList())
            // The newest page is `u30` (before 30); then 10..29, then 5..9 and the end.
            val pages = history { before ->
                when (before) {
                    30L -> TranscriptPage("t0", (10..29).map { item("n$it", ItemKind.Assistant, seq = it.toLong(), thread = "t0", text = "Note $it") }, before = 10)
                    else -> TranscriptPage("t0", (5..9).map { item("n$it", ItemKind.Assistant, seq = it.toLong(), thread = "t0", text = "Note $it") }, before = null)
                }
            }
            val harness = Harness(this, responder = { frame -> if (frame.call() == "snapshot") FakeHost.result(frame, snapshot.toJson()) else pages(frame) })
            val store = harness.store
            val key = ThreadKey(Fixtures.MAC, "t0")
            harness.connect(this)
            store.ensureTranscript(key)
            runCurrent()
            assertEquals("q3", store.transcript(key).shown.first().id)
            assertNull(store.transcript(key).floor, "nothing has pinned the window: the newest rows show")

            assertTrue(store.loadEarlier(key))
            runCurrent()
            assertEquals(10L, store.transcript(key).before)
            assertEquals("q3", store.transcript(key).shown.first().id, "the earlier page hid a row already shown")
            assertFalse(store.transcript(key).hidesEarlier)
            assertTrue(store.loadEarlier(key), "the next tap reads the next page, not only reveal a hidden row")
            runCurrent()
            assertNull(store.transcript(key).before)
        }

    /** `t0` with a prompt at seq 30, work at 20 and the question `u5` before it. */
    private fun twoPagesBack() =
        history { before ->
            when (before) {
                30L -> TranscriptPage("t0", listOf(item("n20", ItemKind.Assistant, seq = 20, thread = "t0")), before = 20)
                else -> TranscriptPage("t0", listOf(item("u5", ItemKind.User, seq = 5, thread = "t0")), before = null)
            }
        }

    @Test
    fun aSearchForAnEarlierMessageReadsPagesUntilItIsThere() =
        runTest {
            val harness = Harness(this, responder = twoPagesBack())
            val store = harness.store
            val key = ThreadKey(Fixtures.MAC, "t0")
            harness.connect(this)
            store.ensureTranscript(key)
            runCurrent()

            val found = async { store.seekEarlier(key, "u5") }
            runCurrent()
            assertEquals(Sought.Found, found.await())
            assertEquals(listOf("u5", "n20", "u30"), store.transcript(key).items.map { it.id })
            assertEquals(Sought.Found, store.seekEarlier(key, "u30"), "a message already there needs no read")
            // The history ends without it.
            assertEquals(Sought.Unfound, store.seekEarlier(key, "gone"))
        }

    @Test
    fun aSearchWhoseReadFailsAtOnceStopsAndSearchingAgainFindsIt() =
        runTest {
            var failing = true
            val pages = twoPagesBack()
            val harness =
                Harness(this, responder = { frame ->
                    val earlier = frame.call() == "transcript_page" && frame.args()["before"] != null
                    if (earlier && failing) FakeHost.error(frame, "no") else pages(frame)
                })
            val store = harness.store
            val key = ThreadKey(Fixtures.MAC, "t0")
            harness.connect(this)
            store.ensureTranscript(key)
            runCurrent()

            // The read fails before anyone could see the thread loading: the search still ends.
            val stopped = async { store.seekEarlier(key, "u5") }
            runCurrent()
            assertEquals(Sought.Stopped, stopped.await())
            assertNotNull(store.transcript(key).error)
            assertEquals(1, harness.socket.calls("transcript_page").count { it.args()["before"] != null }, "the failed page is not asked for again")

            // The reader taps again once the host answers; the failed read's error does not stand in the way.
            failing = false
            val found = async { store.seekEarlier(key, "u5") }
            runCurrent()
            assertEquals(Sought.Found, found.await())
            assertNull(store.transcript(key).error)
        }

    @Test
    fun aSearchWhileTheHostIsAwayStops() =
        runTest {
            val harness = Harness(this, responder = twoPagesBack())
            val store = harness.store
            val key = ThreadKey(Fixtures.MAC, "t0")
            harness.connect(this)
            store.ensureTranscript(key)
            runCurrent()
            harness.socket.drop()
            runCurrent()
            assertEquals(Sought.Stopped, store.seekEarlier(key, "u5"))
        }

    @Test
    fun loadEarlierThatFailsOnALaterPageKeepsTheTranscriptAndItsPlace() =
        runTest {
            var failing = true
            val pages = history { before ->
                when (before) {
                    30L -> TranscriptPage("t0", listOf(work(20)), before = 20)
                    else -> TranscriptPage("t0", listOf(item("u5", ItemKind.User, seq = 5, thread = "t0")), before = null)
                }
            }
            val harness =
                Harness(this, responder = { frame ->
                    val second = frame.call() == "transcript_page" && frame.args()["before"]?.jsonPrimitive?.content == "20"
                    if (second && failing) FakeHost.error(frame, "no") else pages(frame)
                })
            val store = harness.store
            val key = ThreadKey(Fixtures.MAC, "t0")
            harness.connect(this)
            store.ensureTranscript(key)
            runCurrent()

            store.loadEarlier(key)
            runCurrent()
            var transcript = store.transcript(key)
            assertEquals(listOf("u30"), transcript.items.map { it.id }, "the page that did arrive is not shown without the rest")
            assertEquals(30L, transcript.before, "no history is skipped")
            assertNotNull(transcript.error)
            assertFalse(transcript.loading)

            failing = false
            store.loadEarlier(key)
            runCurrent()
            transcript = store.transcript(key)
            assertEquals(listOf("u5", "tool20", "u30"), transcript.items.map { it.id })
            assertNull(transcript.error)
        }

    @Test
    fun theSocketIsReplacedAfterALongAbsenceAndKeptWhenTheAppReturnsAMomentLater() {
        val freshness = SocketFreshness(staleAfter = 5_000, keepReplaced = 30_000)
        assertEquals(SocketCheck.ProbeAndResync, freshness.foregrounded(0), "the first start was never in the background")

        freshness.backgrounded(10_000)
        assertTrue(freshness.inBackground)
        assertEquals(SocketCheck.ProbeAndResync, freshness.foregrounded(12_000), "a short absence")
        assertFalse(freshness.inBackground)

        freshness.backgrounded(20_000)
        assertEquals(SocketCheck.Replace, freshness.foregrounded(60_000), "a long absence")
        freshness.backgrounded(61_000)
        assertEquals(SocketCheck.ProbeAndSettle, freshness.foregrounded(70_000), "the socket replaced a moment ago is kept")
        freshness.backgrounded(71_000)
        assertEquals(SocketCheck.Replace, freshness.foregrounded(120_000), "until the replacement is old")
    }

    @Test
    fun aSettledResyncLeavesASnapshotOnItsWayAndWaitsForATranscriptThatIsLoading() =
        runTest {
            val gate = Gate({ it.host() == Fixtures.MAC && it.call() in setOf("snapshot", "transcript_page") })
            val harness = Harness(this, responder = gate)
            val store = harness.store

            fun snapshots(host: String) = harness.socket.calls("snapshot").count { it.host() == host }

            fun pages() = harness.socket.calls("transcript_page").count { it.host() == Fixtures.MAC }
            harness.connect(this)
            assertEquals(1, snapshots(Fixtures.MAC))
            assertEquals(1, snapshots(Fixtures.MINI))

            store.resyncSettled()
            runCurrent()
            assertEquals(1, snapshots(Fixtures.MAC), "its snapshot is on its way and is not started again")
            assertEquals(2, snapshots(Fixtures.MINI), "the host with nothing loading is reloaded")

            gate.release(harness.socket)
            runCurrent()
            store.ensureTranscript(ship)
            runCurrent()
            assertTrue(store.transcript(ship).loading)
            store.resyncSettled()
            runCurrent()
            assertEquals(1, snapshots(Fixtures.MAC), "not while one of its threads loads: that page would be started again")
            assertEquals(1, pages())

            gate.release(harness.socket)
            runCurrent()
            assertTrue(store.transcript(ship).loaded, "the page was kept")
            assertEquals(2, snapshots(Fixtures.MAC), "and the reload that waited for it runs without being asked again")

            gate.release(harness.socket)
            runCurrent()
            gate.release(harness.socket)
            runCurrent()
            assertEquals(2, snapshots(Fixtures.MAC), "once: the open thread's refresh after it asks for no other")
            assertEquals(2, pages())
            assertEquals(ThreadSyncStatus.UpToDate, store.currentSyncStatus(ship))
        }

    @Test
    fun aReloadThatWaitedIsNotRunAfterTheConnectionWasLostAndEveryHostLoadedAgain() =
        runTest {
            val gate = Gate({ it.host() == Fixtures.MAC && it.call() == "transcript_page" })
            val harness = Harness(this, responder = gate)
            val store = harness.store
            harness.connect(this)
            store.ensureTranscript(ship)
            runCurrent()
            store.resyncSettled()
            runCurrent()

            val second = ScriptedSocket().also { it.responder = FakeHost.responder() }
            harness.opener.enqueue(second)
            harness.socket.drop()
            runCurrent()
            advanceTimeBy(RelayTiming().firstBackoff)
            runCurrent()
            second.deliver(FakeHost.hostsFrame)
            runCurrent()
            assertEquals(1, second.calls("snapshot").count { it.host() == Fixtures.MAC }, "the new connection's snapshot is the reload")
            assertEquals(ThreadSyncStatus.UpToDate, store.currentSyncStatus(ship))
        }

    @Test
    fun transcriptWindowCapsShownEntriesRevealsInChunksAndPinsBackToNewest() {
        val items = (1..250).map { n -> item("u$n", ItemKind.User, text = "msg $n", seq = n.toLong(), thread = Fixtures.SHIP) }
        val full = TranscriptState(loaded = true).withItems(items)
        assertTrue(full.hidesEarlier)
        assertEquals(TranscriptState.WINDOW, full.shown.size)
        assertEquals("u151", full.shown.first().id)
        assertEquals("u250", full.shown.last().id)

        // Appending more items while following newest advances the window without unbounded growth.
        val more = (251..350).map { n -> item("u$n", ItemKind.User, text = "msg $n", seq = n.toLong(), thread = Fixtures.SHIP) }
        val advanced = full.withItems(items + more)
        assertTrue(advanced.hidesEarlier)
        assertEquals(TranscriptState.WINDOW, advanced.shown.size)
        assertEquals("u251", advanced.shown.first().id)
        assertEquals("u350", advanced.shown.last().id)

        val revealed = full.revealEarlier()
        assertTrue(revealed.hidesEarlier)
        assertEquals(TranscriptState.WINDOW * 2, revealed.shown.size)
        assertEquals("u51", revealed.shown.first().id)
        assertNotEquals(full, revealed)

        // Appending while viewing revealed history keeps the revealed floor intact.
        val revealedWithNew = revealed.withItems(items + more.take(5))
        assertEquals("u51", revealedWithNew.shown.first().id)
        assertEquals("u255", revealedWithNew.shown.last().id)

        val all = revealed.revealEarlier()
        assertFalse(all.hidesEarlier)
        assertEquals(250, all.shown.size)
        assertEquals("u1", all.shown.first().id)

        val pinned = all.pinToNewest()
        assertTrue(pinned.hidesEarlier)
        assertEquals(TranscriptState.WINDOW, pinned.shown.size)
        assertEquals("u151", pinned.shown.first().id)
    }

    @Test
    fun releaseTranscriptPreservesRevealedWindowAcrossTemporaryNavigation() =
        runTest {
            val items = (1..150).map { n -> item("u$n", ItemKind.User, text = "msg $n", seq = n.toLong(), thread = Fixtures.SHIP) }
            val harness = Harness(this, responder = { frame ->
                if (frame.call() == "transcript_page") FakeHost.result(frame, TranscriptPage(Fixtures.SHIP, items).toJson())
                else FakeHost.responder()(frame)
            })
            val store = harness.store
            harness.connect(this)
            store.ensureTranscript(ship)
            runCurrent()
            assertEquals(TranscriptState.WINDOW, store.transcript(ship).shown.size)

            store.revealEarlier(ship)
            val total = store.transcript(ship).entries.size
            assertTrue(total >= 150)
            assertEquals(total, store.transcript(ship).shown.size)
            assertFalse(store.transcript(ship).hidesEarlier)

            // Navigating to Settings releases the screen temporarily without collapsing the expanded window.
            store.releaseTranscript(ship)
            store.ensureTranscript(ship)
            assertEquals(total, store.transcript(ship).shown.size)
            assertFalse(store.transcript(ship).hidesEarlier)

            store.pinTranscriptToNewest(ship)
            assertEquals(TranscriptState.WINDOW, store.transcript(ship).shown.size)
        }

    @Test
    fun transcriptWindowIgnoresUnsequencedTailItemsWhenComputingFloor() {
        val sequenced = (1..120).map { n -> item("u$n", ItemKind.User, text = "msg $n", seq = n.toLong(), thread = Fixtures.SHIP) }
        val unsequenced = (1..105).map { n -> item("pending-$n", ItemKind.User, text = "tail $n", seq = null, thread = Fixtures.SHIP) }
        val state = TranscriptState(loaded = true).withItems(sequenced + unsequenced)
        assertEquals(TranscriptState.WINDOW, state.shown.size)
        assertEquals("pending-105", state.shown.last().id)

        val revealed = state.revealEarlier()
        assertEquals(TranscriptState.WINDOW * 2, revealed.shown.size)
        assertTrue(revealed.shown.any { it.id == "u120" }, "revealing across unsequenced tail items exposes sequenced history")
        assertEquals("pending-105", revealed.shown.last().id)
    }

    @Test
    fun delayedLoadEarlierDoesNotRepinWindowAfterReturningToNewest() =
        runTest {
            val newest = (101..250).map { n -> item("u$n", ItemKind.User, text = "msg $n", seq = n.toLong(), thread = Fixtures.SHIP) }
            val older = (1..100).map { n -> item("u$n", ItemKind.User, text = "msg $n", seq = n.toLong(), thread = Fixtures.SHIP) }
            val gate = Gate(
                held = { it.call() == "transcript_page" && it.args()["before"] != null },
                answer = { frame ->
                    if (frame.call() != "transcript_page") FakeHost.responder()(frame)
                    else if (frame.args()["before"] == null) FakeHost.result(frame, TranscriptPage(Fixtures.SHIP, newest, before = 101).toJson())
                    else FakeHost.result(frame, TranscriptPage(Fixtures.SHIP, older, before = null).toJson())
                },
            )
            val harness = Harness(this, responder = gate)
            val store = harness.store
            harness.connect(this)
            store.ensureTranscript(ship)
            runCurrent()
            assertEquals(TranscriptState.WINDOW, store.transcript(ship).shown.size)

            // Start Load earlier, then return to newest before the older page arrives.
            assertTrue(store.loadEarlier(ship))
            runCurrent()
            assertEquals(1, gate.waiting.size)
            store.pinTranscriptToNewest(ship)
            gate.release(harness.socket)
            runCurrent()

            // Older items are merged into history, but floor remains unpinned so appending stays bounded at WINDOW.
            assertEquals(null, store.transcript(ship).floor)
            assertEquals(TranscriptState.WINDOW, store.transcript(ship).shown.size)
            for (seq in 251..370L) {
                harness.socket.deliver(itemEvent("u$seq", "user", "msg $seq", seq))
            }
            runCurrent()
            assertEquals(TranscriptState.WINDOW, store.transcript(ship).shown.size)
            assertEquals("u370", store.transcript(ship).shown.last().id)
        }

    @Test
    fun threadGroupingMarksAlertedThreadsAsWaiting() {
        val snapshot = Fixtures.legacySnapshot()
        val quiet = snapshot.threads.first().copy(placement = Placement.Active, unread = false, status = ThreadStatus.Idle)
        val alerted = snapshot.copy(threads = listOf(quiet), sidebarThreads = null, alerts = mapOf(quiet.id to 1), items = emptyList())
        val host = HostState(Fixtures.MAC, "Mac", online = true, lastSeen = 0, snapshot = alerted)
        val sections = ThreadGrouping.byWarp(listOf(host), Fixtures.MAC, Placement.Active)
        val row = sections.flatMap { it.rows }.first { it.thread.id == quiet.id }
        assertEquals(Attention.Waiting, row.attention)
    }

    @Test
    fun meteredNetworkSkipsBackgroundPrefetchWhileAllowingExplicitOpen() =
        runTest {
            val harness = Harness(this, prefetchLimit = 4)
            val meteredStore =
                ThreadStore(
                    harness.relay,
                    backgroundScope + StandardTestDispatcher(testScheduler),
                    StandardTestDispatcher(testScheduler),
                    prefetchLimit = 4,
                    isMetered = { true },
                )
            meteredStore.start()
            harness.socket.deliver(FakeHost.hostsFrame)
            runCurrent()
            assertTrue(harness.socket.calls("transcript_page").isEmpty(), "metered link does not prefetch closed threads")
            meteredStore.ensureTranscript(ship)
            runCurrent()
            assertTrue(meteredStore.transcript(ship).loaded)
        }

    @Test
    fun threadTitleResolvesAcrossConnectedHosts() {
        val snapshotA = Fixtures.legacySnapshot()
        val snapshotB = snapshotA.copy(
            threads = listOf(snapshotA.threads.first().copy(id = "remote-thread", title = "Peer on Mini")),
            sidebarThreads = null,
            retiredTitles = null,
        )
        val hosts = listOf(
            HostState(Fixtures.MAC, "Mac", online = true, lastSeen = 0, snapshot = snapshotA),
            HostState(Fixtures.MINI, "Mini", online = true, lastSeen = 0, snapshot = snapshotB),
        )
        assertEquals("Peer on Mini", hosts.threadTitle("remote-thread"))
        assertEquals(Fixtures.MINI, hosts.owner("remote-thread", Fixtures.MAC))
    }
}
