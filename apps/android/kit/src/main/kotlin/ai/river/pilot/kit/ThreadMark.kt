package ai.river.pilot.kit

/** The six desktop shapes. Needs-you counts are separate: a question can arrive mid-turn. */
enum class MarkShape {
    Arc,
    Diamond,
    DashedRing,
    Dot,
    Ring,
    Square,
}

enum class MarkTone {
    Text,
    Warning,
    Muted,
    Subtle,
    Error,
    Unread,
}

enum class ThreadMark(val shape: MarkShape, val tone: MarkTone) {
    Waiting(MarkShape.Diamond, MarkTone.Warning),
    Failed(MarkShape.Square, MarkTone.Error),
    Disconnected(MarkShape.Square, MarkTone.Error),
    Stopped(MarkShape.Square, MarkTone.Subtle),
    Delegating(MarkShape.DashedRing, MarkTone.Muted),
    Running(MarkShape.Arc, MarkTone.Text),
    Unread(MarkShape.Dot, MarkTone.Unread),
    Quiet(MarkShape.Ring, MarkTone.Subtle),
    Cached(MarkShape.Ring, MarkTone.Subtle),
    Sleeping(MarkShape.DashedRing, MarkTone.Muted),
    Armed(MarkShape.DashedRing, MarkTone.Muted),
    Cooldown(MarkShape.DashedRing, MarkTone.Muted),
    Paused(MarkShape.Square, MarkTone.Subtle),
    Silent(MarkShape.DashedRing, MarkTone.Warning),
    OpenTask(MarkShape.DashedRing, MarkTone.Warning),
    Review(MarkShape.DashedRing, MarkTone.Muted),
    Ready(MarkShape.DashedRing, MarkTone.Muted),
    Blocked(MarkShape.DashedRing, MarkTone.Warning),
    Draft(MarkShape.Ring, MarkTone.Subtle),
    /** Idle with work left that waits on someone else (`waitingFor`). */
    WorkLeft(MarkShape.DashedRing, MarkTone.Muted),
}

/** Highest priority descendant, including work below an otherwise finished child. */
enum class ChildWork {
    Ready,
    Working,
    Blocked,
}

private val RiverPilotThread.workForParent: ChildWork?
    get() {
        if (delegation == "finished" || placement == Placement.Retired) return null
        // A top-level reviewer has nothing to accept; a child reviewer is counted as any child.
        val reviewer = role?.kind == "reviewer" && parent == null
        return when {
            !reviewer && indicator?.conversation == true -> null
            status.isBusy -> ChildWork.Working
            status != ThreadStatus.Idle -> ChildWork.Blocked
            reviewer -> null
            delegation == "working" -> ChildWork.Working
            // Older hosts omit both team-conversation and acknowledgment state.
            indicator == null -> null
            delegation == "result_ready" && indicator.acknowledged -> ChildWork.Working
            else -> ChildWork.Ready
        }
    }

/** Family order puts parents before children. Fold up once, without recursion or another tree. */
internal fun List<ThreadRow>.withChildWork(liveHosts: Set<String>): List<ThreadRow> {
    if (size < 2) return this
    val work = mutableMapOf<ThreadKey, ChildWork>()
    return asReversed()
        .map { row ->
            val descendants = work[row.key]
            val parent = row.resolvedParentKey
            if (parent != null) {
                // Cached work on another computer cannot make a live parent look busy.
                val own =
                    row.thread.workForParent?.takeUnless {
                        it == ChildWork.Working && row.hostId !in liveHosts
                    }
                val highest = if (compareValues(own, descendants) > 0) own else descendants
                if (highest != null && compareValues(highest, work[parent]) > 0)
                    work[parent] = highest
            }
            if (descendants == null) row else row.copy(childWork = descendants)
        }
        .asReversed()
}

val ThreadRow.mark: ThreadMark
    get() = thread.mark(alerts, childWork)

fun RiverPilotThread.mark(
    alerts: Int = 0,
    children: ChildWork? = null,
    silent: Boolean = false,
    live: Boolean = true,
): ThreadMark {
    val persistent = isPersistent || indicator?.persistent == true
    val asleep = indicator?.sleepUntil != null && !indicator.pending
    val idle = status == ThreadStatus.Idle
    return when {
        asleep && persistent && indicator?.tick == true ->
            if (status == ThreadStatus.Failed && indicator.cooldown) ThreadMark.Cooldown
            else ThreadMark.Armed
        idle && persistent && indicator?.queuePaused == true && indicator.sleepUntil == null ->
            ThreadMark.Paused
        status == ThreadStatus.Running && silent -> ThreadMark.Silent
        asleep -> ThreadMark.Sleeping
        idle && alerts > 0 -> ThreadMark.Waiting
        idle && indicator?.openTask == true && indicator.waitingFor == null -> ThreadMark.OpenTask
        (idle || status == ThreadStatus.Delegating) && children == ChildWork.Blocked ->
            ThreadMark.Blocked
        (idle || status == ThreadStatus.Delegating) && children == ChildWork.Ready ->
            ThreadMark.Ready
        // A cached busy turn isn't evidence that work is still running.
        !live && (status.isBusy || (idle && children == ChildWork.Working)) -> ThreadMark.Cached
        idle && children == ChildWork.Working -> ThreadMark.Delegating
        idle && delegation == "result_ready" && indicator?.acknowledged == false ->
            ThreadMark.Review
        idle && indicator?.waitingFor != null -> ThreadMark.WorkLeft
        idle && unread -> ThreadMark.Unread
        idle && parent == null && role?.author == null && indicator?.hasDraft == true ->
            ThreadMark.Draft
        else ->
            when (status) {
                ThreadStatus.Running -> ThreadMark.Running
                ThreadStatus.Waiting -> ThreadMark.Waiting
                ThreadStatus.Delegating -> ThreadMark.Delegating
                ThreadStatus.Failed -> ThreadMark.Failed
                ThreadStatus.Disconnected -> ThreadMark.Disconnected
                ThreadStatus.Killed -> ThreadMark.Stopped
                ThreadStatus.Idle -> ThreadMark.Quiet
            }
    }
}
