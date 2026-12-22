package ai.river.pilot.lab.fixtures

import ai.river.pilot.kit.Attention
import ai.river.pilot.kit.BriefDetail
import ai.river.pilot.kit.BriefSummary
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.CheckLog
import ai.river.pilot.kit.DashboardPR
import ai.river.pilot.kit.DocCard
import ai.river.pilot.kit.DocPreview
import ai.river.pilot.kit.DocProgress
import ai.river.pilot.kit.DocSegment
import ai.river.pilot.kit.HistoryEntry
import ai.river.pilot.kit.HostDocsState
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.HostedHistory
import ai.river.pilot.kit.HostedPR
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemRequest
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.PlanDetail
import ai.river.pilot.kit.PlanSummary
import ai.river.pilot.kit.PlanTask
import ai.river.pilot.kit.PullRequestCheck
import ai.river.pilot.kit.Question
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.ThreadStatus
import java.time.Instant

/** One connected set of records: searches index the same documents and PRs the readers open. */
internal class DashboardFixture(
    longText: Boolean,
    multiple: Boolean,
    private val supported: Boolean,
) {
    val now: Instant = Instant.parse("2026-01-15T12:00:00Z")

    private fun ago(minutes: Long) = now.minusSeconds(minutes * 60).toString()

    private val suffix =
        if (longText) " — ausführlicher Vergleich der letzten beiden Trainingsdurchläufe" else ""

    private fun thread(id: String, title: String, waiting: Boolean = false) =
        RiverPilotThread(
            id,
            title + suffix,
            "/example/training",
            "sample",
            Placement.Active,
            status = if (waiting) ThreadStatus.Waiting else ThreadStatus.Idle,
            unread = true,
        )

    private val restart = thread("restart", "Restart from the last good checkpoint", waiting = true)
    private val report = thread("report", "Publish the eval report", waiting = true)
    private val spike = thread("spike", "Find what caused the loss spike")
    private val sweep = thread("warmup", "Compare warmup schedules")
    private val loader = thread("loader", "Speed up the data loader")
    val question =
        Item(
            id = "restart-question",
            threadId = restart.id,
            kind = ItemKind.Question,
            text = "",
            state = ItemState.Pending,
            request =
                ItemRequest(
                    "restart-question",
                    true,
                    listOf(
                        Question(
                            "checkpoint",
                            "Which checkpoint should the run restart from?",
                            listOf("Step 48,000", "Step 46,000, to be safe"),
                        )
                    ),
                ),
        )

    private fun computer(id: String, name: String, threads: List<RiverPilotThread>) =
        HostState(
            id,
            name,
            online = true,
            lastSeen = now.toEpochMilli(),
            syncGeneration = 1,
            snapshot =
                Snapshot(
                    threads,
                    if (restart in threads) listOf(question) else emptyList(),
                    emptyList(),
                    emptyMap(),
                    capabilities =
                        Capabilities(
                            documents = supported,
                            dashboard = true,
                            mergePr = true,
                            buildPlan = true,
                        ),
                ),
        )

    val hosts =
        if (multiple)
            listOf(
                computer("studio", "Studio Mac", listOf(restart, report, spike)),
                computer("laptop", "Lab laptop", listOf(sweep, loader)),
            )
        else listOf(computer("studio", "Studio Mac", listOf(restart, report, spike, sweep, loader)))

    val threads =
        hosts.flatMap { host ->
            host.snapshot!!.threads.map { row ->
                val waiting = row.status == ThreadStatus.Waiting
                ThreadRow(
                    host.id,
                    host.name,
                    true,
                    row,
                    if (waiting) Attention.Waiting else Attention.Unread,
                    "Training run",
                    if (waiting) "Asked you a question" else "Finished",
                )
            }
        }

    private fun event(row: RiverPilotThread, minutes: Long, text: String) =
        HostedHistory(
            hosts.first().id,
            HistoryEntry(
                "activity-${row.id}",
                row.id,
                threadTitle = row.title,
                at = ago(minutes),
                kind = "assistant",
                text = text,
            ),
        )

    val history =
        listOf(
            event(restart, 4, "Asked which checkpoint to restart from."),
            event(report, 7, "Asked to publish the eval report."),
            event(spike, 12, "Traced the loss spike to a repeated shard."),
            event(loader, 38, "Cut data waiting to 1.2% of each step."),
        )

    private fun plan(
        row: RiverPilotThread,
        title: String,
        minutes: Long,
        done: Int,
        text: String,
        vararg steps: String,
    ) =
        PlanDetail(
            id = "plan-${row.id}",
            title = title + suffix,
            state = "active",
            revision = if (row == restart) 3L else 1L,
            text = text,
            threadId = row.id,
            threadTitle = row.title,
            at = ago(minutes),
            todos =
                steps.mapIndexed { index, step ->
                    PlanTask(
                        "step-$index",
                        step,
                        when {
                            index < done -> "completed"
                            index == done -> "in_progress"
                            else -> "pending"
                        },
                    )
                },
        )

    val plans =
        listOf(
                plan(
                    restart,
                    "Get the run going again",
                    5,
                    2,
                    "Fix the cause first, then restart and watch the first thousand steps.",
                    "Find what caused the spike",
                    "Fix the shard counter",
                    "Restart from a good checkpoint",
                    "Watch the first 1,000 steps",
                ),
                plan(
                    report,
                    "Share the new evals",
                    8,
                    3,
                    "Compare results against the last report before publishing.",
                    "Run the eval suites",
                    "Compare with step 40,000",
                    "Write the report",
                    "Publish it",
                ),
                plan(
                    sweep,
                    "Pick a warmup length",
                    21,
                    2,
                    "Use the same seed and compare the validation curves.",
                    "Warm up over 500 steps",
                    "Warm up over 1,000 steps",
                    "Warm up over 2,000 steps",
                ),
                plan(
                    loader,
                    "Cut the wait for data",
                    38,
                    3,
                    "Measure the wait, read ahead, then measure again.",
                    "Measure the wait",
                    "Read two batches ahead",
                    "Measure again",
                    "Merge the fix",
                ),
            )
            .associateBy { it.id }

    private fun brief(
        row: RiverPilotThread,
        title: String,
        minutes: Long,
        summary: String,
        text: String,
        html: String? = null,
    ) =
        BriefDetail(
            id = "brief-${row.id}",
            title = title + suffix,
            threadId = row.id,
            threadTitle = row.title,
            at = ago(minutes),
            revision = 1.0,
            summary = summary,
            text = text.trimIndent(),
            html = html,
        )

    val briefs =
        listOf(
                brief(
                    restart,
                    "Where to restart the run",
                    4,
                    "Two checkpoints are safe. One costs 40 minutes, the other 7 hours.",
                    """
            The loader fix is in. Two checkpoints are from before the spike.

            | Checkpoint | Loss | To redo |
            | --- | --- | --- |
            | Step 48,000 | 2.31 | 40 min |
            | Step 46,000 | 2.34 | 7 hours |

            Step 48,000 was saved 200 steps before the repeated shard, so it is clean. Step 46,000 is safer still, and costs most of a day.
            """,
                    html =
                        """
            <h1>Where to restart the run</h1>
            <p>The loader fix is in. Two checkpoints are from before the spike.</p>
            <section>
                <div><h2>Step 48,000</h2><p>40 min</p><p>to redo · loss 2.31</p><span style="width: 11%"></span></div>
                <div><h2>Step 46,000</h2><p>7 hours</p><p>to redo · loss 2.34</p><span style="width: 100%"></span></div>
            </section>
            <table>
                <tr><th>Checkpoint</th><th>Shard 0412 read</th><th>Risk</th></tr>
                <tr><td>Step 48,000</td><td>Once</td><td>Low</td></tr>
                <tr><td>Step 46,000</td><td>Not yet</td><td>None</td></tr>
            </table>
            <p>Step 48,000 was saved 200 steps before the repeated shard, so it is clean. Step 46,000 is safer still, and costs most of a day.</p>
            <p><strong>Which checkpoint should the run restart from?</strong></p>
            <ul><li>Step 48,000</li><li>Step 46,000, to be safe</li></ul>
            """,
                ),
                brief(
                    report,
                    "Evals at step 48,000",
                    8,
                    "Coding improved, and reasoning held steady.",
                    """
            Compared with step 40,000:

            - Coding is up 3.1 points
            - Reasoning is flat
            - Writing is up 0.8 points
            """,
                ),
                brief(
                    spike,
                    "Why the loss spiked",
                    12,
                    "One data shard was read nine times.",
                    """
            The loss jumped at step 48,200 because **one data shard was read nine times**.

            - The run restarted an hour earlier
            - The resume code lost its place in the shard list
            - Nothing is wrong with the model or the data itself
            """,
                ),
            )
            .associateBy { it.id }

    val documents by lazy {
        hosts.associate { host ->
            val previews = mutableMapOf<String, DocPreview>()
            val planCards =
                plans.values
                    .filter { it.threadId in host.snapshot!!.owned }
                    .map { plan ->
                        val tasks = plan.todos.orEmpty()
                        val summary =
                            PlanSummary(
                                plan.id,
                                plan.title.orEmpty(),
                                plan.state,
                                plan.threadId,
                                plan.threadTitle,
                                tasks =
                                    DocProgress(
                                        tasks.count { it.status == "completed" },
                                        tasks.size,
                                    ),
                                at = plan.at,
                                revision = plan.revision?.toDouble(),
                            )
                        previews[
                            HostDocsState.previewKey(
                                DocSegment.Plans,
                                DocCard.fromPlan(summary).version,
                            )] = DocPreview.build(summary.title, tasks)
                        summary
                    }
            val briefCards =
                briefs.values
                    .filter { it.threadId in host.snapshot!!.owned }
                    .map { brief ->
                        val summary =
                            BriefSummary(
                                brief.id,
                                brief.title.orEmpty(),
                                brief.summary,
                                brief.threadId,
                                brief.threadTitle,
                                brief.at,
                                brief.revision,
                            )
                        previews[
                            HostDocsState.previewKey(
                                DocSegment.Briefs,
                                DocCard.fromBrief(summary).version,
                            )] = DocPreview.build(summary.title, text = brief.text)
                        summary
                    }
            host.id to
                HostDocsState(
                    planCards,
                    briefCards,
                    loaded = true,
                    previews = previews,
                    listedGeneration = host.syncGeneration,
                )
        }
    }

    private fun pr(
        row: RiverPilotThread,
        number: Int,
        title: String,
        pending: Boolean = false,
    ): HostedPR {
        val url = "https://github.com/example/training/pull/$number"
        return HostedPR(
            hosts.first().id,
            DashboardPR(
                id = url,
                url = url,
                number = number,
                threadId = row.id,
                threadTitle = row.title,
                title = title + suffix,
                state = "OPEN",
                autoMerge = false,
                lastCheckedAt = ago(1),
                checks = if (pending) "pending" else "passed",
                reviewDecision = if (pending) "REVIEW_REQUIRED" else "APPROVED",
                checkDetails =
                    listOf(
                        PullRequestCheck("Build", "passed", "$url/checks/1", required = true),
                        PullRequestCheck(
                            "Unit tests",
                            if (pending) "pending" else "passed",
                            "$url/checks/2",
                            required = true,
                        ),
                        PullRequestCheck("Lint", "passed"),
                        PullRequestCheck(
                            "Docs links",
                            if (pending) "failed" else "skipped",
                            "$url/checks/3",
                        ),
                        PullRequestCheck(
                            "Linux packages / Workspace and integration tests (aarch64)",
                            if (pending) "pending" else "passed",
                            "$url/checks/4",
                        ),
                    ),
            ),
        )
    }

    val ready = pr(spike, 128, "Restore the shard counter on resume")
    val failing = pr(sweep, 133, "Let a sweep set the warmup length", pending = true)
    val prs = listOf(ready, pr(loader, 131, "Read two batches ahead in the loader"), failing)
    val log by lazy {
        val text =
            """
            Run python tools/check_links.py docs/
            Checking 42 pages
            docs/index.md: 18 links ok
            docs/sweeps.md: 9 links ok
            docs/warmup.md: 6 links ok
            docs/warmup.md:31: broken link ./schedules.md#linear-warmup (no such anchor)
            docs/resume.md: 11 links ok
            docs/loader.md: 7 links ok
            warning: docs/loader.md:12 redirects to https://example.com/loader/read-ahead
            1 broken link in 42 pages
            Error: Process completed with exit code 1.
            """
                .trimIndent()
        CheckLog(text.lines(), truncated = false, copyText = text)
    }
}
