package ai.river.pilot.lab.fixtures

import ai.river.pilot.kit.*
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

internal val reviewNotes =
    Attachment("/attachments/review.pdf", "Review notes.pdf", "application/pdf")

internal val runNotes = Attachment("/attachments/run.md", "Run notes.md", "text/markdown")
internal val runNotesText =
    """
    # Checkpoint review

    Loss rose after the restart at step 48,000. The restored run repeated a shard from the previous epoch.

    ## Validation loss

    Step    Run   Replay
    46k    2.18     2.18
    47k    2.16     2.16
    48k    2.42     2.15

    ## Before the next restart

    - Save the shard counter with the checkpoint.
    - Compare the first batch after resume.
    - Keep the previous checkpoint until validation passes.
    """
        .trimIndent()

internal class ChatFixtures(val id: String, longText: Boolean) {
    private val restart = id.startsWith("question")
    private val approval = id == "approval-chat"
    private val sweep =
        id in setOf("running", "running-menu", "force-stop", "send-options", "queue", "queue-edit")
    private val chief = id == "chief"
    private val notes = id == "find-notes"
    val warp =
        when {
            chief -> Warp("staff", "Staff", 1)
            approval -> Warp("evals", "Evals", 2)
            notes -> null
            else -> Warp("run", "Training run", 3)
        }
    val thread =
        RiverPilotThread(
            id =
                when {
                    restart -> "restart"
                    approval -> "eval"
                    sweep -> "sweep"
                    chief -> "chief"
                    notes -> "notes"
                    else -> "spike"
                },
            title =
                when {
                    longText ->
                        "Validierung der letzten Trainingsschritte vor dem Neustart und vollständige Auswertung"
                    restart -> "Restart from the last good checkpoint"
                    approval -> "Publish the eval report"
                    sweep -> "Compare warmup schedules"
                    chief -> "Chief of Staff"
                    notes -> "Weekly run notes"
                    else -> "Find what caused the loss spike"
                },
            cwd = "/projects/training",
            model = "sample-large",
            effort = "medium",
            placement = Placement.Active,
            unread = false,
            warp = warp?.id,
            status =
                when {
                    sweep -> ThreadStatus.Running
                    (restart && id != "question-answered") || approval -> ThreadStatus.Waiting
                    else -> ThreadStatus.Idle
                },
        )
    val key = ThreadKey("studio", thread.id)
    val capabilities =
        Capabilities(
            attachments = id != "chat-limited",
            modelSettings = true,
            titleEdits = id != "chat-limited",
            documents = true,
            queueAfterTurn = true,
        )
    val plan =
        when {
            restart ->
                PlanSummary("plan-restart", "Get the run going again", tasks = DocProgress(2, 4))
            approval -> PlanSummary("plan-eval", "Share the new evals", tasks = DocProgress(3, 4))
            sweep -> PlanSummary("plan-sweep", "Pick a warmup length", tasks = DocProgress(2, 3))
            else -> null
        }
    val pr =
        if (sweep || thread.id == "spike") {
            val number = if (sweep) 133 else 128
            DashboardPR(
                "pr-$number",
                "https://github.com/example/training/pull/$number",
                number,
                thread.id,
                threadTitle = thread.title,
                title =
                    if (sweep) "Let a sweep set the warmup length"
                    else "Restore the shard counter on resume",
                state = "OPEN",
                checks = if (sweep) "pending" else "passed",
                reviewDecision = if (sweep) "REVIEW_REQUIRED" else "APPROVED",
                lastCheckedAt = threadTime.toString(),
                autoMerge = false,
            )
        } else null

    private val question =
        Question(
            "checkpoint",
            if (longText || id == "question-expanded")
                "Which checkpoint should the run restart from? Compare **Step 48,000** (40 minutes to redo) with **Step 46,000** (7 hours to redo). Both were saved before the spike. Keep the earlier checkpoint until the next validation run completes."
            else "Which checkpoint should the run restart from?",
            options = listOf("Step 48,000", "Step 46,000, to be safe"),
        )
    val request =
        when {
            restart ->
                Item(
                    "restart-question",
                    threadId = thread.id,
                    kind = ItemKind.Question,
                    text = question.question,
                    state = ItemState.Pending,
                    request = ItemRequest("restart", true, listOf(question)),
                )
            approval ->
                Item(
                    "report-approval",
                    threadId = thread.id,
                    kind = ItemKind.Approval,
                    text = "python tools/publish.py reports/step-48000.html",
                    state = ItemState.Pending,
                    request = ItemRequest("publish", false),
                )
            else -> null
        }
    val draft =
        QuestionDraft(
            answers =
                mapOf(
                    question.id to
                        Answer(
                            selected =
                                if (
                                    id in
                                        setOf(
                                            "question-choice",
                                            "question-collapsed",
                                            "question-written",
                                            "question-long",
                                            "question-answered",
                                        )
                                )
                                    listOf("Step 48,000")
                                else emptyList(),
                            text =
                                when (id) {
                                    "question-text" -> "Check the validation curve first."
                                    "question-written" -> "Use 48,000 after checking the logs."
                                    "question-long" ->
                                        "Check the validation series before resuming. Compare the latest saved checkpoint with the last stable loss and include the effect on time and GPU hours. Keep both checkpoints until we know the answer."
                                    else -> ""
                                },
                        )
                )
        )
    val queued =
        if (id == "queue" || id == "queue-edit")
            listOf(QueuedMessage("review1", thread.id, "Compare the three schedules.", "queued"))
        else emptyList()

    private fun message(
        index: Int,
        text: String,
        kind: ItemKind = ItemKind.Assistant,
        time: String = "11:59:00",
    ) =
        Item(
            "${thread.id}-$index",
            threadId = thread.id,
            kind = kind,
            text = text,
            state = ItemState.Complete,
            at = "2026-01-15T${time}Z",
        )

    private fun command(
        index: Int,
        command: String,
        time: String,
        result: String? = null,
        exit: Int? = null,
    ) =
        message(index, command, ItemKind.Tool, time)
            .copy(
                state = if (exit == null) ItemState.Running else ItemState.Complete,
                tool =
                    ToolCall(
                        "bash",
                        buildJsonObject { put("command", command) },
                        result,
                        exitCode = exit,
                    ),
            )

    val items =
        when {
            restart ->
                listOf(
                    message(1, "Did we lose anything?", ItemKind.User),
                    message(
                        2,
                        "Only the steps after the spike. Every checkpoint before it is safe.",
                    ),
                    message(3, "Once the loader fix is in, restart the run.", ItemKind.User),
                    message(
                        4,
                        """The fix is in. Two checkpoints are from before the spike:

| Checkpoint | Loss | To redo |
| --- | --- | --- |
| Step 48,000 | 2.31 | 40 min |
| Step 46,000 | 2.34 | 7 hours |

I would take 48,000. The choice is yours.""",
                    ),
                )
            approval ->
                listOf(
                    message(1, "How does it look?", ItemKind.User),
                    message(2, "Better. Coding moved the most, and nothing got worse."),
                    message(
                        3,
                        "Write up the evals for step 48,000 and share the report with the team.",
                        ItemKind.User,
                    ),
                    message(
                        4,
                        """The report is written:

| Evals | Score | Change |
| --- | --- | --- |
| Coding | 71.4 | +3.1 |
| Reasoning | 64.0 | 0.0 |
| Writing | 78.2 | +0.8 |

Publishing it needs your OK.""",
                    ),
                )
            chief ->
                listOf(
                    message(1, "What needs me this morning?", ItemKind.User),
                    message(
                        2,
                        "Two things wait on you:\n\n- **Restart from the last good checkpoint** asks which checkpoint to use\n- **Publish the eval report** needs your approval to post\n\nThe warmup comparison is still running. Everything else is idle.",
                    ),
                )
            notes ->
                listOf(
                    message(1, "Draft this week's run notes.", ItemKind.User),
                    message(
                        2,
                        "## This week\n\n- The run passed step 48,000\n- Coding evals are up 3.1 points\n- One loss spike, traced to a repeated shard",
                    ),
                )
            sweep ->
                listOf(
                    message(
                        1,
                        "Try three warmup lengths on the small model and tell me which is steadiest.",
                        ItemKind.User,
                        "11:52:00",
                    ),
                    message(
                        2,
                        "500 and 1,000 steps are done. 2,000 is running now.",
                        time = "11:58:10",
                    ),
                    command(3, "python sweep.py --warmup 2000", "11:58:20"),
                )
            else ->
                listOf(
                    message(
                        1,
                        "Loss jumped around step 48,200 last night. Find out why.",
                        ItemKind.User,
                        "11:46:00",
                    ),
                    message(
                        2,
                        "Check the loss curve first, then the data each worker read at that step.",
                        ItemKind.Reasoning,
                        "11:47:00",
                    ),
                    command(
                        3,
                        "python tools/loss.py --from 48000 --to 48400",
                        "11:52:00",
                        "step 48190  2.31\nstep 48200  4.87",
                        0,
                    ),
                    command(
                        4,
                        "python tools/shards.py --step 48200",
                        "11:58:00",
                        "Shard 0412 was read nine times.",
                        2,
                    ),
                    message(
                        5,
                        """One data shard caused it. Shard 0412 was read nine times in a row, so the model saw the same pages over and over.

- Loss goes from 2.31 to 4.87 at step 48,200
- Every other shard was read once
- The resume code skips the shard counter after a restart

```python
# resume.py
loader.seek(state.step)
loader.shard = state.shard  # was missing
```

The fix is ready as a pull request, with a test that restarts mid-shard.""",
                    ),
                )
        }
}
