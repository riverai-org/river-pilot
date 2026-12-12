package ai.river.pilot.kit

import java.time.Instant
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UnifiedSidebarTest {
    private val macId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
    private val vmId = "b38929d5-fe84-478d-b119-971680a759c5"
    private val remoteId = "c49a30e6-0f95-489e-c22a-082791b860d6"

    private fun thread(
        id: String,
        title: String,
        position: Int = 0,
        status: ThreadStatus = ThreadStatus.Idle,
        unread: Boolean = false,
        warp: String? = null,
        parent: String? = null,
        placement: Placement = Placement.Active,
        lastUsedAt: String? = null,
    ) =
        RiverPilotThread(
            id = id,
            title = title,
            cwd = "/work",
            model = "m",
            placement = placement,
            position = position,
            lastUsedAt = lastUsedAt,
            status = status,
            unread = unread,
            warp = warp,
            parent = parent,
        )

    @Test
    fun unifiedDedupsOnOwnerAndThreadIdPreferringOwningSnapshotAndPreservingCrossHostSameId() {
        val sharedWarp = Warp("warp-1", "Shipping", color = 2)
        val vmOnlyWarp = Warp("warp-vm", "VM Builds", color = 4)
        val mac =
            HostState(
                id = macId,
                name = "Studio Mac",
                online = true,
                lastSeen = 100L,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(
                                thread("t-mac", "Mac task", position = 0, warp = "warp-1"),
                                thread(
                                    "same-id",
                                    "Shared ID on Mac",
                                    position = 2,
                                    warp = "warp-1",
                                ),
                                thread(
                                    "child-mac",
                                    "Child of Mac shared",
                                    position = 3,
                                    warp = "warp-1",
                                    parent = "same-id",
                                ),
                            ),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = listOf(sharedWarp),
                        capabilities = Capabilities(sidebarOrder = true, warpEdits = true),
                        sidebarThreads =
                            listOf(
                                SidebarThread(
                                    id = "t-mac",
                                    host = macId,
                                    title = "Mac task",
                                    placement = Placement.Active,
                                    position = 0,
                                    warp = "warp-1",
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                ),
                                // Stale replica of VM thread + retired thread replica.
                                SidebarThread(
                                    id = "t-vm",
                                    host = vmId,
                                    title = "Stale VM title",
                                    placement = Placement.Active,
                                    position = 1,
                                    warp = "warp-1",
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                ),
                                SidebarThread(
                                    id = "t-retired",
                                    host = vmId,
                                    title = "Ghost retired",
                                    placement = Placement.Active,
                                    position = 4,
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                ),
                                SidebarThread(
                                    id = "same-id",
                                    host = macId,
                                    title = "Shared ID on Mac",
                                    placement = Placement.Active,
                                    position = 2,
                                    warp = "warp-1",
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                ),
                                SidebarThread(
                                    id = "child-mac",
                                    host = macId,
                                    title = "Child of Mac shared",
                                    placement = Placement.Active,
                                    position = 3,
                                    warp = "warp-1",
                                    parent = "same-id",
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                ),
                            ),
                    ),
                warps = listOf(sharedWarp),
                syncGeneration = 1,
            )
        val vm =
            HostState(
                id = vmId,
                name = "Build VM",
                online = true,
                lastSeen = 200L,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(
                                thread(
                                    "t-vm",
                                    "Live VM title",
                                    position = 0,
                                    status = ThreadStatus.Running,
                                    unread = true,
                                    warp = "warp-1",
                                    lastUsedAt = "2026-12-12T10:00:00Z",
                                ),
                                // Same bare threadId as Mac, owned by VM!
                                thread("same-id", "Shared ID on VM", position = 1, warp = "warp-1"),
                                thread(
                                    "t-vm-only",
                                    "VM private warp task",
                                    position = 2,
                                    warp = "warp-vm",
                                ),
                            ),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = mapOf("t-vm" to 1),
                        warps = listOf(sharedWarp, vmOnlyWarp),
                        capabilities = Capabilities(sidebarOrder = true, warpEdits = true),
                        retiredTitles = mapOf("t-retired" to "Ghost retired"),
                    ),
                warps = listOf(sharedWarp, vmOnlyWarp),
                syncGeneration = 1,
            )

        val sections =
            ThreadGrouping.byWarp(
                hosts = listOf(vm, mac),
                orderingHost = ThreadGrouping.ALL_HOSTS,
                placement = Placement.Active,
                preferredOrderingHost = macId,
            )

        // Merged warp "Shipping" appears once (Mac's order first), followed by VM-only "VM Builds".
        assertEquals(listOf("Shipping", "VM Builds"), sections.map { it.title })
        assertEquals(macId, sections[0].hostId)
        assertEquals(vmId, sections[1].hostId)

        val shippingRows = sections[0].rows
        // t-vm deduplicated once with VM's live snapshot; both (macId, same-id) and (vmId, same-id)
        // kept; t-retired hidden.
        assertEquals(
            listOf(
                ThreadKey(macId, "t-mac"),
                ThreadKey(vmId, "t-vm"),
                ThreadKey(macId, "same-id"),
                ThreadKey(macId, "child-mac"),
                ThreadKey(vmId, "same-id"),
            ),
            shippingRows.map { it.key },
        )
        val liveVmRow = shippingRows.first { it.key == ThreadKey(vmId, "t-vm") }
        assertEquals("Live VM title", liveVmRow.thread.title)
        assertEquals(ThreadStatus.Running, liveVmRow.thread.status)
        assertTrue(liveVmRow.thread.unread)
        assertEquals("2026-12-12T10:00:00Z", liveVmRow.thread.lastUsedAt)
        assertEquals(Attention.Waiting, liveVmRow.attention)
        assertEquals("Build VM", liveVmRow.hostName)
        assertFalse(sections.flatMap { it.rows }.any { it.thread.id == "t-retired" })

        // ThreadTriage.fold nests child-mac under Mac's same-id (depth 1), leaving VM's same-id at
        // depth 0.
        val fold = ThreadTriage.fold(shippingRows, expanded = true, now = java.time.Instant.now())
        val depths = fold.members.associate { it.row.key to it.depth }
        assertEquals(0, depths[ThreadKey(macId, "same-id")])
        assertEquals(1, depths[ThreadKey(macId, "child-mac")])
        assertEquals(0, depths[ThreadKey(vmId, "same-id")])

        // Filtering to a single host shows only that host's sidebar.
        val vmOnly =
            ThreadGrouping.byWarp(
                listOf(vm, mac),
                orderingHost = vmId,
                placement = Placement.Active,
            )
        assertEquals(
            listOf(
                ThreadKey(vmId, "t-vm"),
                ThreadKey(vmId, "same-id"),
                ThreadKey(vmId, "t-vm-only"),
            ),
            vmOnly.flatMap { it.rows }.map { it.key },
        )
    }

    @Test
    fun hostBadgesUseSanitizedDisplayNamesAndNeverExposeRawUuids() {
        val hub =
            HostState(
                id = macId,
                name = "Studio Mac",
                online = true,
                lastSeen = 100L,
                snapshot =
                    Snapshot(
                        threads = emptyList(),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        sidebarThreads =
                            listOf(
                                SidebarThread(
                                    id = "t-paired",
                                    host = vmId,
                                    title = "Offline paired VM",
                                    placement = Placement.Active,
                                    position = 0,
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                    hostName = null,
                                ),
                                SidebarThread(
                                    id = "t-named",
                                    host = "unpaired-1",
                                    title = "Named peer",
                                    placement = Placement.Active,
                                    position = 1,
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                    hostName = "  Lab\u202E Box\n",
                                ),
                                SidebarThread(
                                    id = "t-uuid",
                                    host = remoteId,
                                    title = "UUID peer",
                                    placement = Placement.Active,
                                    position = 2,
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                    hostName = remoteId,
                                ),
                            ),
                    ),
                syncGeneration = 1,
            )

        val rows =
            ThreadGrouping.byWarp(
                    hosts = listOf(hub),
                    orderingHost = ThreadGrouping.ALL_HOSTS,
                    placement = Placement.Active,
                    pairedHostNames = mapOf(vmId to "Build VM"),
                )
                .flatMap { it.rows }

        assertEquals("Build VM", rows.first { it.thread.id == "t-paired" }.hostName)
        assertEquals("Lab Box", rows.first { it.thread.id == "t-named" }.hostName)
        assertEquals("", rows.first { it.thread.id == "t-uuid" }.hostName)
    }

    @Test
    fun multiHostStopAllAndResumeAggregateCountsPartialFailuresAndTotalFailure() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val called = mutableListOf<Pair<String, String>>()
        val transport =
            object : RelayTransport {
                override val url = "wss://fixture.invalid/client"
                override val updates = Channel<RelayUpdate>(Channel.UNLIMITED)
                override val hostConnections =
                    MutableStateFlow<Map<String, ConnectionState>>(emptyMap())
                override val openUpdate: RelayUpdate.State? = null

                override suspend fun start() {}

                override suspend fun close() {}

                override suspend fun networkSwitched(): Boolean = false

                override suspend fun reconnectNow(fresh: Boolean): Boolean = false

                override suspend fun call(
                    host: String,
                    name: String,
                    args: JsonElement,
                ): JsonElement {
                    val action =
                        args.jsonObject["action"]
                            ?.jsonObject
                            ?.get("action")
                            ?.jsonPrimitive
                            ?.content
                            .orEmpty()
                    called += host to action
                    if (host == vmId) error("timed out")
                    return when (action) {
                        "stop_all" ->
                            buildJsonObject {
                                put("stopped", 2)
                                put("paused", 1)
                                putJsonArray("failures") {}
                            }
                        "resume_all" ->
                            buildJsonObject {
                                put("resumed", 3)
                                putJsonArray("failures") {}
                            }
                        else -> buildJsonObject {}
                    }
                }
            }
        val store = ThreadStore(transport, backgroundScope, dispatcher)
        val macHost =
            HostState(
                macId,
                "Studio Mac",
                online = true,
                lastSeen = 1L,
                snapshot =
                    Snapshot(
                        listOf(thread("r1", "Running", status = ThreadStatus.Running)),
                        emptyList(),
                        listOf(QueuedMessage("q1", "r1", "next", "queued")),
                        emptyMap(),
                    ),
            )
        val vmHost =
            HostState(
                vmId,
                "Build VM",
                online = true,
                lastSeen = 1L,
                snapshot =
                    Snapshot(
                        listOf(thread("r2", "Running 2", status = ThreadStatus.Running)),
                        emptyList(),
                        emptyList(),
                        emptyMap(),
                    ),
            )

        assertEquals(
            "Every running turn on all 2 computers stops, and their persistent threads stop ticking. 2 turns are running now. 1 queued message stays queued. Resume stopped threads brings them back.",
            StopAllReport.confirmation(listOf(macHost, vmHost)),
        )

        val (stopOk, stopRes) = store.stopAll(listOf(macHost, vmHost))
        advanceUntilIdle()
        assertEquals(1, stopOk)
        assertEquals(
            StoppedAll(stopped = 2, paused = 1, failures = listOf("Build VM: timed out")),
            stopRes,
        )
        assertEquals(
            "Stopped 3 threads. Resume stopped threads brings them back. 1 computer error: Build VM: timed out.",
            StopAllReport.stoppedAll(stopOk, stopRes),
        )

        val (resumeOk, resumeRes) = store.resumeAll(listOf(macHost, vmHost))
        assertEquals(1, resumeOk)
        assertEquals(
            "Resumed 3 threads. 1 computer error: Build VM: timed out.",
            StopAllReport.resumedAll(resumeOk, resumeRes),
        )

        // Total failure never falsely claims "Stopped 0 threads" or "Nothing was stopped".
        val (failStopOk, failStopRes) = store.stopAll(listOf(vmHost))
        assertEquals(0, failStopOk)
        assertEquals(
            "Could not stop threads: Build VM: timed out.",
            StopAllReport.stoppedAll(failStopOk, failStopRes),
        )
        assertTrue("multi-host fan-out must not pollute store.error", store.error.value == null)
        val (failResumeOk, failResumeRes) = store.resumeAll(listOf(vmHost))
        assertEquals(0, failResumeOk)
        assertEquals(
            "Could not resume threads: Build VM: timed out.",
            StopAllReport.resumedAll(failResumeOk, failResumeRes),
        )
        assertTrue(called.contains(macId to "stop_all") && called.contains(vmId to "stop_all"))

        // Linked hub + spoke: picker label names linked host, counts sum both, and "All computers"
        // calls each host sequentially in deterministic ID order.
        val linkedMac =
            macHost.copy(
                snapshot =
                    macHost.snapshot!!.copy(
                        sidebarThreads =
                            listOf(
                                SidebarThread(
                                    id = "r1",
                                    host = macId,
                                    title = "Running",
                                    placement = Placement.Active,
                                    position = 0,
                                    status = ThreadStatus.Running,
                                    unread = false,
                                ),
                                SidebarThread(
                                    id = "r2",
                                    host = vmId,
                                    title = "Running 2",
                                    placement = Placement.Active,
                                    position = 1,
                                    status = ThreadStatus.Running,
                                    unread = false,
                                    hostName = "Build VM",
                                ),
                            )
                    )
            )
        val allHosts = listOf(linkedMac, vmHost)
        assertEquals("Studio Mac (+ Build VM)", StopAllReport.pickerLabel(linkedMac, allHosts))
        assertEquals("Build VM", StopAllReport.pickerLabel(vmHost, allHosts))
        assertEquals(2 to 1, StopAllReport.counts(listOf(linkedMac), allHosts))
        called.clear()
        val (linkedOk, linkedStop) = store.stopAll(listOf(vmHost, linkedMac))
        assertEquals(1, linkedOk)
        // Sequential deterministic order by host ID (macId < vmId), reaching every host directly.
        assertEquals(listOf(macId to "stop_all", vmId to "stop_all"), called)
        assertEquals(2, linkedStop.stopped)

        // Structural UUID classification (zero English-word matching, zero cross-route
        // suppression):
        // known host IDs (live, paired, or linked) -> host-unreachable; unknown UUID -> "A thread".
        val threadUuid = "11111111-2222-4333-8444-555555555555"
        val unnamedLinkedPeerUuid = "99999999-8888-4777-8666-555555555555"
        val hubWithUnnamedPeer =
            linkedMac.copy(
                snapshot =
                    linkedMac.snapshot!!.copy(
                        sidebarThreads =
                            linkedMac.snapshot!!.sidebarThreads.orEmpty() +
                                SidebarThread(
                                    id = "r3",
                                    host = unnamedLinkedPeerUuid,
                                    title = "Remote",
                                    placement = Placement.Active,
                                    position = 2,
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                )
                    )
            )
        val sanitized =
            StopAllReport.stopped(
                StoppedAll(
                    stopped = 1,
                    paused = 0,
                    failures =
                        listOf(
                            "$vmId: transport dropped",
                            "$unnamedLinkedPeerUuid: transport dropped",
                            "$threadUuid: kill timed out",
                        ),
                ),
                hosts = listOf(hubWithUnnamedPeer, vmHost),
            )
        assertEquals(
            "Stopped 1 thread. Resume stopped threads brings them back. 2 computer errors: Build VM: transport dropped; Another computer: transport dropped. 1 thread error: A thread: kill timed out.",
            sanitized,
        )
        assertFalse(
            sanitized.contains(vmId) ||
                sanitized.contains(threadUuid) ||
                sanitized.contains(unnamedLinkedPeerUuid)
        )
    }

    @Test
    fun sameNamedHostsNeverSuppressEachOthersFailures() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val laptop1Id = "10000000-0000-4000-8000-000000000001"
        val laptop2Id = "20000000-0000-4000-8000-000000000002"
        val transport =
            object : RelayTransport {
                override val url = "wss://fixture.invalid/client"
                override val updates = Channel<RelayUpdate>(Channel.UNLIMITED)
                override val hostConnections =
                    MutableStateFlow<Map<String, ConnectionState>>(emptyMap())
                override val openUpdate: RelayUpdate.State? = null

                override suspend fun start() {}

                override suspend fun close() {}

                override suspend fun networkSwitched(): Boolean = false

                override suspend fun reconnectNow(fresh: Boolean): Boolean = false

                override suspend fun call(
                    host: String,
                    name: String,
                    args: JsonElement,
                ): JsonElement {
                    if (host == laptop2Id) error("timed out")
                    return buildJsonObject {
                        put("stopped", 1)
                        put("paused", 0)
                        putJsonArray("failures") {
                            add(
                                kotlinx.serialization.json.JsonPrimitive(
                                    "Work Laptop: peer offline"
                                )
                            )
                        }
                    }
                }
            }
        val store = ThreadStore(transport, backgroundScope, dispatcher)
        val laptop1 = HostState(laptop1Id, "Work Laptop", online = true, lastSeen = 1L)
        val laptop2 = HostState(laptop2Id, "Work Laptop", online = true, lastSeen = 1L)

        val (ok, result) = store.stopAll(listOf(laptop1, laptop2))
        advanceUntilIdle()
        assertEquals(1, ok)
        assertEquals(1, result.stopped)
        // Both routes' failures mentioning "Work Laptop" are preserved honestly without
        // suppression.
        assertEquals(listOf("Work Laptop: peer offline", "Work Laptop: timed out"), result.failures)
        assertEquals(
            "Stopped 1 thread. Resume stopped threads brings them back. 2 computer errors: Work Laptop: peer offline; Work Laptop: timed out.",
            StopAllReport.stoppedAll(ok, result, hosts = listOf(laptop1, laptop2)),
        )
    }

    @Test
    fun zeroCountStopAllAndResumeDistinguishCleanEmptyFromUnconfirmedErrors() {
        val threadUuid = "11111111-2222-4333-8444-555555555555"

        val stopZeroWithHostError =
            StopAllReport.stopped(
                StoppedAll(stopped = 0, paused = 0, failures = listOf("Build VM: vm busy"))
            )
        assertEquals(
            "Couldn't confirm Stop all. 1 computer error: Build VM: vm busy.",
            stopZeroWithHostError,
        )
        assertFalse(stopZeroWithHostError.contains("Nothing is running"))
        assertFalse(stopZeroWithHostError.contains("Stopped 0 threads"))
        assertFalse(stopZeroWithHostError.contains("not reached"))

        assertEquals(
            "Couldn't confirm Stop all. 1 computer error: Build VM: timed out.",
            StopAllReport.stoppedAll(
                succeeded = 1,
                result =
                    StoppedAll(stopped = 0, paused = 0, failures = listOf("Build VM: timed out")),
            ),
        )
        assertEquals(
            "Couldn't confirm Stop all. 1 thread error: A thread: kill timed out.",
            StopAllReport.stopped(
                StoppedAll(
                    stopped = 0,
                    paused = 0,
                    failures = listOf("$threadUuid: kill timed out"),
                )
            ),
        )
        assertEquals(
            "Nothing is running.",
            StopAllReport.stopped(StoppedAll(stopped = 0, paused = 0, failures = emptyList())),
        )

        val resumeZeroWithHostError =
            StopAllReport.resumed(ResumedAll(resumed = 0, failures = listOf("Build VM: vm busy")))
        assertEquals(
            "Couldn't confirm Resume. 1 computer error: Build VM: vm busy.",
            resumeZeroWithHostError,
        )
        assertFalse(resumeZeroWithHostError.contains("Nothing was stopped by Stop all."))
        assertFalse(resumeZeroWithHostError.contains("not reached"))

        assertEquals(
            "Couldn't confirm Resume. 1 computer error: Build VM: timed out.",
            StopAllReport.resumedAll(
                succeeded = 1,
                result = ResumedAll(resumed = 0, failures = listOf("Build VM: timed out")),
            ),
        )
        assertEquals(
            "Nothing was stopped by Stop all.",
            StopAllReport.resumed(ResumedAll(resumed = 0, failures = emptyList())),
        )
    }

    @Test
    fun looseChildOfWarpedParentDoesNotDragFollowingLooseRootsIntoWarp() {
        val warp = Warp("w1", "Release", color = 1)
        val hub =
            HostState(
                id = macId,
                name = "Studio Mac",
                online = true,
                lastSeen = 100L,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(
                                thread("parent-w", "Warped parent", position = 0, warp = "w1"),
                                thread(
                                    "child-loose",
                                    "Loose child of warped",
                                    position = 1,
                                    warp = null,
                                    parent = "parent-w",
                                ),
                                thread(
                                    "unrelated-loose",
                                    "Unrelated loose root",
                                    position = 2,
                                    warp = null,
                                    parent = null,
                                ),
                            ),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = listOf(warp),
                    ),
                warps = listOf(warp),
                syncGeneration = 1,
            )

        for (ordering in listOf(ThreadGrouping.ALL_HOSTS, macId)) {
            val sections =
                ThreadGrouping.byWarp(
                    listOf(hub),
                    orderingHost = ordering,
                    placement = Placement.Active,
                )
            assertEquals(listOf("Release", "Threads"), sections.map { it.title })
            assertEquals(listOf("parent-w", "child-loose"), sections[0].rows.map { it.thread.id })
            assertEquals(listOf("unrelated-loose"), sections[1].rows.map { it.thread.id })
        }

        // Child arriving before its warped parent also stays grouped under the parent's warp
        // identically in both unified and single-computer filtered views.
        val childFirstHub =
            hub.copy(
                snapshot =
                    hub.snapshot!!.copy(
                        threads =
                            listOf(
                                thread(
                                    "child-loose",
                                    "Loose child of warped",
                                    position = 0,
                                    warp = null,
                                    parent = "parent-w",
                                ),
                                thread("parent-w", "Warped parent", position = 1, warp = "w1"),
                                thread(
                                    "unrelated-loose",
                                    "Unrelated loose root",
                                    position = 2,
                                    warp = null,
                                    parent = null,
                                ),
                            )
                    )
            )
        for (ordering in listOf(ThreadGrouping.ALL_HOSTS, macId)) {
            val sections =
                ThreadGrouping.byWarp(
                    listOf(childFirstHub),
                    orderingHost = ordering,
                    placement = Placement.Active,
                )
            assertEquals(listOf("Release", "Threads"), sections.map { it.title })
            assertEquals(listOf("parent-w", "child-loose"), sections[0].rows.map { it.thread.id })
            assertEquals(listOf("unrelated-loose"), sections[1].rows.map { it.thread.id })
        }
    }

    @Test
    fun sameBareThreadIdFromTwoHostsInsideSingleHubSidebarThreadsBothSurvive() {
        val hub =
            HostState(
                id = macId,
                name = "Studio Mac",
                online = true,
                lastSeen = 100L,
                snapshot =
                    Snapshot(
                        threads = emptyList(),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        sidebarThreads =
                            listOf(
                                SidebarThread(
                                    id = "same-id",
                                    host = macId,
                                    title = "Hub copy",
                                    placement = Placement.Active,
                                    position = 0,
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                ),
                                SidebarThread(
                                    id = "same-id",
                                    host = vmId,
                                    title = "VM copy",
                                    placement = Placement.Active,
                                    position = 1,
                                    status = ThreadStatus.Running,
                                    unread = true,
                                    hostName = "Build VM",
                                ),
                                SidebarThread(
                                    id = "vm-child",
                                    host = vmId,
                                    title = "Child on VM",
                                    placement = Placement.Active,
                                    position = 2,
                                    parent = "same-id",
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                    hostName = "Build VM",
                                ),
                            ),
                    ),
                syncGeneration = 1,
            )

        val rows =
            ThreadGrouping.byWarp(
                    listOf(hub),
                    orderingHost = ThreadGrouping.ALL_HOSTS,
                    placement = Placement.Active,
                )
                .flatMap { it.rows }
        assertEquals(
            listOf(
                ThreadKey(macId, "same-id"),
                ThreadKey(vmId, "same-id"),
                ThreadKey(vmId, "vm-child"),
            ),
            rows.map { it.key },
        )
        assertEquals("Studio Mac", rows[0].hostName)
        assertEquals("Build VM", rows[1].hostName)
        val fold = ThreadTriage.fold(rows, expanded = true, now = java.time.Instant.now())
        val depths = fold.members.associate { it.row.key to it.depth }
        assertEquals(0, depths[ThreadKey(macId, "same-id")])
        assertEquals(0, depths[ThreadKey(vmId, "same-id")])
        assertEquals(1, depths[ThreadKey(vmId, "vm-child")])
    }

    @Test
    fun crossHostDelegatedFamiliesNestOrderAndFoldWhileAmbiguousIdsNeverCrossWire() {
        val warp = Warp("w1", "Release", color = 1)
        val mac =
            HostState(
                id = macId,
                name = "Studio Mac",
                online = true,
                lastSeen = 100L,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(
                                thread(
                                    "p-mac",
                                    "Quiet Mac parent",
                                    position = 0,
                                    status = ThreadStatus.Idle,
                                    warp = "w1",
                                ),
                                // Hub child whose parent lives on the remote VM (arrives before
                                // VM).
                                thread(
                                    "c-mac",
                                    "Mac child of VM",
                                    position = 1,
                                    status = ThreadStatus.Idle,
                                    warp = null,
                                    parent = "p-vm",
                                ),
                                thread("dup", "Mac dup", position = 2, warp = "w1"),
                                thread(
                                    "dup-mac-child",
                                    "Mac dup child",
                                    position = 3,
                                    warp = "w1",
                                    parent = "dup",
                                ),
                            ),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = listOf(warp),
                    ),
                warps = listOf(warp),
                syncGeneration = 1,
            )
        val vm =
            HostState(
                id = vmId,
                name = "Build VM",
                online = true,
                lastSeen = 200L,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(
                                // Remote child waiting on the user under Mac's quiet warped parent.
                                thread(
                                    "c-vm",
                                    "VM child waiting",
                                    position = 0,
                                    status = ThreadStatus.Waiting,
                                    warp = null,
                                    parent = "p-mac",
                                ),
                                // Remote loose parent whose child lives on Mac.
                                thread("p-vm", "VM loose parent", position = 1, warp = null),
                                thread("dup", "VM dup", position = 2, warp = "w1"),
                            ),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = listOf(warp),
                    ),
                warps = listOf(warp),
                syncGeneration = 1,
            )
        val remote =
            HostState(
                id = remoteId,
                name = "Remote Box",
                online = true,
                lastSeen = 300L,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(
                                // Ambiguous parent "dup" exists on both Mac and VM: must never
                                // cross-wire.
                                thread(
                                    "dup-orphan",
                                    "Orphan referencing dup",
                                    position = 0,
                                    warp = "w1",
                                    parent = "dup",
                                )
                            ),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = listOf(warp),
                    ),
                warps = listOf(warp),
                syncGeneration = 1,
            )

        val sections =
            ThreadGrouping.byWarp(
                hosts = listOf(vm, remote, mac),
                orderingHost = ThreadGrouping.ALL_HOSTS,
                placement = Placement.Active,
                preferredOrderingHost = macId,
            )
        assertEquals(listOf("Release", "Threads"), sections.map { it.title })

        // Release section keeps [p-mac, c-vm] together, [dup, dup-mac-child] on Mac, VM's dup
        // separate, and remote's dup-orphan un-wired at root depth.
        val releaseRows = sections[0].rows
        assertEquals(
            listOf(
                ThreadKey(macId, "p-mac"),
                ThreadKey(vmId, "c-vm"),
                ThreadKey(macId, "dup"),
                ThreadKey(macId, "dup-mac-child"),
                ThreadKey(vmId, "dup"),
                ThreadKey(remoteId, "dup-orphan"),
            ),
            releaseRows.map { it.key },
        )
        val releaseFold = ThreadTriage.fold(releaseRows, expanded = true, now = Instant.now())
        val releaseDepths = releaseFold.members.associate { it.row.key to it.depth }
        assertEquals(0, releaseDepths[ThreadKey(macId, "p-mac")])
        assertEquals(1, releaseDepths[ThreadKey(vmId, "c-vm")])
        assertEquals(0, releaseDepths[ThreadKey(macId, "dup")])
        assertEquals(1, releaseDepths[ThreadKey(macId, "dup-mac-child")])
        assertEquals(0, releaseDepths[ThreadKey(vmId, "dup")])
        assertEquals(0, releaseDepths[ThreadKey(remoteId, "dup-orphan")])

        // Needs You fold preserves the quiet cross-host parent alongside its waiting remote child.
        val needsFold =
            ThreadTriage.fold(releaseRows, expanded = false, now = Instant.now(), needsOnly = true)
        assertEquals(
            listOf(ThreadKey(macId, "p-mac") to 0, ThreadKey(vmId, "c-vm") to 1),
            needsFold.members.map { it.row.key to it.depth },
        )

        // Loose section orders remote parent [p-vm] ahead of hub child [c-mac] at depth 1.
        val looseRows = sections[1].rows
        assertEquals(
            listOf(ThreadKey(vmId, "p-vm"), ThreadKey(macId, "c-mac")),
            looseRows.map { it.key },
        )
        val looseFold = ThreadTriage.fold(looseRows, expanded = true, now = Instant.now())
        assertEquals(
            listOf(ThreadKey(vmId, "p-vm") to 0, ThreadKey(macId, "c-mac") to 1),
            looseFold.members.map { it.row.key to it.depth },
        )
    }

    @Test
    fun authoritativeOwnerClearingWarpAndParentOverridesStaleHubReplica() {
        val warp = Warp("w1", "Release", color = 1)
        val mac =
            HostState(
                id = macId,
                name = "Studio Mac",
                online = true,
                lastSeen = 100L,
                snapshot =
                    Snapshot(
                        threads = listOf(thread("p-mac", "Mac parent", position = 0, warp = "w1")),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = listOf(warp),
                        sidebarThreads =
                            listOf(
                                SidebarThread(
                                    id = "p-mac",
                                    host = macId,
                                    title = "Mac parent",
                                    placement = Placement.Active,
                                    position = 0,
                                    warp = "w1",
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                ),
                                // Stale hub replica still carries warp="w1" and parent="p-mac".
                                SidebarThread(
                                    id = "t-vm",
                                    host = vmId,
                                    title = "Stale VM replica",
                                    placement = Placement.Active,
                                    position = 1,
                                    warp = "w1",
                                    parent = "p-mac",
                                    status = ThreadStatus.Idle,
                                    unread = false,
                                ),
                            ),
                    ),
                warps = listOf(warp),
                syncGeneration = 1,
            )
        val vm =
            HostState(
                id = vmId,
                name = "Build VM",
                online = true,
                lastSeen = 200L,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(
                                // Owner cleared both warp and parent to null.
                                thread(
                                    "t-vm",
                                    "Detached VM thread",
                                    position = 0,
                                    warp = null,
                                    parent = null,
                                )
                            ),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = listOf(warp),
                    ),
                warps = listOf(warp),
                syncGeneration = 1,
            )

        val sections =
            ThreadGrouping.byWarp(
                hosts = listOf(vm, mac),
                orderingHost = ThreadGrouping.ALL_HOSTS,
                placement = Placement.Active,
                preferredOrderingHost = macId,
            )
        assertEquals(listOf("Release", "Threads"), sections.map { it.title })
        assertEquals(listOf("p-mac"), sections[0].rows.map { it.thread.id })
        val detached = sections[1].rows.single()
        assertEquals(ThreadKey(vmId, "t-vm"), detached.key)
        assertEquals("Detached VM thread", detached.thread.title)
        assertNull(detached.thread.warp)
        assertNull(detached.thread.parent)
        assertNull(detached.warpName)
    }

    @Test
    fun stalledStopAllRouteTimesOutPromptlyAndStillStopsHealthySecondHost() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        val called = mutableListOf<Pair<String, String>>()
        val transport =
            object : RelayTransport {
                override val url = "wss://fixture.invalid/client"
                override val updates = Channel<RelayUpdate>(Channel.UNLIMITED)
                override val hostConnections =
                    MutableStateFlow<Map<String, ConnectionState>>(emptyMap())
                override val openUpdate: RelayUpdate.State? = null

                override suspend fun start() {}

                override suspend fun close() {}

                override suspend fun networkSwitched(): Boolean = false

                override suspend fun reconnectNow(fresh: Boolean): Boolean = false

                override suspend fun call(
                    host: String,
                    name: String,
                    args: JsonElement,
                ): JsonElement {
                    val action =
                        args.jsonObject["action"]
                            ?.jsonObject
                            ?.get("action")
                            ?.jsonPrimitive
                            ?.content
                            .orEmpty()
                    called += host to action
                    if (host == macId) awaitCancellation()
                    return when (action) {
                        "stop_all" ->
                            buildJsonObject {
                                put("stopped", 2)
                                put("paused", 0)
                                putJsonArray("failures") {}
                            }
                        "resume_all" ->
                            buildJsonObject {
                                put("resumed", 3)
                                putJsonArray("failures") {}
                            }
                        else -> buildJsonObject {}
                    }
                }
            }
        val store = ThreadStore(transport, backgroundScope, dispatcher)
        val macHost = HostState(macId, "Studio Mac", online = true, lastSeen = 1L)
        val vmHost = HostState(vmId, "Build VM", online = true, lastSeen = 1L)

        val (stopOk, stopRes) = store.stopAll(listOf(macHost, vmHost), perHostTimeoutMs = 50L)
        assertEquals(1, stopOk)
        assertEquals(
            StoppedAll(stopped = 2, paused = 0, failures = listOf("Studio Mac: timed out")),
            stopRes,
        )
        assertEquals(
            "Stopped 2 threads. Resume stopped threads brings them back. 1 computer error: Studio Mac: timed out.",
            StopAllReport.stoppedAll(stopOk, stopRes),
        )
        assertEquals(listOf(macId to "stop_all", vmId to "stop_all"), called)

        called.clear()
        val (resumeOk, resumeRes) = store.resumeAll(listOf(macHost, vmHost), perHostTimeoutMs = 50L)
        assertEquals(1, resumeOk)
        assertEquals(ResumedAll(resumed = 3, failures = listOf("Studio Mac: timed out")), resumeRes)
        assertEquals(listOf(macId to "resume_all", vmId to "resume_all"), called)

        // Single-host stopAll / resumeAll throws StoreError.TimedOut with clean reason text.
        val stopTimeout =
            runCatching { store.stopAll(macId, perHostTimeoutMs = 50L) }.exceptionOrNull()
        assertTrue(stopTimeout is StoreError.TimedOut)
        assertEquals("timed out", ThreadStore.hostFailureReason(stopTimeout!!))
        val resumeTimeout =
            runCatching { store.resumeAll(macId, perHostTimeoutMs = 50L) }.exceptionOrNull()
        assertTrue(resumeTimeout is StoreError.TimedOut)
        assertEquals("timed out", ThreadStore.hostFailureReason(resumeTimeout!!))

        // Outer coroutine cancellation still cancels immediately rather than being swallowed.
        called.clear()
        var completedNormally = false
        val outer = launch {
            store.stopAll(listOf(macHost, vmHost), perHostTimeoutMs = 60_000L)
            completedNormally = true
        }
        advanceTimeBy(10L)
        outer.cancelAndJoin()
        assertFalse(completedNormally)
        assertEquals(listOf(macId to "stop_all"), called)
    }

    @Test
    fun ambiguousParentAcrossDifferentWarpsAndPlacementsNeverAttachesInGroupingFamilyOrderOrFold() {
        val warpA = Warp("w-a", "Warp A", color = 1)
        val warpB = Warp("w-b", "Warp B", color = 2)

        // Sub-case A: duplicate parent ID across two different warps (Warp A on Mac, Warp B on VM).
        val macA =
            HostState(
                id = macId,
                name = "Studio Mac",
                online = true,
                lastSeen = 100L,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(
                                thread("dup-parent", "Mac dup", position = 0, warp = "w-a"),
                                thread("a-other", "Mac other", position = 1, warp = "w-a"),
                                thread(
                                    "a-child",
                                    "Mac own child",
                                    position = 2,
                                    warp = "w-a",
                                    parent = "dup-parent",
                                ),
                            ),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = listOf(warpA),
                    ),
                warps = listOf(warpA),
                syncGeneration = 1,
            )
        val vmB =
            HostState(
                id = vmId,
                name = "Build VM",
                online = true,
                lastSeen = 200L,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(thread("dup-parent", "VM dup", position = 0, warp = "w-b")),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = listOf(warpB),
                    ),
                warps = listOf(warpB),
                syncGeneration = 1,
            )
        val remoteC =
            HostState(
                id = remoteId,
                name = "Remote Box",
                online = true,
                lastSeen = 300L,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(
                                thread(
                                    "c-child",
                                    "Remote child in Warp A",
                                    position = 0,
                                    status = ThreadStatus.Waiting,
                                    warp = "w-a",
                                    parent = "dup-parent",
                                ),
                                thread(
                                    "c-loose",
                                    "Remote loose child",
                                    position = 1,
                                    warp = null,
                                    parent = "dup-parent",
                                ),
                            ),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = listOf(warpA),
                    ),
                warps = listOf(warpA),
                syncGeneration = 1,
            )

        for (sections in
            listOf(
                ThreadGrouping.byWarp(
                    hosts = listOf(vmB, remoteC, macA),
                    orderingHost = ThreadGrouping.ALL_HOSTS,
                    placement = Placement.Active,
                    preferredOrderingHost = macId,
                ),
                ThreadTriage.sections(
                    hosts = listOf(vmB, remoteC, macA),
                    hostId = null,
                    placement = Placement.Active,
                    preferredOrderingHost = macId,
                ),
            )) {
            assertEquals(listOf("Warp A", "Warp B", "Threads"), sections.map { it.title })
            val warpARows = sections[0].rows
            // Same-host a-child attaches under Mac's dup-parent; ambiguous remote c-child does NOT
            // reorder ahead of a-other during familyOrder.
            assertEquals(
                listOf(
                    ThreadKey(macId, "dup-parent"),
                    ThreadKey(macId, "a-child"),
                    ThreadKey(macId, "a-other"),
                    ThreadKey(remoteId, "c-child"),
                ),
                warpARows.map { it.key },
            )
            assertEquals(listOf(ThreadKey(remoteId, "c-loose")), sections[2].rows.map { it.key })

            val fold = ThreadTriage.fold(warpARows, expanded = true, now = Instant.now())
            val depths = fold.members.associate { it.row.key to it.depth }
            assertEquals(0, depths[ThreadKey(macId, "dup-parent")])
            assertEquals(1, depths[ThreadKey(macId, "a-child")])
            assertEquals(0, depths[ThreadKey(macId, "a-other")])
            assertEquals(0, depths[ThreadKey(remoteId, "c-child")])

            // Needs You does NOT drag Host A's quiet dup-parent in alongside ambiguous c-child.
            val needs =
                ThreadTriage.fold(
                    warpARows,
                    expanded = false,
                    now = Instant.now(),
                    needsOnly = true,
                )
            assertEquals(
                listOf(ThreadKey(remoteId, "c-child") to 0),
                needs.members.map { it.row.key to it.depth },
            )
        }

        // Sub-case B: duplicate parent ID across different placements (Active on Mac, Backlog on
        // VM).
        val vmBacklog =
            HostState(
                id = vmId,
                name = "Build VM",
                online = true,
                lastSeen = 200L,
                snapshot =
                    Snapshot(
                        threads =
                            listOf(
                                thread(
                                    "dup-parent",
                                    "VM backlog dup",
                                    position = 0,
                                    warp = "w-a",
                                    placement = Placement.Backlog,
                                )
                            ),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        warps = listOf(warpA),
                    ),
                warps = listOf(warpA),
                syncGeneration = 1,
            )
        val placementSections =
            ThreadTriage.sections(
                hosts = listOf(vmBacklog, remoteC, macA),
                hostId = null,
                placement = Placement.Active,
                preferredOrderingHost = macId,
            )
        val activeWarpARows = placementSections.first { it.warpId == "w-a" }.rows
        assertEquals(
            listOf(
                ThreadKey(macId, "dup-parent"),
                ThreadKey(macId, "a-child"),
                ThreadKey(macId, "a-other"),
                ThreadKey(remoteId, "c-child"),
            ),
            activeWarpARows.map { it.key },
        )
        val activeFold = ThreadTriage.fold(activeWarpARows, expanded = true, now = Instant.now())
        assertEquals(
            0,
            activeFold.members.first { it.row.key == ThreadKey(remoteId, "c-child") }.depth,
        )
        val activeNeeds =
            ThreadTriage.fold(
                activeWarpARows,
                expanded = false,
                now = Instant.now(),
                needsOnly = true,
            )
        assertEquals(
            listOf(ThreadKey(remoteId, "c-child") to 0),
            activeNeeds.members.map { it.row.key to it.depth },
        )
    }

    @Test
    fun proxiedHostStopAllReportOmitsLinkedHostsFromLabelCountsAndConfirmation() {
        val pairedHub =
            HostState(
                id = macId,
                name = "Studio Mac",
                online = true,
                lastSeen = 100L,
                snapshot =
                    Snapshot(
                        threads = listOf(thread("r1", "Mac job", status = ThreadStatus.Running)),
                        items = emptyList(),
                        queued =
                            listOf(QueuedMessage("q1", "r1", "queued", "2026-12-12T10:00:00Z")),
                        alerts = emptyMap(),
                        sidebarThreads =
                            listOf(
                                SidebarThread(
                                    id = "r1",
                                    host = macId,
                                    title = "Mac job",
                                    placement = Placement.Active,
                                    position = 0,
                                    status = ThreadStatus.Running,
                                    unread = false,
                                ),
                                SidebarThread(
                                    id = "r2",
                                    host = vmId,
                                    title = "VM job",
                                    placement = Placement.Active,
                                    position = 1,
                                    status = ThreadStatus.Running,
                                    unread = false,
                                    hostName = "Build VM",
                                ),
                            ),
                    ),
                warps = emptyList(),
                syncGeneration = 1,
            )
        val proxiedVm =
            HostState(
                id = vmId,
                name = "Build VM",
                online = true,
                lastSeen = 100L,
                snapshot =
                    Snapshot(
                        threads = listOf(thread("r2", "VM job", status = ThreadStatus.Running)),
                        items = emptyList(),
                        queued = emptyList(),
                        alerts = emptyMap(),
                        sidebarThreads =
                            listOf(
                                SidebarThread(
                                    id = "r2",
                                    host = vmId,
                                    title = "VM job",
                                    placement = Placement.Active,
                                    position = 0,
                                    status = ThreadStatus.Running,
                                    unread = false,
                                ),
                                SidebarThread(
                                    id = "r1",
                                    host = macId,
                                    title = "Mac job",
                                    placement = Placement.Active,
                                    position = 1,
                                    status = ThreadStatus.Running,
                                    unread = false,
                                    hostName = "Studio Mac",
                                ),
                                SidebarThread(
                                    id = "r3",
                                    host = remoteId,
                                    title = "Remote job",
                                    placement = Placement.Active,
                                    position = 2,
                                    status = ThreadStatus.Running,
                                    unread = false,
                                    hostName = "Remote Box",
                                ),
                            ),
                    ),
                warps = emptyList(),
                syncGeneration = 1,
            )
        val pool = listOf(pairedHub, proxiedVm)
        val direct = setOf(macId)

        assertEquals(
            "Studio Mac (+ Build VM)",
            StopAllReport.pickerLabel(pairedHub, pool, directHostIds = direct),
        )
        assertEquals(2 to 1, StopAllReport.counts(listOf(pairedHub), pool, directHostIds = direct))
        assertTrue(
            StopAllReport.confirmation(listOf(pairedHub), pool, directHostIds = direct)
                .contains("Studio Mac (+ Build VM) and the hosts linked to it")
        )

        assertEquals("Build VM", StopAllReport.pickerLabel(proxiedVm, pool, directHostIds = direct))
        assertEquals(1 to 0, StopAllReport.counts(listOf(proxiedVm), pool, directHostIds = direct))
        val proxiedCopy =
            StopAllReport.confirmation(listOf(proxiedVm), pool, directHostIds = direct)
        assertEquals(
            "Every running turn on Build VM stops, and its persistent threads stop ticking. 1 turn is running on Build VM now. Resume stopped threads brings them back.",
            proxiedCopy,
        )
        assertFalse(proxiedCopy.contains("linked"))

        // Multi-host confirmation excludes third-hop peers linked only from the proxied peer.
        assertEquals(2 to 1, StopAllReport.counts(pool, pool, directHostIds = direct))
    }
}
