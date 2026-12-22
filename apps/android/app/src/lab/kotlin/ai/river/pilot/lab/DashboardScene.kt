package ai.river.pilot.lab

import ai.river.pilot.AppTab
import ai.river.pilot.kit.Answer
import ai.river.pilot.kit.BriefFilter
import ai.river.pilot.kit.BriefMarks
import ai.river.pilot.kit.BuildAttempt
import ai.river.pilot.kit.DashboardSearch
import ai.river.pilot.kit.DocRef
import ai.river.pilot.kit.DocSegment
import ai.river.pilot.kit.HostDocsState
import ai.river.pilot.kit.HostedPR
import ai.river.pilot.kit.ListedDoc
import ai.river.pilot.kit.MergeAttempt
import ai.river.pilot.kit.MergeMethod
import ai.river.pilot.kit.MergeOutcome
import ai.river.pilot.kit.PlanBuild
import ai.river.pilot.kit.PullRequestCheck
import ai.river.pilot.kit.PullRequestTarget
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.listedDocs
import ai.river.pilot.kit.mergeObstacle
import ai.river.pilot.kit.stage
import ai.river.pilot.lab.fixtures.DashboardFixture
import ai.river.pilot.ui.BriefDetailContent
import ai.river.pilot.ui.Caption
import ai.river.pilot.ui.CheckLogContent
import ai.river.pilot.ui.DashboardActions
import ai.river.pilot.ui.DocsContent
import ai.river.pilot.ui.PRListState
import ai.river.pilot.ui.PlanBuildBar
import ai.river.pilot.ui.PlanDetailContent
import ai.river.pilot.ui.PullRequestDetailContent
import ai.river.pilot.ui.PullRequestsContent
import ai.river.pilot.ui.RichBrief
import ai.river.pilot.ui.SearchContent
import ai.river.pilot.ui.ThreadDocumentsSheet
import ai.river.pilot.ui.readerPageMotion
import ai.river.pilot.ui.rememberTabSearch
import androidx.activity.compose.BackHandler
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import java.time.ZoneOffset

internal fun dashboardReady(id: String): String =
    when (id) {
        "search-recent" -> "search-open"
        "search-loss" -> "search-thread-spike"
        "search-docs" -> "search-thread-restart"
        "search" -> "search-document-brief-spike"
        "search-empty" -> "search-empty"
        "history-empty" -> "history-empty"
        "plans-empty",
        "briefs-empty" -> "docs-empty"
        "briefs-read" -> "brief-empty-Unread"
        "briefs-archived" -> "brief-empty-All"
        "pr-loading" -> "prs-loading"
        "pr-error" -> "prs-error"
        "pr-offline" -> "prs-offline"
        "pr-empty" -> "prs-empty"
        "docs",
        "chat-docs" -> "plan-plan-restart"
        "docs-unsupported" -> "docs-unsupported"
        "docs-retry" -> "docs-error"
        "docs-multiple" -> "sidebar-host"
        "plan" -> "plan-build-caption"
        "plan-idle" -> "plan-build"
        "build-confirm" -> "plan-build-confirm"
        "briefs" -> "preview-brief-restart"
        "briefs-loading" -> "preview-loading-brief-restart"
        "brief-unread" -> "brief-filter-Unread"
        "brief-menu" -> "brief-toggle-archive"
        "brief-archive" -> "brief-empty-Archived"
        "brief" -> "brief-rich"
        "brief-markdown" -> "brief-text"
        "brief-plain" -> "brief-detail"
        "prs" -> "pr-https://github.com/example/training/pull/128"
        "pr-detail" -> "pr-detail"
        "pr-failing" -> "pr-check-0"
        "checks" -> "pr-check-log"
        "check-search" -> "pr-log-match"
        "check-empty" -> "pr-log-no-match"
        "merge-dialog",
        "merge-rebase",
        "merge-commit" -> "pr-merge-cancel"
        else -> error("Unknown dashboard scene: $id")
    }

private val queries =
    mapOf(
        "history-empty" to "",
        "search-recent" to "",
        "search-loss" to "loss",
        "search-docs" to "restart",
        "search" to "shard",
        "search-empty" to "cobalt",
    )
private val methods =
    mapOf(
        "merge-dialog" to MergeMethod.Squash,
        "merge-rebase" to MergeMethod.Rebase,
        "merge-commit" to MergeMethod.Merge,
    )
private val logs =
    mapOf("checks" to "", "check-search" to "warmup", "check-empty" to "no_match_unlikely")

/** Navigation and action results live only for the lifetime of this scene. */
private class DashboardSession(val id: String, fixture: DashboardFixture) {
    private val host = fixture.hosts.first().id
    val segment =
        mutableStateOf(if (id.startsWith("brief")) DocSegment.Briefs else DocSegment.Plans)
    var ownerFilter by mutableStateOf<String?>(null)
    var document by mutableStateOf<DocRef?>(null)
    var pages by mutableStateOf(emptyList<DocRef>())
    var marks by mutableStateOf(emptyMap<String, BriefMarks.Mark>())
    var answer by mutableStateOf<Answer?>(null)
    var builds by mutableStateOf(emptyMap<String, BuildAttempt>())
    var pendingRefresh by mutableStateOf(id == "briefs-loading" || id == "docs-retry")
    var prState by
        mutableStateOf(
            when (id) {
                "pr-loading" -> PRListState.Loading
                "pr-error" -> PRListState.Failed
                "pr-offline" -> PRListState.Offline
                else -> PRListState.Ready
            }
        )
    var pr by
        mutableStateOf(
            when (id) {
                in logs,
                "pr-failing" -> fixture.failing.id
                in methods,
                "pr-detail" -> fixture.ready.id
                else -> null
            }
        )
    var prPages by mutableStateOf(fixture.prs.sortedBy { it.pr.stage }.map { it.id })
    var attempts by mutableStateOf(emptyMap<String, MergeAttempt>())
    var clipboard: String? = null
    var direct = true

    init {
        when (id) {
            "briefs-read",
            "briefs-archived" -> {
                marks =
                    fixture.documents.listedDocs(listOf(host), DocSegment.Briefs).associate { doc ->
                        doc.key to
                            BriefMarks.Mark(
                                doc.card.revision,
                                doc.card.at,
                                archived = id == "briefs-archived",
                            )
                    }
            }
            "plan" -> openPlan(host, "plan-restart", host)
            "plan-idle",
            "build-confirm" -> openPlan(host, "plan-loader", host)
            "brief",
            "brief-markdown",
            "brief-plain" ->
                openBrief(
                    host,
                    if (id == "brief-plain") "brief-spike" else "brief-restart",
                    fixture.documents.listedDocs(listOf(host), DocSegment.Briefs).map { it.ref },
                )
        }
    }

    fun openPlan(source: String, plan: String, owner: String) {
        pages = emptyList()
        document = DocRef(source, plan, owner)
    }

    fun openBrief(source: String, brief: String, order: List<DocRef>) {
        pages = order
        val ref = order.first { it.host == source && it.id == brief }
        document = ref
        val key = "${ref.owner}|${ref.id}"
        marks = marks + (key to mark(key).copy(read = 1.0))
    }

    private fun mark(key: String) = marks[key] ?: BriefMarks.Mark()

    fun toggleRead(doc: ListedDoc) {
        val current = mark(doc.key)
        marks =
            marks +
                (doc.key to
                    current.copy(read = if (current.read == null) doc.card.revision else null))
    }

    fun toggleArchive(doc: ListedDoc) {
        val current = mark(doc.key)
        marks = marks + (doc.key to current.copy(archived = !current.archived))
    }

    fun back() {
        direct = false
        document = null
        pr = null
    }
}

@Composable
internal fun DashboardScene(id: String) {
    val longText = LocalLongText.current
    val fixture =
        remember(longText) {
            DashboardFixture(
                longText,
                multiple = id == "docs-multiple",
                supported = id != "docs-unsupported",
            )
        }
    val session = remember { DashboardSession(id, fixture) }
    val open = LocalOpenScene.current
    val actions =
        DashboardActions(
            openThread = {
                open(
                    when (it.thread) {
                        "restart" -> "question"
                        "report" -> "approval-chat"
                        else -> "chat"
                    }
                )
            },
            openPR = { row ->
                session.prPages =
                    if (id in queries) emptyList()
                    else
                        fixture.prs
                            .filterNot { it.id in session.attempts }
                            .sortedBy { it.pr.stage }
                            .map { it.id }
                session.pr = row.id
            },
            copyLink = { session.clipboard = it },
        )
    val state = rememberSaveableStateHolder()
    val selected = fixture.prs.firstOrNull { it.id == session.pr }
    val document = session.document
    val query = queries[id]
    when {
        document != null -> {
            BackHandler(onBack = session::back)
            if (session.pages.isEmpty()) PlanReader(session, fixture, document, actions)
            else {
                val motion = Modifier.readerPageMotion(session.pages.indexOf(document))
                BriefReader(session, fixture, document, actions, motion)
            }
        }
        query != null ->
            state.SaveableStateProvider("search") {
                val locale = LocalConfiguration.current.locales[0]
                val history = if (id == "history-empty") emptyList() else fixture.history
                val index =
                    remember(fixture, locale, session.attempts) {
                        DashboardSearch(
                            fixture.threads,
                            fixture.prs.filterNot { it.id in session.attempts },
                            history,
                            locale,
                            fixture.documents,
                        )
                    }
                val search = rememberTabSearch(query)
                LabTab(AppTab.Search, search = search) { bottom ->
                    SearchContent(
                        index,
                        fixture.hosts,
                        history,
                        fixture.now,
                        bottom,
                        search.activeQuery,
                        actions,
                        openDocument = { segment, ref ->
                            if (segment == DocSegment.Plans)
                                session.openPlan(ref.host, ref.id, ref.owner)
                            else session.openBrief(ref.host, ref.id, listOf(ref))
                        },
                        onRefresh = {},
                        zone = ZoneOffset.UTC,
                    )
                }
            }
        id == "prs" || id.startsWith("pr-") || id in methods || id in logs ->
            state.SaveableStateProvider("prs") {
                LabTab(AppTab.PullRequests, offline = session.prState == PRListState.Offline) {
                    bottom ->
                    val visible =
                        if (id == "pr-empty" || session.prState != PRListState.Ready) emptyList()
                        else fixture.prs.filterNot { it.id in session.attempts }
                    PullRequestsContent(
                        visible.groupBy { it.pr.stage },
                        actions,
                        bottom,
                        state = session.prState,
                        truncated = false,
                        onRefresh = { session.prState = PRListState.Ready },
                    )
                }
            }
        id == "chat-docs" -> {
            var visible by remember { mutableStateOf(true) }
            ChatScene("chat")
            if (visible)
                ThreadDocumentsSheet({ visible = false }) { DocumentGrid(session, fixture, 16.dp) }
        }
        else ->
            state.SaveableStateProvider("docs") {
                LabTab(
                    AppTab.Docs,
                    fixture.hosts,
                    session.ownerFilter,
                    { session.ownerFilter = it },
                    unreadBriefs =
                        if (id == "briefs-empty" || id == "plans-empty") 0
                        else
                            fixture.documents
                                .listedDocs(fixture.hosts.map { it.id }, DocSegment.Briefs)
                                .count { BriefMarks(session.marks).shows(BriefFilter.Unread, it) },
                ) { bottom ->
                    DocumentGrid(session, fixture, bottom)
                }
            }
    }
    if (selected != null) PullRequestReader(session, fixture, selected, actions)
}

@Composable
private fun DocumentGrid(session: DashboardSession, fixture: DashboardFixture, bottom: Dp) {
    val id = session.id
    val host = fixture.hosts.first().id
    val docs =
        when {
            id == "plans-empty" || id == "briefs-empty" ->
                mapOf(
                    host to
                        HostDocsState(
                            loaded = true,
                            listedGeneration = fixture.hosts.first().syncGeneration,
                        )
                )
            id == "docs-unsupported" -> emptyMap()
            id == "docs-retry" && session.pendingRefresh ->
                mapOf(host to HostDocsState(error = "unavailable"))
            id == "briefs-loading" && session.pendingRefresh ->
                mapOf(host to fixture.documents.getValue(host).copy(previews = emptyMap()))
            else -> fixture.documents
        }
    DocsContent(
        bottomClearance = bottom,
        hostId = host.takeIf { id == "chat-docs" },
        ownerFilter = session.ownerFilter,
        known = fixture.hosts,
        ready = fixture.hosts.filter { it.snapshot?.capabilities?.documents == true },
        docsByHost = docs,
        marks = BriefMarks(session.marks),
        segmentState = session.segment,
        onRefresh = { session.pendingRefresh = false },
        onRetry = { session.pendingRefresh = false },
        toggleRead = session::toggleRead,
        toggleArchive = session::toggleArchive,
        openBrief = session::openBrief,
        openPlan = session::openPlan,
        initialFilter =
            when (id) {
                "brief-menu",
                "briefs-read",
                "brief-unread" -> BriefFilter.Unread
                "brief-archive" -> BriefFilter.Archived
                else -> BriefFilter.All
            },
        initialMenu = "$host|brief-restart".takeIf { id == "brief-menu" && session.direct },
    )
}

@Composable
private fun PlanReader(
    session: DashboardSession,
    fixture: DashboardFixture,
    ref: DocRef,
    actions: DashboardActions,
) {
    val host = fixture.hosts.first { it.id == ref.owner }
    val plan = fixture.plans.getValue(ref.id)
    val attempt = session.builds[ref.id]
    val block = plan.buildBlock(host)
    val target =
        PlanBuild(
            ThreadKey(ref.owner, checkNotNull(plan.threadId)),
            plan.id,
            checkNotNull(plan.revision),
            host.syncGeneration,
        )
    PlanDetailContent(
        detail = plan,
        hostId = ref.host,
        hosts = fixture.hosts,
        plans = fixture.documents.getValue(ref.host).plans,
        onBack = session::back,
        openThread = actions.openThread,
    ) {
        PlanBuildBar(
            plan,
            target.takeIf { block == null && attempt == null },
            attempt,
            host.name,
            ready = true,
            capable = true,
            refreshing = false,
            building = attempt != null,
            block = block,
            onReload = {},
            ownerTitle = { host.thread(it.thread)?.title },
            onBuild = {
                session.builds =
                    session.builds + (ref.id to BuildAttempt(it, BuildAttempt.Status.Accepted))
            },
            initiallyConfirming = session.direct && session.id == "build-confirm",
        )
    }
}

@Composable
private fun BriefReader(
    session: DashboardSession,
    fixture: DashboardFixture,
    ref: DocRef,
    actions: DashboardActions,
    modifier: Modifier,
) {
    val brief = fixture.briefs.getValue(ref.id)
    // The Android rich renderer is native Compose. Use the same bounded parser in Studio and
    // on-device.
    val rich = remember(brief.html) { RichBrief(brief.html) }
    BriefDetailContent(
        detail = brief,
        ref = ref,
        saveBody = { content -> key(ref) { content() } },
        modifier = modifier,
        hosts = fixture.hosts,
        briefs = fixture.documents.getValue(ref.host).briefs,
        pageIndex = session.pages.indexOf(ref),
        pageCount = session.pages.size,
        onPage = { index ->
            val next = session.pages[index]
            session.openBrief(next.host, next.id, session.pages)
        },
        onBack = session::back,
        openThread = actions.openThread,
        body = {
            rich.Content(it.text, preferMarkdown = session.direct && session.id == "brief-markdown")
        },
        questions = { detail, _ ->
            if (detail.threadId == fixture.question.threadId) {
                val answer = session.answer
                if (answer == null) SampleQuestion(fixture.question) { session.answer = it }
                else Caption(answer.label.ifBlank { "Dismissed" })
            }
        },
    )
}

@Composable
private fun PullRequestReader(
    session: DashboardSession,
    fixture: DashboardFixture,
    row: HostedPR,
    actions: DashboardActions,
) {
    val initialQuery = logs[session.id].takeIf { session.direct }
    val pages = session.prPages
    PullRequestDetailContent(
        row = row,
        pageIndex = pages.indexOf(row.id),
        pageCount = pages.size,
        onPage = {
            session.direct = false
            session.pr = pages[it]
        },
        ownerName = fixture.hosts.first().name,
        target = PullRequestTarget(row, 1, 1),
        obstacle = row.pr.mergeObstacle,
        attempt = session.attempts[row.id],
        initialMethod = methods[session.id].takeIf { session.direct },
        initialCheck =
            row.pr.checkDetails?.firstOrNull {
                initialQuery != null && it.result == PullRequestCheck.Result.Failed
            },
        logContent = { _, check ->
            CheckLogContent(
                fixture.log,
                check.name,
                initialQuery.orEmpty(),
                initialMatch = if (session.id == "check-search") 1 else 0,
            ) { _, text, _ ->
                session.clipboard = text
            }
        },
        dismiss = session::back,
        openThread = { actions.openThread(row.threadKey) },
        onMerge = { target, _ ->
            session.attempts =
                session.attempts +
                    (target.row.id to
                        MergeAttempt(target.row, pending = false, outcome = MergeOutcome.Merged))
        },
        copyText = { _, text, _ -> session.clipboard = text },
    )
}
