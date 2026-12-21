package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue
import kotlinx.coroutines.async
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

class DashboardStoreTest {
    private fun pr(
        url: String,
        threadId: String = Fixtures.SHIP,
        threadHost: String? = null,
        title: String = "PR",
        lastCheckedAt: String? = "2026-04-01T10:00:00Z",
    ) =
        DashboardPR(
            id = url,
            url = url,
            number = url.substringAfterLast('/').toIntOrNull(),
            threadId = threadId,
            threadHost = threadHost,
            threadTitle = "Thread",
            title = title,
            state = "open",
            autoMerge = false,
            lastCheckedAt = lastCheckedAt,
        )

    private fun dashboard(
        prs: List<DashboardPR> = emptyList(),
        history: List<HistoryEntry> = emptyList(),
        settled: List<SettledPR>? = null,
        totalPRs: Int = prs.size,
    ): JsonObject =
        RiverPilotJson.parseToJsonElement(
                RiverPilotJson.encodeToString(
                    MobileDashboard(
                        prs = prs,
                        history = history,
                        settled = settled,
                        totalPRs = totalPRs,
                        moreHistory = false,
                        truncated = false,
                    )
                )
            )
            .jsonObject

    private fun dashboardCapableSnapshot(): JsonObject {
        val snapshot = Fixtures.snapshotJson()
        val capabilities =
            JsonObject(
                snapshot.getValue("capabilities").jsonObject +
                    ("dashboard" to kotlinx.serialization.json.JsonPrimitive(true))
            )
        return JsonObject(snapshot + ("capabilities" to capabilities))
    }

    @Test
    fun visibleFiltersDeletedAndUnknownThreadsAndAdjustsTotalPrs() = runTest {
        val snapshot = dashboardCapableSnapshot()
        val harness =
            Harness(
                this,
                responder = { frame ->
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, snapshot)
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)

        val keptPr = pr("https://github.com/acme/repo/pull/1", threadId = Fixtures.SHIP)
        val unknownPr = pr("https://github.com/acme/repo/pull/2", threadId = "gone-thread")
        val keptHistory =
            HistoryEntry(
                id = "h1",
                threadId = Fixtures.SHIP,
                threadTitle = "Ship",
                at = "2026-04-01T10:00:00Z",
                kind = "outcome",
                text = "Done",
            )
        val unknownHistory = keptHistory.copy(id = "h2", threadId = "gone-thread")
        val raw =
            MobileDashboard(
                prs = listOf(keptPr, unknownPr),
                history = listOf(keptHistory, unknownHistory),
                totalPRs = 5,
                moreHistory = false,
                truncated = false,
            )

        val filtered = raw.visible(harness.store, Fixtures.MAC)
        assertEquals(listOf(keptPr), filtered.prs)
        assertEquals(listOf(keptHistory), filtered.history)
        assertEquals(4, filtered.totalPRs)

        harness.socket.deliver(
            FakeHost.event(
                buildJsonObject {
                    put("kind", "threadDeleted")
                    put("threadId", Fixtures.SHIP)
                    put("deleted", true)
                }
            )
        )
        runCurrent()
        val afterDelete = raw.visible(harness.store, Fixtures.MAC)
        assertTrue(afterDelete.prs.isEmpty())
        assertTrue(afterDelete.history.isEmpty())
        assertEquals(3, afterDelete.totalPRs)
    }

    @Test
    fun pullRequestsDeduplicatesAcrossHostsByNewestCheckedAtAndExcludesSettled() = runTest {
        val snapshot = dashboardCapableSnapshot()
        val pr1 = "https://github.com/acme/repo/pull/10"
        val pr2 = "https://github.com/acme/repo/pull/11"
        val dashboardCalls = mutableListOf<Pair<String, List<String>>>()
        val harness =
            Harness(
                this,
                responder = { frame ->
                    val call = frame.getValue("call").jsonPrimitive.content
                    val host = frame.getValue("host").jsonPrimitive.content
                    when (call) {
                        "snapshot" -> FakeHost.result(frame, snapshot)
                        "dashboard" -> {
                            val openUrls =
                                frame["args"]
                                    ?.jsonObject
                                    ?.get("open")
                                    ?.jsonArray
                                    ?.map { it.jsonPrimitive.content }
                                    .orEmpty()
                            dashboardCalls.add(host to openUrls)
                            val body =
                                if (host == Fixtures.MAC) {
                                    dashboard(
                                        prs =
                                            listOf(
                                                pr(
                                                    pr1,
                                                    title = "Older Mac copy",
                                                    lastCheckedAt = "2026-04-01T10:00:00Z",
                                                ),
                                                pr(
                                                    pr2,
                                                    title = "Merged elsewhere",
                                                    lastCheckedAt = "2026-04-01T09:00:00Z",
                                                ),
                                            )
                                    )
                                } else {
                                    dashboard(
                                        prs =
                                            listOf(
                                                pr(
                                                    pr1,
                                                    title = "Newer Mini copy",
                                                    lastCheckedAt = "2026-04-01T11:00:00Z",
                                                )
                                            ),
                                        settled =
                                            if (pr2 in openUrls) {
                                                listOf(SettledPR(pr2, "2026-04-01T12:00:00Z"))
                                            } else {
                                                emptyList()
                                            },
                                    )
                                }
                            FakeHost.result(frame, body)
                        }
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)

        val store = DashboardStore()
        store.refresh(harness.store)
        runCurrent()

        // Two passes: pass 1 learns open URLs, pass 2 asks every host to settle them.
        assertTrue(dashboardCalls.any { (host, urls) -> host == Fixtures.MINI && pr2 in urls })
        val rows = store.pullRequests(harness.store)
        assertEquals(listOf(pr1), rows.map { it.pr.url })
        assertEquals("Newer Mini copy", rows.single().pr.title)
        assertEquals(Fixtures.MINI, rows.single().hostId)
    }

    @Test
    fun refreshChunksOverThousandOpenUrlsAndPrunesSettledBeyondLimit() = runTest {
        val snapshot = dashboardCapableSnapshot()
        val prUrls = (1..1005).map { "https://github.com/acme/repo/pull/$it" }
        val openBatches = mutableListOf<Int>()
        val harness =
            Harness(
                this,
                responder = { frame ->
                    val call = frame.getValue("call").jsonPrimitive.content
                    val host = frame.getValue("host").jsonPrimitive.content
                    when (call) {
                        "snapshot" -> FakeHost.result(frame, snapshot)
                        "dashboard" -> {
                            val openUrls =
                                frame["args"]
                                    ?.jsonObject
                                    ?.get("open")
                                    ?.jsonArray
                                    ?.map { it.jsonPrimitive.content }
                                    .orEmpty()
                            if (host == Fixtures.MAC) openBatches.add(openUrls.size)
                            val extraSettled =
                                (1..1010).map { n ->
                                    SettledPR(
                                        "https://github.com/acme/repo/pull/${2000 + n}",
                                        "2026-04-01T12:00:00Z",
                                    )
                                }
                            val activePrs =
                                if (host == Fixtures.MAC) {
                                    prUrls.map { url -> pr(url, threadId = Fixtures.SHIP) }
                                } else {
                                    emptyList()
                                }
                            FakeHost.result(
                                frame,
                                dashboard(prs = activePrs, settled = extraSettled),
                            )
                        }
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)

        val dashboardStore = DashboardStore()
        dashboardStore.refresh(harness.store)
        runCurrent()

        // Pass 1 sends 0 URLs; pass 2 chunks 1005 URLs into 1000 + 5.
        assertEquals(listOf(0, 1000, 5), openBatches)
        // Over SETTLED_LIMIT unlisted settled rows are pruned down to only listed URLs.
        assertTrue(
            dashboardStore.snapshots.value[Fixtures.MAC]!!.settled.orEmpty().size <=
                DashboardStore.SETTLED_LIMIT
        )
    }

    @Test
    fun refreshRecordsErrorsClearsOnRecoveryAndDiscardsStaleGeneration() = runTest {
        val snapshot = dashboardCapableSnapshot()
        var failMac = true
        var heldDashboard: JsonObject? = null
        val harness =
            Harness(
                this,
                responder = { frame ->
                    val call = frame.getValue("call").jsonPrimitive.content
                    val host = frame.getValue("host").jsonPrimitive.content
                    when (call) {
                        "snapshot" -> FakeHost.result(frame, snapshot)
                        "dashboard" -> {
                            if (host == Fixtures.MAC && failMac) {
                                FakeHost.error(frame, "dashboard boom")
                            } else if (host == Fixtures.MAC && heldDashboard == null && !failMac) {
                                heldDashboard = frame
                                null
                            } else {
                                FakeHost.result(frame, dashboard())
                            }
                        }
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)

        val dashboardStore = DashboardStore()
        dashboardStore.refresh(harness.store)
        runCurrent()
        assertTrue(dashboardStore.errors.value[Fixtures.MAC].orEmpty().contains("dashboard boom"))

        // Next refresh holds Mac's response while Mac resyncs to a newer syncGeneration.
        failMac = false
        val inFlight = async { dashboardStore.refresh(harness.store) }
        runCurrent()
        val staleFrame = checkNotNull(heldDashboard)
        harness.store.resync(Fixtures.MAC)
        runCurrent()
        harness.socket.deliver(
            FakeHost.result(
                staleFrame,
                dashboard(prs = listOf(pr("https://github.com/acme/repo/pull/99"))),
            )
        )
        inFlight.await()
        // Stale response from the previous syncGeneration was discarded.
        assertEquals(null, dashboardStore.snapshots.value[Fixtures.MAC])

        // A fresh refresh succeeds and clears the error.
        dashboardStore.refresh(harness.store)
        runCurrent()
        assertEquals(null, dashboardStore.errors.value[Fixtures.MAC])
        assertTrue(Fixtures.MAC in dashboardStore.snapshots.value)
    }

    @Test
    fun failedReporterInvalidatesOnlyItsRowsAndPreventsMergingUntilRecovery() = runTest {
        val linked = pr("https://github.com/acme/repo/pull/9", threadHost = Fixtures.MINI)
        val local = pr("https://github.com/acme/repo/pull/10")
        var failMac = false
        val harness =
            Harness(
                this,
                responder = { frame ->
                    val mac = frame.getValue("host").jsonPrimitive.content == Fixtures.MAC
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, dashboardCapableSnapshot())
                        "dashboard" ->
                            when {
                                mac && failMac -> FakeHost.error(frame, "offline")
                                mac -> FakeHost.result(frame, dashboard(listOf(linked)))
                                else -> FakeHost.result(frame, dashboard(listOf(local)))
                            }
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)
        val board = DashboardStore()
        val store = harness.store
        fun row(pr: DashboardPR) = board.pullRequests(store).single { it.pr.url == pr.url }
        board.refresh(store)
        val target = checkNotNull(board.target(row(linked), store))
        failMac = true
        board.refresh(store)
        assertEquals(PullRequestStage.Blocked, row(linked).pr.stage)
        assertEquals(listOf(PullRequestBadge.Unavailable), row(linked).pr.badges)
        assertEquals(PullRequestStage.Ready, row(local).pr.stage)
        board.merge(target, MergeMethod.Squash, store)
        assertTrue(harness.socket.calls("merge_pr").isEmpty())
        failMac = false
        board.refresh(store)
        assertEquals(PullRequestStage.Ready, row(linked).pr.stage)
        assertEquals(target, board.target(row(linked), store))
    }

    @Test
    fun newerReplicaNeedsCurrentOwnerAndReporterEvenWhenTheirRowsDoNotChange() = runTest {
        val linked = pr("https://github.com/acme/repo/pull/9", threadHost = Fixtures.MINI)
        val owner = linked.copy(threadHost = null, lastCheckedAt = "2026-04-01T09:00:00Z")
        var failOwner = false
        val harness =
            Harness(
                this,
                responder = { frame ->
                    val mini = frame.getValue("host").jsonPrimitive.content == Fixtures.MINI
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, dashboardCapableSnapshot())
                        "dashboard" ->
                            when {
                                mini && failOwner -> FakeHost.error(frame, "offline")
                                mini -> FakeHost.result(frame, dashboard(listOf(owner)))
                                else -> FakeHost.result(frame, dashboard(listOf(linked)))
                            }
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)
        val board = DashboardStore()
        val store = harness.store
        fun row() = board.pullRequests(store).single()
        board.refresh(store)
        assertEquals(linked, row().pr)
        val target = checkNotNull(board.target(row(), store))
        failOwner = true
        board.refresh(store)
        assertEquals(Fixtures.MAC, row().hostId)
        assertEquals(PullRequestBadge.Unavailable, row().pr.statusProblem)
        board.merge(target, MergeMethod.Squash, store)
        assertTrue(harness.socket.calls("merge_pr").isEmpty())
        failOwner = false
        board.refresh(store)
        assertEquals(linked, row().pr)

        for (computer in listOf(Fixtures.MINI, Fixtures.MAC)) {
            store.resync(computer)
            runCurrent()
            assertEquals(PullRequestStage.Blocked, row().pr.stage)
            assertEquals(null, board.target(HostedPR(Fixtures.MAC, linked), store))
            board.refresh(store)
            assertEquals(linked, row().pr)
        }
    }

    @Test
    fun tiedReplicasPreferConflictOrUnavailableRegardlessOfHostOrdering() = runTest {
        val ready = pr("https://github.com/acme/repo/pull/9", threadHost = Fixtures.MINI)
        val conflict = ready.copy(mergeable = "CONFLICTING")
        val unavailable = ready.copy(checkUnavailable = true)
        var mac: DashboardPR? = ready
        var mini = conflict
        val harness =
            Harness(
                this,
                responder = { frame ->
                    val row =
                        if (frame.getValue("host").jsonPrimitive.content == Fixtures.MAC) mac
                        else mini
                    when (frame.getValue("call").jsonPrimitive.content) {
                        "snapshot" -> FakeHost.result(frame, dashboardCapableSnapshot())
                        "dashboard" ->
                            if (row == null) FakeHost.error(frame, "offline")
                            else FakeHost.result(frame, dashboard(listOf(row)))
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)
        val board = DashboardStore()
        for (blocked in listOf(conflict, unavailable)) {
            for (first in listOf(false, true)) {
                mac = if (first) blocked else ready
                mini = if (first) ready else blocked
                board.refresh(harness.store)
                assertEquals(blocked, board.pullRequests(harness.store).single().pr)
            }
        }
        mac = ready
        mini = ready
        board.refresh(harness.store)
        mac = null
        board.refresh(harness.store)
        val owner = board.pullRequests(harness.store).single()
        assertEquals(Fixtures.MINI, owner.hostId)
        assertEquals(ready, owner.pr)
        assertTrue(board.target(owner, harness.store) != null)

        mac = ready.copy(lastCheckedAt = "2026-04-01T11:00:00Z")
        mini = conflict
        board.refresh(harness.store)
        assertEquals(mac, board.pullRequests(harness.store).single().pr)
    }

    @Test
    fun delayedDashboardCannotUndoAConfirmedMergeQueueOrAutoMerge() = runTest {
        for ((wire, expected) in
            listOf("queued" to MergeOutcome.Queued, "armed" to MergeOutcome.Armed)) {
            val url = "https://github.com/acme/repo/pull/19"
            val board = DashboardStore()
            var held: JsonObject? = null
            var hold = false
            var observation = pr(url)
            val harness =
                Harness(
                    this,
                    responder = { frame ->
                        when (frame.getValue("call").jsonPrimitive.content) {
                            "snapshot" -> FakeHost.result(frame, dashboardCapableSnapshot())
                            "dashboard" ->
                                when {
                                    frame.getValue("host").jsonPrimitive.content != Fixtures.MAC ->
                                        FakeHost.result(frame, dashboard())
                                    hold -> {
                                        held = frame
                                        null
                                    }
                                    else -> FakeHost.result(frame, dashboard(listOf(observation)))
                                }
                            "merge_pr" ->
                                FakeHost.result(frame, buildJsonObject { put("outcome", wire) })
                            else -> FakeHost.responder()(frame)
                        }
                    },
                )
            harness.connect(this)
            val store = harness.store
            board.refresh(store)
            val target = checkNotNull(board.target(board.pullRequests(store).single(), store))
            hold = true
            val inFlight = async { board.refresh(store) }
            runCurrent()
            val request = checkNotNull(held)
            hold = false
            observation = observation.copy(lastCheckedAt = "2026-04-01T11:00:00Z")
            board.merge(target, MergeMethod.Squash, store)
            harness.socket.deliver(FakeHost.result(request, dashboard(listOf(observation))))
            inFlight.await()
            assertEquals(expected, board.merges.value[url]?.outcome)
            // Even a new request may return an older cached observation.
            board.refresh(store)
            assertEquals(expected, board.merges.value[url]?.outcome)
            assertTrue(board.pullRequests(store).single().pr.mergeObstacle != null)
            // The owner's clock is behind the phone. Advance through a confirmed
            // row and a reordered stale row before the owner removes it from the queue.
            val cached = observation
            observation =
                observation.copy(
                    lastCheckedAt = "2026-04-01T12:00:00Z",
                    mergeQueue = if (expected == MergeOutcome.Queued) "queued" else null,
                    autoMerge = expected == MergeOutcome.Armed,
                )
            board.refresh(store)
            observation = cached.copy(lastCheckedAt = "2026-04-01T11:59:59Z")
            board.refresh(store)
            assertEquals(expected, board.merges.value[url]?.outcome)
            observation = observation.copy(lastCheckedAt = "2026-04-01T12:00:01Z")
            board.refresh(store)
            assertEquals(null, board.merges.value[url])
            assertEquals(null, board.pullRequests(store).single().pr.mergeObstacle)
        }
    }

    @Test
    fun followRefreshesOnStartAndEveryThirtySecondsOnVirtualClock() = runTest {
        val snapshot = dashboardCapableSnapshot()
        var macDashboardCalls = 0
        val harness =
            Harness(
                this,
                responder = { frame ->
                    val call = frame.getValue("call").jsonPrimitive.content
                    val host = frame.getValue("host").jsonPrimitive.content
                    when (call) {
                        "snapshot" -> FakeHost.result(frame, snapshot)
                        "dashboard" -> {
                            if (host == Fixtures.MAC) macDashboardCalls += 1
                            FakeHost.result(frame, dashboard())
                        }
                        else -> FakeHost.responder()(frame)
                    }
                },
            )
        harness.connect(this)

        val dashboardStore = DashboardStore()
        val follower =
            backgroundScope.launch(StandardTestDispatcher(testScheduler)) {
                dashboardStore.follow(harness.store)
            }
        runCurrent()
        val initial = macDashboardCalls
        assertTrue(initial >= 1)

        advanceTimeBy(30_000)
        runCurrent()
        assertTrue(macDashboardCalls > initial)
        follower.cancel()
    }
}
