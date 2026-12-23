package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DashboardSearch
import ai.river.pilot.kit.DocRef
import ai.river.pilot.kit.DocSegment
import ai.river.pilot.kit.HostDocsState
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.SearchDocument
import ai.river.pilot.kit.searchFolder
import ai.river.pilot.kit.HostedHistory
import ai.river.pilot.kit.HostedPR
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.PullRequestStage
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.stage
import ai.river.pilot.kit.ThreadMark
import androidx.compose.foundation.clickable
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.stateDescription
import java.time.Instant
import java.util.Locale
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.key
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

private fun dashboardPadding(bottom: Dp) = PaddingValues(start = RiverPilotMetrics.pageMargin, top = 8.dp, end = RiverPilotMetrics.pageMargin, bottom = bottom)

private fun LazyListScope.dashboardAvailability(
    hosts: List<HostState>,
    loaded: Set<String>,
    errors: Set<String>,
    connection: ConnectionState,
    retry: () -> Unit,
) {
    if (hosts.isEmpty()) item { Text(stringResource(R.string.inbox_no_hosts), style = MaterialTheme.typography.bodySmall) }
    items(hosts.filter { connection != ConnectionState.Open || it.id !in loaded || it.id in errors }, key = { "availability/${it.id}" }) { host ->
        val failed = host.id in errors || host.error != null
        val note = when {
            host.snapshot != null && host.snapshot?.capabilities?.dashboard != true ->
                stringResource(R.string.dashboard_update_mac, host.name)
            !host.online || connection != ConnectionState.Open -> stringResource(R.string.inbox_host_offline, host.name)
            failed -> stringResource(R.string.dashboard_refresh_failed, host.name)
            else -> stringResource(R.string.dashboard_loading, host.name)
        }
        Column {
            Text(note, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            if (failed && host.online && connection == ConnectionState.Open) TextButton(onClick = retry) { Text(stringResource(R.string.inbox_retry)) }
        }
    }
}

/** A refresh can fail or recover without changing any cached PR fields. */
@Composable
internal fun AppModel.dashboardRows(): List<HostedPR> {
    val hosts by store.hosts.collectAsStateWithLifecycle()
    val snapshots by dashboard.snapshots.collectAsStateWithLifecycle()
    val generations by dashboard.currentGenerations.collectAsStateWithLifecycle()
    val errors by dashboard.errors.collectAsStateWithLifecycle()
    return remember(hosts, snapshots, generations, errors) { dashboard.pullRequests(store) }
}

internal enum class PRListState { Ready, Loading, Failed, Offline, Availability }

internal fun currentDashboards(hosts: List<HostState>, boards: Set<String>, generations: Map<String, Int>): Set<String> =
    hosts.mapNotNullTo(mutableSetOf()) { host ->
        host.id.takeIf { host.hasCurrentSnapshot && it in boards && generations[it] == host.syncGeneration }
    }

/** A cached empty list is not evidence that no PRs are open. */
internal fun prListState(hosts: List<HostState>, current: Set<String>, errors: Set<String>, connection: ConnectionState): PRListState = when {
    hosts.isEmpty() -> PRListState.Availability
    connection == ConnectionState.Connecting -> PRListState.Loading
    connection is ConnectionState.Offline || hosts.none { it.online } -> PRListState.Offline
    hosts.any { it.snapshot != null && it.snapshot?.capabilities?.dashboard != true } -> PRListState.Availability
    hosts.all { it.id in errors || it.error != null } -> PRListState.Failed
    hosts.any { !it.online || it.id in errors || it.error != null } -> PRListState.Availability
    hosts.any { it.id !in current } -> PRListState.Loading
    else -> PRListState.Ready
}

@Composable
fun PullRequestsScreen(model: AppModel, bottomClearance: Dp, owner: String?) {
    val computers = rememberThreadComputers(model)
    val hosts = computers.entries.filter { owner == null || it.id == owner }
    val boards by model.dashboard.snapshots.collectAsStateWithLifecycle()
    val errors by model.dashboard.errors.collectAsStateWithLifecycle()
    val connection = computers.connection
    val generations by model.dashboard.currentGenerations.collectAsStateWithLifecycle()
    val current = currentDashboards(hosts, boards.keys, generations)
    val state = prListState(hosts, current, errors.keys, connection)

    val rows = model.dashboardRows()
    val groups = remember(rows, owner) { rows.filter { owner == null || it.threadKey.host == owner }.groupBy { it.pr.stage } }
    val scope = rememberCoroutineScope()
    fun retry() {
        if (state == PRListState.Offline) model.reconnect(owner)
        model.store.resync()
        scope.launch { model.dashboard.refresh(model.store) }
    }
    PullRequestsContent(
        groups, dashboardActions(model, groups), bottomClearance, state,
        truncated = boards.any { (id, board) -> (owner == null || id == owner) && (board.totalPRs > board.prs.size || board.truncated) },
        onRefresh = { scope.launch { model.dashboard.refresh(model.store) } },
        onRetry = ::retry,
    ) {
        dashboardAvailability(hosts, current, errors.keys, connection, ::retry)
    }
}

@Composable
internal fun PullRequestsContent(
    groups: Map<PullRequestStage, List<HostedPR>>,
    actions: DashboardActions,
    bottomClearance: Dp,
    state: PRListState,
    truncated: Boolean,
    onRefresh: () -> Unit,
    onRetry: () -> Unit = onRefresh,
    availability: LazyListScope.() -> Unit = {},
) {
    val empty = groups.values.all { it.isEmpty() }
    Refreshable(onRefresh) {
        LazyColumn(Modifier.fillMaxSize(), contentPadding = dashboardPadding(bottomClearance),
            verticalArrangement = if (empty && state != PRListState.Availability) EmptyPageArrangement else Arrangement.Top) {
            if (!empty) item { PullRequestSummary(groups.mapValues { it.value.size }) }
            if (!empty || state == PRListState.Availability) availability()
            else item {
                when (state) {
                    PRListState.Loading -> LoadingPage(stringResource(R.string.prs_loading), Modifier.testTag("prs-loading"))
                    PRListState.Failed -> EmptyPage(EmptyArt.Retry, stringResource(R.string.prs_unavailable), Modifier.testTag("prs-error"), compact = true, retry = onRetry)
                    PRListState.Offline -> EmptyPage(EmptyArt.Offline, stringResource(R.string.threads_offline), Modifier.testTag("prs-offline"), compact = true, retry = onRetry)
                    PRListState.Ready -> if (!truncated) EmptyPage(EmptyArt.PullRequests, stringResource(R.string.prs_empty), Modifier.testTag("prs-empty"), stringResource(R.string.prs_empty_detail))
                    PRListState.Availability -> Unit
                }
            }
            for (stage in PullRequestStage.entries) {
                val rows = groups[stage].orEmpty()
                if (rows.isNotEmpty()) {
                    item(key = stage.name) { DashboardSectionLabel(stage.localizedTitle(), stringResource(R.string.dashboard_count, rows.size)) }
                    itemsIndexed(rows, key = { _, row -> row.id }) { index, row ->
                        PullRequestRow(actions, row, card = stage == PullRequestStage.Ready, first = index == 0, last = index == rows.lastIndex)
                    }
                    item { Spacer(Modifier.height(30.dp)) }
                }
            }
            if (truncated && (!empty || state == PRListState.Ready)) {
                item { Text(stringResource(R.string.search_recent_prs), style = MaterialTheme.typography.bodySmall) }
            }
        }
    }
}

@Composable
internal fun LibraryHeading(title: String, modifier: Modifier = Modifier) {
    Text(
        title,
        modifier.padding(top = 2.dp, bottom = 10.dp).semantics { heading() },
        style = MaterialTheme.typography.headlineLarge,
        color = RiverPilotPalette.ink,
    )
}

@Composable
fun SearchScreen(
    model: AppModel,
    threads: List<ThreadRow>,
    bottomClearance: Dp,
    cachedIndex: DashboardSearch? = null,
    onIndexReady: (DashboardSearch) -> Unit = {},
    owner: String? = null,
    query: String,
) {
    val computers = rememberThreadComputers(model)
    val hosts = computers.entries.filter { owner == null || it.id == owner }
    val boards by model.dashboard.snapshots.collectAsStateWithLifecycle()
    val errors by model.dashboard.errors.collectAsStateWithLifecycle()
    val connection = computers.connection
    val docs by model.docs.hosts.collectAsStateWithLifecycle()
    // A linked computer can supply the only copy of another computer's document.
    val documentHosts = computers.hosts.filter { it.snapshot?.capabilities?.documents == true }
    val ready = documentHosts.filter {
        it.hasCurrentSnapshot && it.id in computers.liveHosts
    }
    // Search can be the first tab to ask for documents. Never fetch bodies or wait on another host.
    for (host in ready) key(host.id) {
        LaunchedEffect(model, host.syncGeneration) { model.docs.refresh(model.store, host.id) }
    }
    val documents = remember(documentHosts, ready, docs) {
        documentHosts.associate { host ->
            val state = docs[host.id]
            val current = host in ready && state?.listedGeneration == host.syncGeneration
            host.id to HostDocsState(plans = state?.plans.orEmpty(), briefs = state?.briefs.orEmpty(),
                loaded = current && state?.error == null)
        }
    }
    val failedDocuments = ready.filter { docs[it.id]?.error != null }
    val loadingDocuments = ready.any { documents[it.id]?.loaded != true && docs[it.id]?.error == null }
    val generations by model.dashboard.currentGenerations.collectAsStateWithLifecycle()
    val current = currentDashboards(hosts, boards.keys, generations)
    val dashboardReady = prListState(hosts, current, errors.keys, connection) == PRListState.Ready

    val locale = LocalConfiguration.current.locales[0]
    val prs = model.dashboardRows()
    val history = remember(computers.hosts, boards, owner) {
        HostedHistory.merged(computers.hosts.flatMap { host ->
            model.dashboard.snapshot(host, model.store)?.history.orEmpty().map { HostedHistory(host.id, it) }
        }).filter { owner == null || it.key.host == owner }
    }
    val index by key(owner) {
        val seed = cachedIndex?.takeIf { it.matchesScope(owner, documents) }
        produceState<DashboardSearch?>(seed, threads, prs, history, locale, documents) {
            val built = withContext(Dispatchers.Default) {
                DashboardSearch(threads, prs, history, locale, documents, ownerFilter = owner)
            }
            value = built
            onIndexReady(built)
        }
    }
    val now by produceState(Instant.now()) {
        while (true) { value = Instant.now(); kotlinx.coroutines.delay(60_000) }
    }
    val scope = rememberCoroutineScope()
    SearchContent(
        // Don't show a cached document from a forgotten computer while rebuilding the index.
        index = index?.takeIf { it.matchesScope(owner, documents) },
        hosts = hosts, history = history, now = now,
        bottomClearance = bottomClearance, query = query,
        actions = dashboardActions(model),
        openDocument = { segment, ref ->
            if (segment == DocSegment.Plans) model.openPlan(ref.host, ref.id, ref.owner)
            else model.openBrief(ref.host, ref.id, listOf(ref))
        },
        onRefresh = {
            scope.launch { model.dashboard.refresh(model.store) }
            for (host in ready) scope.launch { model.docs.refresh(model.store, host.id) }
        },
        dashboardReady = dashboardReady, loadingDocuments = loadingDocuments,
        documentError = failedDocuments.isNotEmpty(),
        silentSince = computers.silentSince,
        liveHosts = computers.liveHosts,
        truncated = boards.any { (id, board) -> (owner == null || id == owner) && (board.moreHistory || board.truncated) },
    ) {
        dashboardAvailability(hosts, current, errors.keys, connection) {
            model.store.resync()
            scope.launch { model.dashboard.refresh(model.store) }
        }
        items(failedDocuments, key = { "document-error/${it.id}" }) { host ->
            TextButton(
                onClick = { scope.launch { model.docs.refresh(model.store, host.id) } },
                modifier = Modifier.testTag("search-retry-docs/${host.id}"),
            ) { Text(stringResource(R.string.search_retry_documents, host.name)) }
        }
    }
}

@Composable
internal fun SearchContent(
    index: DashboardSearch?,
    hosts: List<HostState>,
    history: List<HostedHistory>,
    now: Instant,
    bottomClearance: Dp,
    query: String,
    actions: DashboardActions,
    openDocument: (DocSegment, DocRef) -> Unit,
    onRefresh: () -> Unit,
    zone: ZoneId = ZoneId.systemDefault(),
    dashboardReady: Boolean = true,
    loadingDocuments: Boolean = false,
    documentError: Boolean = false,
    truncated: Boolean = false,
    silentSince: Map<String, String> = emptyMap(),
    liveHosts: Set<String> = hosts.filter { it.hasCurrentSnapshot }.map { it.id }.toSet(),
    availability: LazyListScope.() -> Unit = {},
) {
    val results = remember(index, query) { index?.matches(query) }
    val querying = query.isNotBlank()
    val locale = LocalConfiguration.current.locales[0]
    val dayFormat = remember(locale) { DateTimeFormatter.ofPattern(android.text.format.DateFormat.getBestDateTimePattern(locale, "EEEEddMMM"), locale) }
    val days = remember(history, zone) { HostedHistory.byDay(history, zone) }
    val dismissOnScroll = rememberDismissKeyboardOnScroll()
    val recent = rememberLazyListState()
    // A new query starts at the first match. Returning from a result keeps the scroll position.
    val matches = key(query) { rememberLazyListState() }
    val empty = dashboardReady && !documentError && if (querying) results?.count == 0 else history.isEmpty() && !truncated
    Refreshable(onRefresh) {
        LazyColumn(Modifier.fillMaxSize().nestedScroll(dismissOnScroll), state = if (querying) matches else recent, contentPadding = dashboardPadding(bottomClearance),
            verticalArrangement = if (empty) EmptyPageArrangement else Arrangement.Top) {
            if (querying && results != null && results.count > 0) item(key = "search-results") {
                LibraryHeading(
                    pluralStringResource(R.plurals.search_results, results.count, results.count),
                    Modifier.testTag("search-results"),
                )
            }
            availability()
            if (querying) {
                if (results != null) {
                    if (empty) item {
                        if (loadingDocuments) LoadingPage(stringResource(R.string.docs_loading), Modifier.testTag("search-loading"))
                        else EmptyPage(EmptyArt.Search, stringResource(R.string.search_no_matches), Modifier.testTag("search-empty"), stringResource(R.string.search_no_matches_detail), compact = true)
                    }
                    if (results.threads.isNotEmpty()) {
                        item { DashboardSectionLabel(stringResource(R.string.tab_threads), stringResource(R.string.dashboard_count, results.threads.size)) }
                        itemsIndexed(results.threads, key = { _, row -> "thread/${row.id}" }) { i, row ->
                            val mark = row.displayMark(silentSince[row.hostId], row.hostId in liveHosts)
                            SearchRow(
                                row.thread.title.ifBlank { stringResource(R.string.search_untitled) },
                                listOfNotNull(
                                    row.hostName.takeIf { hosts.size > 1 },
                                    row.warpName,
                                    row.searchFolder?.takeUnless { it == row.warpName },
                                    if (mark == ThreadMark.Cached) mark.localizedLabel()
                                    else row.activity ?: stringResource(R.string.search_backlog).takeIf { row.thread.placement == Placement.Backlog },
                                ).joinToString(" · "),
                                first = i == 0, mark = mark, unread = row.thread.unread,
                                modifier = Modifier.testTag("search-thread-${row.thread.id}"),
                            ) { actions.openThread(row.key) }
                        }
                        item { Spacer(Modifier.height(28.dp)) }
                    }
                    documentRows(openDocument, results.briefs, DocSegment.Briefs, hosts)
                    documentRows(openDocument, results.plans, DocSegment.Plans, hosts)
                    if (results.pullRequests.isNotEmpty()) {
                        item { DashboardSectionLabel(stringResource(R.string.tab_pull_requests), stringResource(R.string.dashboard_count, results.pullRequests.size)) }
                        itemsIndexed(results.pullRequests, key = { _, row -> "pr/${row.id}" }) { i, row -> PullRequestRow(actions, row, first = i == 0) }
                        item { Spacer(Modifier.height(28.dp)) }
                    }
                    if (results.results.isNotEmpty()) {
                        item { DashboardSectionLabel(stringResource(R.string.search_results_title), stringResource(R.string.dashboard_count, results.results.size)) }
                        historyRows(actions, results.results, now, locale, zone)
                        item { Spacer(Modifier.height(28.dp)) }
                    }
                }
            } else {
                if (empty) item {
                    EmptyPage(EmptyArt.History, stringResource(R.string.search_no_results), Modifier.testTag("history-empty"), stringResource(R.string.search_no_results_detail))
                }
                val today = now.atZone(zone).toLocalDate()
                for ((day, entries) in days) {
                    item(key = "day/$day") {
                        val title = when (day) {
                            null -> stringResource(R.string.search_date_unavailable)
                            today -> stringResource(R.string.search_today)
                            today.minusDays(1) -> stringResource(R.string.search_yesterday)
                            else -> day.format(DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).withLocale(locale))
                        }
                        DashboardSectionLabel(title, day?.format(dayFormat))
                    }
                    historyRows(actions, entries, now, locale, zone)
                    item { Spacer(Modifier.height(26.dp)) }
                }
                if (truncated) {
                    item { Text(stringResource(R.string.search_history_detail), style = MaterialTheme.typography.bodySmall) }
                }
            }
        }
    }
}

private fun LazyListScope.documentRows(openDocument: (DocSegment, DocRef) -> Unit, rows: List<SearchDocument>, segment: DocSegment, hosts: List<HostState>) {
    if (rows.isEmpty()) return
    val plans = segment == DocSegment.Plans
    item {
        DashboardSectionLabel(stringResource(if (plans) R.string.docs_plans else R.string.docs_briefs), stringResource(R.string.dashboard_count, rows.size))
    }
    itemsIndexed(rows, key = { _, row -> "$segment/${row.ownerId}/${row.card.id}" }) { index, row ->
        val card = row.card
        val source = hosts.firstOrNull { it.id == row.ownerId }?.name?.takeIf { hosts.size > 1 }
        SearchRow(
            card.title.ifBlank { stringResource(R.string.search_untitled) },
            listOfNotNull(source, card.thread?.takeIf { it.isNotBlank() }).joinToString(" · "),
            first = index == 0, stamp = messageAge(card.at, sidebar = true), snippet = row.snippet,
            modifier = Modifier.testTag("search-document-${card.id}"),
        ) {
            openDocument(segment, DocRef(row.hostId, card.id, row.ownerId))
        }
    }
    item { Spacer(Modifier.height(28.dp)) }
}

private fun LazyListScope.historyRows(actions: DashboardActions, rows: List<HostedHistory>, now: Instant, locale: Locale, zone: ZoneId) {
    itemsIndexed(rows, key = { _, row -> "result/${row.id}" }) { i, row ->
        val stamp = row.instant?.let { time ->
            val minutes = (now.epochSecond - time.epochSecond) / 60
            val local = time.atZone(zone)
            when {
                minutes < 1 -> stringResource(R.string.time_now)
                minutes < 60 -> pluralStringResource(R.plurals.time_short_minutes, minutes.toInt(), minutes)
                local.toLocalDate() == now.atZone(zone).toLocalDate() -> local.format(DateTimeFormatter.ofLocalizedTime(FormatStyle.SHORT).withLocale(locale))
                minutes < 6 * 24 * 60 -> local.format(DateTimeFormatter.ofPattern("EEE", locale))
                else -> local.format(DateTimeFormatter.ofPattern(android.text.format.DateFormat.getBestDateTimePattern(locale, "MMMd"), locale))
            }
        }
        SearchRow(row.entry.threadTitle.ifBlank { stringResource(R.string.search_untitled) }, row.entry.text, first = i == 0, stamp = stamp, history = true) { actions.openThread(row.key) }
    }
}

@Composable
private fun SearchRow(
    title: String, detail: String, first: Boolean, modifier: Modifier = Modifier, mark: ThreadMark? = null, unread: Boolean = false,
    stamp: String? = null, snippet: String? = null, history: Boolean = false, onClick: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val status = mark?.localizedLabel()?.let { label ->
        if (unread && mark != ThreadMark.Unread) stringResource(R.string.dashboard_also_unread, label) else label
    }
    Column {
        if (!first) HorizontalDivider(Modifier.padding(start = 26.dp), thickness = 0.5.dp, color = colors.outlineVariant)
        Row(modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).heightIn(min = RiverPilotMetrics.touchTarget)
            .semantics { if (status != null) stateDescription = status }
            .padding(horizontal = 2.dp, vertical = 12.dp), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            StateMark(mark ?: ThreadMark.Quiet, Modifier.padding(top = 2.dp), unread = unread)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(if (history) 4.dp else 2.dp)) {
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text(title, Modifier.weight(1f), style = MaterialTheme.typography.bodyLarge,
                        fontWeight = if (unread) FontWeight.SemiBold else FontWeight.Normal,
                        maxLines = if (history) 1 else 2, overflow = TextOverflow.Ellipsis)
                    if (stamp != null) Text(stamp, style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
                }
                if (history) HistoryPreview(detail) else if (detail.isNotEmpty()) Text(detail, style = MaterialTheme.typography.bodySmall,
                    color = colors.onSurfaceVariant, maxLines = 2, overflow = TextOverflow.Ellipsis)
                if (snippet != null) Text(snippet, style = MaterialTheme.typography.bodySmall,
                    color = colors.onSurfaceVariant, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
            if (mark != null) Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, Modifier.size(18.dp), tint = colors.onSurfaceVariant)
        }
    }
}

@Composable
internal fun PullRequestStage.localizedTitle(): String = stringResource(when (this) {
    PullRequestStage.Ready -> R.string.dashboard_stage_ready
    PullRequestStage.Blocked -> R.string.dashboard_stage_blocked
    PullRequestStage.InFlight -> R.string.dashboard_stage_in_flight
})

@Composable
internal fun ThreadMark.localizedLabel(): String = stringResource(when (this) {
    ThreadMark.Waiting -> R.string.thread_mark_waiting
    ThreadMark.Failed -> R.string.thread_mark_failed
    ThreadMark.Disconnected -> R.string.thread_mark_disconnected
    ThreadMark.Delegating -> R.string.thread_mark_delegating
    ThreadMark.Stopped -> R.string.thread_mark_stopped
    ThreadMark.Running -> R.string.work_title
    ThreadMark.Unread -> R.string.thread_mark_unread
    ThreadMark.Quiet -> R.string.thread_mark_idle
    ThreadMark.Cached -> R.string.connection_offline
    ThreadMark.Sleeping -> R.string.thread_mark_sleeping
    ThreadMark.Armed -> R.string.thread_mark_armed
    ThreadMark.Cooldown -> R.string.thread_mark_cooldown
    ThreadMark.Paused -> R.string.thread_mark_paused
    ThreadMark.Silent -> R.string.thread_mark_silent
    ThreadMark.OpenTask -> R.string.thread_mark_open_task
    ThreadMark.Review -> R.string.thread_mark_review
    ThreadMark.Ready -> R.string.thread_mark_ready
    ThreadMark.Blocked -> R.string.thread_mark_blocked
    ThreadMark.Draft -> R.string.thread_mark_draft
    ThreadMark.WorkLeft -> R.string.thread_mark_work_left
})
