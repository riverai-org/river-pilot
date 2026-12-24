package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlinx.serialization.Serializable

class ThreadMarkTest {
    private val idle = thread("parent")
    private val timer = ThreadIndicator(sleepUntil = "2030-06-01T12:00:00Z")

    @Test
    fun baseStatusesKeepTheirShapeWhenUnread() {
        val states =
            mapOf(
                ThreadStatus.Idle to ThreadMark.Quiet,
                ThreadStatus.Running to ThreadMark.Running,
                ThreadStatus.Waiting to ThreadMark.Waiting,
                ThreadStatus.Delegating to ThreadMark.Delegating,
                ThreadStatus.Failed to ThreadMark.Failed,
                ThreadStatus.Disconnected to ThreadMark.Disconnected,
                ThreadStatus.Killed to ThreadMark.Stopped,
            )
        assertEquals(ThreadStatus.entries.toSet(), states.keys)
        for ((status, mark) in states) {
            val row = idle.copy(status = status)
            assertEquals(mark, row.mark())
            assertEquals(
                if (status == ThreadStatus.Running || status == ThreadStatus.Delegating)
                    ThreadMark.Cached
                else mark,
                row.mark(live = false),
            )
            assertEquals(
                if (status == ThreadStatus.Idle) ThreadMark.Unread else mark,
                row.copy(unread = true).mark(),
            )
            if (status != ThreadStatus.Idle) assertEquals(mark, row.mark(alerts = 1))
        }
        assertEquals(ThreadMark.Quiet, idle.copy(compacting = true).mark())
        assertEquals(
            ThreadMark.Silent,
            idle.copy(status = ThreadStatus.Running).mark(silent = true),
        )
        assertEquals(
            ThreadMark.Disconnected,
            idle.copy(status = ThreadStatus.Disconnected).mark(silent = true),
        )
    }

    @Test
    fun everyMarkUsesTheDesktopShapeAndTone() {
        val expected = buildMap {
            fun group(shape: MarkShape, tone: MarkTone, vararg marks: ThreadMark) =
                marks.forEach { put(it, shape to tone) }
            group(MarkShape.Arc, MarkTone.Text, ThreadMark.Running)
            group(MarkShape.Dot, MarkTone.Unread, ThreadMark.Unread)
            group(MarkShape.Diamond, MarkTone.Warning, ThreadMark.Waiting)
            group(
                MarkShape.Ring,
                MarkTone.Subtle,
                ThreadMark.Quiet,
                ThreadMark.Draft,
                ThreadMark.Cached,
            )
            group(MarkShape.Square, MarkTone.Subtle, ThreadMark.Paused, ThreadMark.Stopped)
            group(MarkShape.Square, MarkTone.Error, ThreadMark.Failed, ThreadMark.Disconnected)
            group(
                MarkShape.DashedRing,
                MarkTone.Warning,
                ThreadMark.Silent,
                ThreadMark.Blocked,
                ThreadMark.OpenTask,
            )
            group(
                MarkShape.DashedRing,
                MarkTone.Muted,
                ThreadMark.Delegating,
                ThreadMark.Review,
                ThreadMark.Ready,
                ThreadMark.Sleeping,
                ThreadMark.Armed,
                ThreadMark.Cooldown,
                ThreadMark.WorkLeft,
            )
        }
        assertEquals(expected, ThreadMark.entries.associateWith { it.shape to it.tone })
    }

    @Test
    fun sleepTickAndStopPrecedeAlertsButAPendingSleepDoesNot() {
        val scheduled = idle.copy(indicator = timer, unread = true)
        val armed = timer.copy(tick = true, persistent = true, queuePaused = true)
        assertEquals(ThreadMark.Sleeping, scheduled.mark(alerts = 1))
        val working = scheduled.copy(status = ThreadStatus.Running)
        assertEquals(ThreadMark.Sleeping, working.mark())
        assertEquals(ThreadMark.Silent, working.mark(silent = true))
        assertEquals(
            ThreadMark.Running,
            working.copy(indicator = timer.copy(pending = true)).mark(),
        )
        assertEquals(ThreadMark.Armed, working.copy(indicator = armed).mark(silent = true))
        assertEquals(ThreadMark.Armed, idle.copy(indicator = armed).mark(alerts = 1))
        assertEquals(
            ThreadMark.Cooldown,
            idle.copy(status = ThreadStatus.Failed, indicator = armed.copy(cooldown = true)).mark(),
        )
        assertEquals(
            ThreadMark.Paused,
            idle.copy(indicator = armed.copy(sleepUntil = null)).mark(alerts = 1),
        )
        assertEquals(
            ThreadMark.Waiting,
            idle.copy(indicator = armed.copy(pending = true)).mark(alerts = 1),
        )
        assertEquals(
            ThreadMark.Running,
            working.copy(indicator = ThreadIndicator(reminderAt = timer.sleepUntil)).mark(),
        )
    }

    @Test
    fun workLeftIsMutedAndYieldsToEveryFinerState() {
        // `openTask` comes along for apps from before `waitingFor`.
        val waits =
            ThreadIndicator(
                openTask = true,
                hasDraft = true,
                waitingFor = WaitingFor(prs = listOf(35880)),
            )
        val held = idle.copy(unread = true, indicator = waits)
        assertEquals(ThreadMark.WorkLeft, held.mark())
        assertEquals(MarkShape.DashedRing, held.mark().shape)
        assertEquals(MarkTone.Muted, held.mark().tone)
        assertEquals(ThreadMark.Waiting, held.mark(alerts = 1))
        assertEquals(ThreadMark.Blocked, held.mark(children = ChildWork.Blocked))
        assertEquals(ThreadMark.Ready, held.mark(children = ChildWork.Ready))
        assertEquals(ThreadMark.Running, held.copy(status = ThreadStatus.Running).mark())
        assertEquals(
            ThreadMark.OpenTask,
            held.copy(indicator = waits.copy(waitingFor = null)).mark(),
        )
    }

    @Test
    fun idlePriorityIsAlertTaskWorkReviewUnreadDraftQuiet() {
        val task = ThreadIndicator(openTask = true, hasDraft = true)
        val child =
            idle.copy(delegation = "result_ready", parent = "root", unread = true, indicator = task)
        assertEquals(ThreadMark.Waiting, child.mark(1, ChildWork.Blocked))
        assertEquals(ThreadMark.OpenTask, child.mark(0, ChildWork.Blocked))
        val ready = child.copy(indicator = task.copy(openTask = false))
        assertEquals(ThreadMark.Blocked, ready.mark(children = ChildWork.Blocked))
        assertEquals(ThreadMark.Delegating, ready.mark(children = ChildWork.Working))
        assertEquals(ThreadMark.Ready, ready.mark(children = ChildWork.Ready))
        assertEquals(ThreadMark.Review, ready.mark())
        assertEquals(
            ThreadMark.Unread,
            ready.copy(indicator = ThreadIndicator(acknowledged = true)).mark(),
        )
        assertEquals(ThreadMark.Quiet, ready.copy(delegation = "finished", unread = false).mark())
        val draft = idle.copy(indicator = ready.indicator)
        assertEquals(ThreadMark.Draft, draft.mark())
        assertEquals(ThreadMark.Quiet, draft.copy(role = ThreadRole("reviewer", "root")).mark())
    }

    @Test
    fun descendantsUseResolvedFamiliesAndIgnoreFinishedReviewsAndTeamConversations() {
        val legacy = thread("child", parent = idle.id).copy(delegation = "result_ready")
        val child = legacy.copy(indicator = ThreadIndicator(acknowledged = false))
        val reviewer = thread("review").copy(role = ThreadRole("reviewer", child.id))
        fun parentMark(vararg rows: RiverPilotThread): ThreadMark {
            val snapshot =
                Fixtures.snapshot()
                    .copy(
                        threads = listOf(idle) + rows,
                        sidebarThreads = null,
                        items = emptyList(),
                        alerts = emptyMap(),
                    )
            val host = HostState("host", "Computer", true, 0, snapshot)
            return ThreadTriage.sections(listOf(host), "host", Placement.Active)
                .flatMap { it.rows }
                .first { it.key.thread == idle.id }
                .mark
        }
        assertEquals(ThreadMark.Quiet, legacy.mark())
        assertEquals(ThreadMark.Quiet, parentMark(legacy))
        assertEquals(ThreadMark.Quiet, parentMark(legacy.copy(delegation = null)))
        assertEquals(ThreadMark.Ready, parentMark(child.copy(delegation = null)))
        assertEquals(ThreadMark.Review, child.mark())
        assertEquals(ThreadMark.Ready, parentMark(child, reviewer))
        assertEquals(
            ThreadMark.Delegating,
            parentMark(child, reviewer.copy(status = ThreadStatus.Running)),
        )
        assertEquals(
            ThreadMark.Delegating,
            parentMark(child.copy(indicator = ThreadIndicator(acknowledged = true))),
        )
        assertEquals(
            ThreadMark.Blocked,
            parentMark(
                child,
                reviewer.copy(status = ThreadStatus.Waiting),
                thread("running", parent = idle.id, status = ThreadStatus.Running),
            ),
        )
        // A child reviewer counts as any child: still working, or awaiting acceptance.
        assertEquals(
            ThreadMark.Delegating,
            parentMark(reviewer.copy(parent = idle.id, delegation = "working")),
        )
        assertEquals(
            ThreadMark.Ready,
            parentMark(
                reviewer.copy(
                    parent = idle.id,
                    delegation = "result_ready",
                    indicator = ThreadIndicator(acknowledged = false),
                )
            ),
        )
        assertEquals(ThreadMark.Quiet, parentMark(child.copy(delegation = "finished"), reviewer))
        assertEquals(
            ThreadMark.Blocked,
            parentMark(
                child.copy(delegation = "finished"),
                reviewer.copy(status = ThreadStatus.Waiting),
            ),
        )
        assertEquals(
            ThreadMark.Quiet,
            parentMark(
                reviewer.copy(
                    parent = idle.id,
                    delegation = "finished",
                    status = ThreadStatus.Killed,
                )
            ),
        )
        assertEquals(
            ThreadMark.Quiet,
            parentMark(
                reviewer.copy(
                    parent = idle.id,
                    delegation = "finished",
                    status = ThreadStatus.Failed,
                )
            ),
        )
        val retiredParent = idle.copy(placement = Placement.Retired)
        val retiredReviewer =
            reviewer.copy(
                parent = retiredParent.id,
                placement = Placement.Retired,
                status = ThreadStatus.Killed,
            )
        val retiredHost =
            HostState(
                "host",
                "Computer",
                true,
                0,
                Fixtures.snapshot()
                    .copy(
                        threads = listOf(retiredParent, retiredReviewer),
                        sidebarThreads = null,
                        items = emptyList(),
                        alerts = emptyMap(),
                    ),
            )
        assertEquals(
            ThreadMark.Quiet,
            ThreadTriage.sections(listOf(retiredHost), "host", Placement.Retired)
                .flatMap { it.rows }
                .first { it.key.thread == retiredParent.id }
                .mark,
        )
        assertEquals(
            ThreadMark.Quiet,
            parentMark(child.copy(indicator = ThreadIndicator(conversation = true))),
        )
    }

    @Test
    fun cachedChildDoesNotMakeALiveParentLookBusy() {
        fun host(id: String, row: RiverPilotThread) =
            HostState(
                id,
                id,
                true,
                0,
                Fixtures.snapshot()
                    .copy(
                        threads = listOf(row),
                        sidebarThreads = null,
                        items = emptyList(),
                        alerts = emptyMap(),
                    ),
            )
        val parent = host("a", idle)
        val child = host("b", thread("child", parent = idle.id, status = ThreadStatus.Running))
        val key = ThreadKey(parent.id, idle.id)
        val hosts = listOf(parent, child)
        val live = setOf(parent.id)
        assertEquals(ChildWork.Working, ThreadGrouping.childWork(hosts, null, key))
        assertEquals(null, ThreadGrouping.childWork(hosts, null, key, live))
        assertEquals(
            ThreadMark.Quiet,
            ThreadTriage.fleet(hosts, liveHosts = live).first { it.key == key }.mark,
        )
        for (copy in
            listOf(
                child.copy(online = false),
                child.copy(syncing = true),
                child.copy(error = "sync"),
                child.copy(hubCopy = true),
            )) {
            val rows =
                ThreadTriage.sections(listOf(parent, copy), null, Placement.Active).flatMap {
                    it.rows
                }
            assertEquals(ThreadMark.Quiet, rows.first { it.key == key }.mark)
        }
    }

    @Test
    fun collapsedWarpCountsOnlyVisibleBranchesIncludingTheSelectedPath() {
        fun row(thread: RiverPilotThread, parent: ThreadKey? = null) =
            ThreadRow(
                "owner",
                "Computer",
                true,
                thread,
                Attention.Idle,
                null,
                resolvedParentKey = parent,
            )
        val parent = row(idle)
        val child = row(thread("child").copy(delegation = "finished"), parent.key)
        val nested = row(thread("nested"), child.key)
        val sibling = row(thread("sibling"), parent.key)
        val rows = listOf(parent, child, nested, sibling)
        assertEquals(2, ThreadTriage.branchNeeds(rows, null) { 1 })
        assertEquals(2, ThreadTriage.branchNeeds(rows, sibling.key) { 1 })
        assertEquals(4, ThreadTriage.branchNeeds(rows, nested.key) { 1 })
    }

    @Test
    fun openingASearchResultOutsideTheSelectedSidebarKeepsItsFamilyStatus() {
        fun host(id: String, vararg threads: RiverPilotThread) =
            HostState(
                id,
                id,
                true,
                0,
                Fixtures.snapshot()
                    .copy(
                        threads = threads.toList(),
                        sidebarThreads = null,
                        items = emptyList(),
                        alerts = emptyMap(),
                    ),
            )
        val selected = host("selected", idle)
        val target = ThreadKey("other", idle.id)
        for (status in listOf(ThreadStatus.Running, ThreadStatus.Waiting)) {
            val other = host("other", idle, thread("child", parent = idle.id, status = status))
            val hosts = listOf(selected, other)
            val search =
                ThreadTriage.fleet(hosts, orderingHost = selected.id).single { it.key == target }
            assertEquals(
                if (status == ThreadStatus.Running) ChildWork.Working else ChildWork.Blocked,
                search.childWork,
            )
            assertEquals(search.childWork, ThreadGrouping.childWork(hosts, selected.id, target))
            assertEquals(
                null,
                ThreadGrouping.childWork(hosts, selected.id, ThreadKey(selected.id, idle.id)),
            )
        }
    }

    @Test
    fun outstandingWorkNamesEachTargetOnceAndKeepsCallersSeparate() {
        val queued = OutstandingRequest("request", idle.id, "build", "queued", "")
        val snapshot =
            Fixtures.snapshot()
                .copy(
                    threads = listOf(idle, thread("build").copy(title = "Build")),
                    sidebarThreads = null,
                    outstandingRequests =
                        listOf(
                            queued,
                            queued.copy(id = "second", state = "active"),
                            queued.copy(id = "third", threadId = "review"),
                            queued.copy(id = "fourth", callerId = "other"),
                        ),
                )
        assertEquals(ThreadWait("Build", 1), snapshot.waitingOn[idle.id])
        assertEquals(ThreadWait("Build", 0), snapshot.waitingOn["other"])
        assertEquals(null, snapshot.copy(threads = listOf(idle)).waitingOn[idle.id])
        val said = idle.copy(indicator = ThreadIndicator(waitingFor = WaitingFor(thread = "build")))
        val waits =
            snapshot.copy(
                threads = listOf(said, thread("build").copy(title = "Build")),
                outstandingRequests = null,
            )
        assertEquals(ThreadWait("Build", 0), waits.waitOf(said))
        assertEquals(null, snapshot.waitOf(idle))
        assertEquals(
            ThreadWait("Build", 1),
            snapshot.waitOf(said.copy(status = ThreadStatus.Delegating)),
        )
    }

    // Both released phones read these keys and ignore additions. Keep the original status, not
    // a new enum value for each derived shape: an older reader must still know the turn state.
    @Serializable
    private data class LegacyRow(val id: String, val status: ThreadStatus, val unread: Boolean)

    @Test
    fun legacyReadersStillSeeTheTurnAndUnreadOnBothWireRows() {
        for (status in ThreadStatus.entries) {
            val meta =
                timer.copy(
                    persistent = true,
                    tick = true,
                    openTask = true,
                    waitingFor = WaitingFor(prs = listOf(41)),
                )
            val owner = idle.copy(status = status, unread = true, indicator = meta)
            val replica =
                SidebarThread(
                    idle.id,
                    "remote",
                    idle.title,
                    Placement.Active,
                    0,
                    status = status,
                    unread = true,
                    delegate = true,
                    indicator = meta,
                )
            val expected = LegacyRow(idle.id, status, true)
            assertEquals(expected, owner.toJson().decode<LegacyRow>())
            assertEquals(expected, replica.toJson().decode<LegacyRow>())
        }
    }

    @Test
    fun oldRowsStayReadableAndSidebarMetadataSurvivesConversion() {
        val fields =
            """"id":"id","title":"Test","placement":"active","status":"idle","unread":false"""
        val old =
            RiverPilotJson.decodeFromString<RiverPilotThread>(
                """{$fields,"cwd":"","model":"","sidebarPending":true}"""
            )
        assertNull(old.indicator)
        assertEquals(ThreadMark.Quiet, old.mark())
        val compact =
            RiverPilotJson.decodeFromString<SidebarThread>("""{$fields,"host":"remote"}""").thread
        assertNull(compact.indicator)
        assertEquals(old.mark(), compact.mark())
        val replica =
            RiverPilotJson.decodeFromString<SidebarThread>(
                    """{$fields,"host":"remote","delegate":true,"indicator":{"privateThread":true,"sleepUntil":"${timer.sleepUntil}","tick":true,"persistent":true}}"""
                )
                .thread
        assertEquals(true, replica.delegate)
        assertEquals(true, replica.indicator?.privateThread)
        assertEquals(ThreadMark.Armed, replica.mark())
    }
}
