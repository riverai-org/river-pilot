package ai.river.pilot.lab

import ai.river.pilot.kit.Action
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.NeedCard
import ai.river.pilot.kit.NeedFilter
import ai.river.pilot.kit.NeedsInbox
import ai.river.pilot.kit.PullRequestTarget
import ai.river.pilot.kit.QueuedThread
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.lab.fixtures.InboxExample
import ai.river.pilot.lab.fixtures.NewWorkExample
import ai.river.pilot.lab.fixtures.reviewNotes
import ai.river.pilot.ui.Attacher
import ai.river.pilot.ui.AttachmentSource
import ai.river.pilot.ui.InboxPeekContent
import ai.river.pilot.ui.InboxScaffold
import ai.river.pilot.ui.NeedCardContent
import ai.river.pilot.ui.NeedDetails
import ai.river.pilot.ui.NeedPullRequestContent
import ai.river.pilot.ui.NewMessageContent
import ai.river.pilot.ui.NewMessageDestination
import ai.river.pilot.ui.NewMessageEditor
import ai.river.pilot.ui.QuestionsContent
import ai.river.pilot.ui.QueuedStart
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue

internal fun newWorkReady(id: String): String =
    when (id) {
        "inbox",
        "filter-approvals" -> "inbox-report-approval"
        "filter-questions" -> "inbox-restart-question"
        "filter-pullRequests" -> "need-merge"
        "filter-actions",
        "review-action" -> "need-budget"
        "inbox-empty" -> "inbox-empty"
        "empty-questions",
        "empty-approvals",
        "empty-reviews",
        "empty-actions" -> "needs-filter-empty"
        "inbox-dismissed" -> "restore-need-budget"
        "inbox-dismissed-collapsed" -> "needs-dismissed"
        "review" -> "option-Step 48,000"
        "approval" -> "approval-computer-report-approval"
        "review-pr" -> "merge-need-merge"
        "peek" -> "peek-pending-question"
        "new" -> "new-thread-attach"
        "new-limited" -> "new-thread-model"
        "new-in-warp",
        "target-folder" -> "new-thread-folder"
        "new-draft" -> "new-thread-branch"
        "redirect" -> "clear-recipient"
        "new-computer" -> "computer-recent-studio"
        "targets",
        "change-target" -> "computer-recent-office"
        "new-warp" -> "new-thread-warps"
        "workspace" -> "recent-folders"
        "folder-browser",
        "browse-long",
        "browse-child" -> "folder-children"
        "new-model" -> "model-sample-large"
        "new-attached" -> "attachments"
        "new-failed" -> "new-message-failed"
        "offline-new" -> "new-message-status"
        else -> error("Unknown new work or inbox scene: $id")
    }

@Composable
internal fun NewWorkScene(id: String) {
    val longText = LocalLongText.current
    when (id) {
        "inbox",
        "inbox-empty",
        "empty-questions",
        "empty-approvals",
        "empty-reviews",
        "empty-actions",
        "inbox-dismissed",
        "inbox-dismissed-collapsed",
        "filter-questions",
        "filter-approvals",
        "filter-pullRequests",
        "filter-actions",
        "review",
        "approval",
        "review-pr",
        "review-action",
        "peek" -> InboxScene(id, remember(longText) { InboxExample(longText) })
        else -> DraftScene(remember(id, longText) { NewWorkExample(id, longText) })
    }
}

private fun threadScene(thread: String?) =
    when (thread) {
        "restart" -> "question"
        "report" -> "approval-chat"
        "chief" -> "chief"
        "warmup" -> "running"
        else -> "chat"
    }

@Composable
private fun DraftScene(example: NewWorkExample) {
    val open = LocalOpenScene.current
    val hosts = example.hosts
    val choices = remember(hosts) { ThreadTriage.fleet(hosts) }
    var target by remember { mutableStateOf(example.options) }
    var recipient by remember { mutableStateOf(example.recipient) }
    var text by remember { mutableStateOf(example.text) }
    var attached by remember {
        mutableStateOf(if (example.id == "new-attached") listOf(reviewNotes) else emptyList())
    }
    var refused by remember { mutableStateOf(example.id == "new-failed") }
    var pending by remember { mutableStateOf(emptyList<QueuedThread>()) }
    var nextStart by remember { mutableIntStateOf(0) }
    var panel by remember { mutableStateOf(example.panel) }
    val destination =
        NewMessageDestination(
            hosts,
            choices,
            hosts.size > 1,
            target,
            recipient?.thread,
            choices.firstOrNull { it.key == recipient },
            connected = !example.offline,
            queuesStart = { example.offline },
            queuesSends = example.offline,
        )
    val close = { open(if (example.offline) "offline-threads" else "threads") }
    ThreadsScene(
        when {
            example.offline -> "offline-threads"
            hosts.size > 1 -> "multi-host"
            example.id == "new-limited" -> "warp-limited"
            else -> "threads"
        }
    )
    destination.NewMessageContent(
        NewMessageEditor(
            text,
            attached,
            Attacher(target = target.host, hasImage = { true }) { source ->
                val file = if (source == AttachmentSource.Files) reviewNotes else samplePastedImage
                attached = (attached + file).distinct()
                refused = false
            },
            hasCreation = true,
            attempted = refused,
            ready = true,
            canSubmit = true,
            starting = false,
            failed = refused,
        ),
        optionsRefused = refused,
        refusal = "This computer has no folder ~/projects/atlas.".takeIf { refused },
        onDismiss = close,
        cancel = close,
        submit = {
            if (example.offline && recipient == null) {
                val start = target.request("queued-${nextStart++}", text, attached)
                pending = pending + QueuedThread(start)
                text = ""
                attached = emptyList()
            } else open(if (example.offline) "offline-chat" else threadScene(recipient?.thread))
        },
        choose = {
            target = it
            refused = false
            panel = null
        },
        select = {
            recipient = it
            refused = false
            panel = null
        },
        onText = {
            text = it
            refused = false
        },
        onRemove = { attached = attached - it },
        draftProblem = {},
        listFolder = { _, path -> example.folder(path) },
        modelPicker = { options, dismiss ->
            SampleModelPicker(
                options.settings,
                dismiss,
                reset = { target = options.withModel(null) },
            ) {
                target = options.withModel(it)
                refused = false
                panel = null
            }
        },
        retryStorage = null,
        pending = pending,
        queuedStart = { row, name ->
            QueuedStart(
                row,
                name,
                busy = false,
                retry = { open("reconnected") },
                discard = { id -> pending = pending.filterNot { it.start.id == id } },
            )
        },
        initialPanel = panel,
    )
}

@Composable
private fun InboxScene(id: String, example: InboxExample) {
    val open = LocalOpenScene.current
    val filter =
        when (id) {
            "filter-questions",
            "empty-questions",
            "peek" -> NeedFilter.Questions
            "filter-approvals",
            "empty-approvals" -> NeedFilter.Approvals
            "filter-pullRequests",
            "empty-reviews" -> NeedFilter.PullRequests
            "filter-actions",
            "empty-actions" -> NeedFilter.Actions
            else -> NeedFilter.All
        }
    var done by remember {
        mutableStateOf(
            when (id) {
                "inbox-empty" -> example.allIds
                "empty-questions" -> setOf("restart-question")
                "empty-approvals" -> setOf("report-approval")
                "empty-reviews" -> setOf("merge")
                "empty-actions" -> setOf("budget")
                "inbox-dismissed",
                "inbox-dismissed-collapsed" -> setOf("report-approval")
                else -> emptySet()
            }
        )
    }
    var dismissed by remember {
        mutableStateOf(
            if (id == "inbox-dismissed" || id == "inbox-dismissed-collapsed") setOf("budget")
            else emptySet()
        )
    }
    val host = remember(example, done) { example.host(done) }
    val needs = remember(example, done, dismissed) { example.needs(done, dismissed) }
    val initial = remember {
        val kind =
            when (id) {
                "review",
                "peek" -> NeedFilter.Questions
                "approval" -> NeedFilter.Approvals
                "review-pr" -> NeedFilter.PullRequests
                "review-action" -> NeedFilter.Actions
                else -> null
            }
        kind?.let { NeedsInbox.of(listOf(host), needs).filtered(it).single() }
    }
    var selected by remember { mutableStateOf(initial?.id?.takeUnless { id == "peek" }) }
    val answers = remember { SampleAnswers() }
    fun jump(key: ThreadKey) = open(threadScene(key.thread))
    fun back() {
        if (selected == null) open("threads") else selected = null
    }
    @Composable
    fun ReviewCard(card: NeedCard, current: Boolean) {
        NeedCardContent(
            card,
            current,
            showHost = false,
            onOpen = { jump(card.threadKey) },
            onLink = { open("pr-detail") },
            onAction = { action ->
                when (action) {
                    is Action.DismissNeed -> dismissed += action.need
                    is Action.RestoreNeed -> dismissed -= action.need
                    is Action.CompleteNeed -> done += action.need
                    else -> error("Unsupported inbox action")
                }
                true
            },
            pullRequest = {
                NeedPullRequestContent(
                    card,
                    example.pr,
                    fresh = true,
                    attempt = null,
                    targetForRow = {
                        PullRequestTarget(example.pr, host.syncGeneration, host.syncGeneration)
                    },
                ) { _, _ ->
                    done += card.need.id
                }
            },
            details = { NeedDetails(card.need) },
        )
    }
    ThreadsScene("threads")
    InboxScaffold(selected != null, ::back, { open("threads") }) {
        QuestionsContent(
            listOf(host),
            needs,
            setOf(host.id),
            ConnectionState.Open,
            selected,
            select = { selected = it },
            onRefresh = {},
            onOpen = ::jump,
            retain = {},
            preview = { key, question, close ->
                InboxPeekContent(
                    host,
                    key,
                    remember(key) { example.transcript(key) },
                    question,
                    onRetry = {},
                    onClose = close,
                    onOpen = { jump(key) },
                )
            },
            review = { row, current ->
                val item = row.item
                when {
                    item == null -> ReviewCard(checkNotNull(row.card), current)
                    item.kind == ItemKind.Question ->
                        SampleQuestion(item, answers) { done += item.id }
                    else -> SampleApproval(item, host.name) { done += item.id }
                }
            },
            dismissed = { row, current -> ReviewCard(row, current) },
            initialFilter = filter,
            initialPeek = initial?.takeIf { id == "peek" },
            initialChipOffset =
                if (filter == NeedFilter.Actions || filter == NeedFilter.PullRequests) Int.MAX_VALUE
                else 0,
            initiallyShowDismissed = id == "inbox-dismissed",
        )
    }
}
