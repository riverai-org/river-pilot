package ai.river.pilot.kit

import java.time.Instant
import kotlinx.serialization.json.JsonNull
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

class ThreadTriageTest {
    private val fixture = Fixtures.snapshot()
    private fun host(id: String, snapshot: Snapshot) = HostState(id, id, true, 0, snapshot, snapshot.warps.orEmpty())

    @Test
    fun fleetAttentionFollowsOwnersAcrossMacsAndPlacements() {
        val delegated = thread("chief", status = ThreadStatus.Running).copy(delegate = true)
        val failed = thread("error", status = ThreadStatus.Failed)
        val replica = SidebarThread("remote", "other", "remote", Placement.Backlog, 0, status = ThreadStatus.Waiting, unread = false)
        val local = host("local", fixture.copy(threads = listOf(delegated, failed), items = emptyList(), sidebarThreads = listOf(replica), alerts = emptyMap()))
        val remote = host("other", fixture.copy(threads = listOf(replica.thread, thread("alert"), thread("retired", placement = Placement.Retired)),
            items = emptyList(), sidebarThreads = emptyList(), alerts = mapOf("alert" to 1, "retired" to 1)))
        val rows = ThreadTriage.needsYou(ThreadTriage.fleet(listOf(remote, local)))
        assertEquals(listOf(ThreadKey("other", "remote"), ThreadKey("other", "alert"), ThreadKey("local", "error")), rows.map { it.key })
        val hosts = listOf(local, remote)
        assertEquals(ThreadKey("local", "chief"), ThreadTriage.chief(ThreadTriage.fleet(hosts), "local")?.key)
        assertEquals(listOf(ThreadMark.Waiting, ThreadMark.Waiting, ThreadMark.Failed), rows.map { it.mark })
    }

    @Test
    fun pendingApprovalDoesNotReplaceAnActiveOrFailedTurn() {
        val running = thread("running", status = ThreadStatus.Running)
        val failed = thread("failed", status = ThreadStatus.Failed)
        val approval = fixture.items.first { it.isPendingRequest && it.kind == ItemKind.Approval }
        val rows = listOf(running, failed)
        val snapshot = fixture.copy(threads = rows, sidebarThreads = null, alerts = emptyMap(), items = rows.map { approval.copy(threadId = it.id) })
        val sidebar = ThreadTriage.sections(listOf(host("local", snapshot)), "local", Placement.Active).flatMap { it.rows }.associateBy { it.thread.id }
        assertEquals(ThreadMark.Running, sidebar.getValue(running.id).mark)
        assertEquals(ThreadMark.Failed, sidebar.getValue(failed.id).mark)
        assertEquals(Attention.Waiting, sidebar.getValue(running.id).attention)
    }

    @Test
    fun pinnedChiefShowsActivityFromThePreferredOwnerEvenOutsideItsActiveSidebar() {
        val searching = fixture.threads.first { it.status == ThreadStatus.Running }.copy(delegate = true, placement = Placement.Backlog)
        val approval = fixture.items.first { it.kind == ItemKind.Approval && it.isPendingRequest }
        val approving = fixture.threads.first { it.id == approval.threadId }.copy(delegate = true)
        val hosts = listOf(
            host("local", fixture.copy(threads = listOf(searching), sidebarThreads = emptyList())),
            host("remote", fixture.copy(threads = listOf(approving), sidebarThreads = emptyList())),
        )
        val fleet = ThreadTriage.fleet(hosts, includeBacklog = true)
        val local = requireNotNull(ThreadTriage.chief(fleet, "local"))
        val remote = requireNotNull(ThreadTriage.chief(fleet, "remote"))
        assertEquals(ThreadKey("local", searching.id), local.key)
        assertEquals("Searching the code", local.activity)
        assertEquals(ThreadKey("remote", approving.id), remote.key)
        assertEquals("Needs your approval", remote.activity)
    }

    @Test
    fun foldsOnlySettledFamiliesInMixedGroups() {
        val now = Instant.parse("2026-11-01T20:15:00Z")
        val quiet = (0..5).map { thread("quiet$it", position = it) }
        val recent = thread("recent", position = 6).copy(lastUsedAt = now.minusSeconds(60).toString())
        val root = thread("root", position = 7)
        val child = thread("child", position = 8, parent = "root", unread = true)
        val desktop = host("mac", fixture.copy(threads = quiet + listOf(recent, root, child), items = emptyList(), sidebarThreads = null, alerts = emptyMap()))
        val group = ThreadTriage.sections(listOf(desktop), "mac", Placement.Active).single()
        val folded = ThreadTriage.fold(group.rows, false, now)
        assertEquals(6, folded.quiet)
        assertEquals(listOf("recent", "root", "child"), folded.members.map { it.row.thread.id })
        assertEquals(group.rows, ThreadTriage.fold(group.rows, true, now).members.map { it.row })
        assertEquals(quiet.size, ThreadTriage.fold(group.rows.take(quiet.size), false, now).members.size)

        // Turning idle folding off shows every family and clears quiet so no fold control renders.
        val disabled = ThreadTriage.fold(group.rows, expanded = false, now = now, foldIdle = false)
        assertEquals(0, disabled.quiet)
        assertEquals(group.rows, disabled.members.map { it.row })
        val disabledExpanded = ThreadTriage.fold(group.rows, expanded = true, now = now, foldIdle = false)
        assertEquals(0, disabledExpanded.quiet)
        assertEquals(group.rows, disabledExpanded.members.map { it.row })

        // A waiting thread must not hide quiet siblings or change the computer's order.
        val waiting = thread("waiting", position = 9, status = ThreadStatus.Waiting)
        val mixed = host("mac", fixture.copy(threads = quiet + listOf(recent, root, child, waiting), items = emptyList(), sidebarThreads = null, alerts = emptyMap()))
        val mixedGroup = ThreadTriage.sections(listOf(mixed), "mac", Placement.Active).single()
        val all = ThreadTriage.fold(mixedGroup.rows, expanded = false, now = now, foldIdle = false)
        assertEquals(0, all.quiet)
        assertEquals(mixedGroup.rows, all.members.map { it.row })
    }

    @Test
    fun sidebarKeepsQuietRowsAndTheOwnersNestedFamilyInPlacementOrder() {
        val now = Instant.parse("2026-11-01T20:15:00Z")
        val ownerThreads = listOf(
            thread("error", status = ThreadStatus.Failed),
            thread("root", position = 1), thread("child", position = 2, parent = "root"),
            thread("leaf", position = 3, parent = "child").copy(lastUsedAt = now.toString()),
            thread("quiet", position = 4), thread("hidden", position = 5, status = ThreadStatus.Failed),
            thread("later", position = 6, placement = Placement.Backlog, status = ThreadStatus.Waiting),
        )
        val replicas = ownerThreads.filter { it.id != "hidden" }.map { thread ->
            SidebarThread(thread.id, "owner", thread.title, thread.placement, thread.position,
                warp = "project", parent = thread.parent, status = thread.status, unread = false)
        }
        val snapshot = fixture.copy(threads = emptyList(), sidebarThreads = replicas, items = emptyList(), alerts = emptyMap())
        val ordering = host("ordering", snapshot)
        val approval = fixture.items.first { it.isPendingRequest }.copy(threadId = "leaf", kind = ItemKind.Approval)
        val owner = host("owner", snapshot.copy(threads = ownerThreads, sidebarThreads = null, items = listOf(approval)))
        fun focused(placement: Placement): List<ThreadTriage.Member> {
            val project = ThreadTriage.sections(listOf(ordering, owner), "ordering", placement).single()
            return ThreadTriage.fold(project.rows, expanded = false, now = now).members
        }
        val active = focused(Placement.Active)
        assertEquals(listOf("error", "root", "child", "leaf", "quiet"), active.map { it.row.thread.id })
        assertEquals(listOf(0, 0, 1, 2, 0), active.map { it.depth })
        assertEquals(listOf("later"), focused(Placement.Backlog).map { it.row.thread.id })
        val leaf = active[3].row
        assertEquals(ThreadKey("owner", "leaf"), leaf.key)
        assertEquals("project", leaf.thread.warp)
        assertEquals(now.toString(), leaf.thread.lastUsedAt)
        assertEquals("Needs your approval", leaf.activity)
        assertNull(active[1].row.activity)
    }

    @Test
    fun sidebarActivityResolvesToolCallsAndRunningChildrenOnTheOwner() {
        val parent = thread("lead", status = ThreadStatus.Delegating)
        val child = thread("child", status = ThreadStatus.Running, parent = parent.id).copy(runningTools = listOf("call-17"))
        val named = thread("named", status = ThreadStatus.Running).copy(runningTools = listOf("write_file"))
        val unknown = thread("unknown", status = ThreadStatus.Running).copy(runningTools = listOf("custom_tool"))
        val retry = RetryState(attempt = 3, maxAttempts = 4, retryAt = "2026-12-23T06:00:10Z", reason = "HTTP 500")
        val retrying = thread("retrying", status = ThreadStatus.Running).copy(retry = retry)
        val outage = thread("outage", status = ThreadStatus.Running)
            .copy(retry = retry.copy(maxAttempts = 0, unreachableSince = "2026-12-23T05:48:00Z"))
        val tool = Item("call-17", threadId = child.id, kind = ItemKind.Tool, text = "", state = ItemState.Running,
            tool = ToolCall("read_file", JsonNull))
        val snapshot = fixture.copy(threads = listOf(parent, child, named, unknown, retrying, outage), sidebarThreads = null, items = listOf(tool), alerts = emptyMap())
        val labels = ThreadTriage.sections(listOf(host("mac", snapshot)), "mac", Placement.Active)
            .flatMap { it.rows }.associate { it.thread.id to it.activity }
        assertEquals("Waiting on 1 subthread", labels["lead"])
        assertEquals("Reading files", labels["child"])
        assertEquals("Editing a file", labels["named"])
        assertEquals("Using a tool", labels["unknown"])
        assertEquals("Retrying the model", labels["retrying"])
        assertEquals("Model service unavailable, retrying", labels["outage"])
    }

    @Test
    fun warpMovePreservesLooseRowsAfterTheLastWarp() {
        fun section(id: String, warp: Boolean): WarpSection {
            val row = ThreadRow("mac", "Mac", true, thread(id), Attention.Idle, null)
            return WarpSection(id, "mac", id.takeIf { warp }, Placement.Active, id, null, listOf(row))
        }
        val blocks = listOf(section("a", true), section("loose", false), section("b", true), section("tail", false))
        assertEquals("tail", ThreadTriage.moveBefore(blocks, "a", 1))
        assertEquals("a", ThreadTriage.moveBefore(blocks, "b", 0))
        assertNull(ThreadTriage.moveBefore(blocks.dropLast(1), "a", 1))
    }

    @Test
    fun dockUsesTheOldestRequestAndNeverResurrectsAResolvedItem() {
        val request = fixture.items.first { it.kind == ItemKind.Question }
        val newer = request.copy(id = "next", at = "2026-11-02T07:00:00Z")
        val older = request.copy(at = "2026-11-01T07:00:00Z")
        val shown = listOf(newer, older)
        assertEquals(listOf(older, newer), ThreadTriage.docked(older.threadId, listOf(newer), shown))
        assertEquals(listOf(newer), ThreadTriage.docked(older.threadId, listOf(older.copy(state = ItemState.Resolved)), shown))
        assertEquals(emptyList(), ThreadTriage.docked(older.threadId, listOf(older), listOf(older.copy(state = ItemState.Resolved))))
        val approval = older.copy(kind = ItemKind.Approval)
        val items = listOf(approval.copy(state = ItemState.Resolved), newer)
        assertEquals(listOf(approval.id), TranscriptEntry.blocks(items).filterIsInstance<TranscriptEntry.Work>().single().itemIds)
        assertEquals(listOf(newer), ThreadTriage.docked(older.threadId, listOf(approval), items))
        val first = older.copy(id = "z", seq = 1)
        val second = older.copy(id = "a", seq = 2)
        val third = second.copy(id = "b")
        assertEquals(listOf(first, second, third), ThreadTriage.docked(older.threadId, listOf(third, second, first), emptyList()))
    }
}
