package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DashboardSearch
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.HostedHistory
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.PullRequestStage
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.stage
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.mark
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
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.input.ImeAction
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
    items(hosts.filter { it.id !in loaded || it.id in errors }, key = { "availability/${it.id}" }) { host ->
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

@Composable
fun PullRequestsScreen(model: AppModel, bottomClearance: Dp, onHeaderScrolled: (Boolean) -> Unit) {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val boards by model.dashboard.snapshots.collectAsStateWithLifecycle()
    val errors by model.dashboard.errors.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val loaded = hosts.isNotEmpty() && hosts.all { it.id in boards && it.id !in errors }

    val groups = remember(hosts, boards) { model.dashboard.pullRequests(model.store).groupBy { it.pr.stage } }
    val scope = rememberCoroutineScope()
    Refreshable(onRefresh = { scope.launch { model.dashboard.refresh(model.store) } }) {
        LazyColumn(Modifier.fillMaxSize(), state = rememberRootListState(onHeaderScrolled), contentPadding = dashboardPadding(bottomClearance)) {
            item { PullRequestSummary(groups.mapValues { it.value.size }, loaded) }
            dashboardAvailability(hosts, boards.keys, errors.keys, connection) {
                model.store.resync()
                scope.launch { model.dashboard.refresh(model.store) }
            }
            for (stage in PullRequestStage.entries) {
                val rows = groups[stage].orEmpty()
                if (rows.isNotEmpty()) {
                    item(key = stage.name) { DashboardSectionLabel(stage.localizedTitle(), stringResource(R.string.dashboard_count, rows.size)) }
                    itemsIndexed(rows, key = { _, row -> row.id }) { index, row ->
                        PullRequestRow(model, row, card = stage == PullRequestStage.Ready, first = index == 0, last = index == rows.lastIndex)
                    }
                    item { Spacer(Modifier.height(30.dp)) }
                }
            }
            if (boards.values.any { it.totalPRs > it.prs.size || it.truncated }) {
                item { Text(stringResource(R.string.search_recent_prs), style = MaterialTheme.typography.bodySmall) }
            }
        }
    }
}

@Composable
fun SearchScreen(
    model: AppModel,
    threads: List<ThreadRow>,
    bottomClearance: Dp,
    cachedIndex: DashboardSearch? = null,
    onIndexReady: (DashboardSearch) -> Unit = {},
    onHeaderScrolled: (Boolean) -> Unit,
) {
    var query by rememberSaveable { mutableStateOf("") }
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val boards by model.dashboard.snapshots.collectAsStateWithLifecycle()
    val errors by model.dashboard.errors.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val anyDashboardLoading =
        hosts.any { host ->
            connection == ConnectionState.Open &&
                host.online &&
                host.snapshot?.capabilities?.dashboard == true &&
                host.id !in boards &&
                host.id !in errors
        }

    val locale = LocalConfiguration.current.locales[0]
    val prs = remember(hosts, boards) { model.dashboard.pullRequests(model.store) }
    val history = remember(hosts, boards) {
        HostedHistory.merged(hosts.flatMap { host ->
            model.dashboard.snapshot(host, model.store)?.history.orEmpty().map { HostedHistory(host.id, it) }
        })
    }
    val index by produceState<DashboardSearch?>(cachedIndex, threads, prs, history, locale) {
        val built = withContext(Dispatchers.Default) { DashboardSearch(threads, prs, history, locale) }
        value = built
        onIndexReady(built)
    }
    val results = remember(index, query) { index?.matches(query) }
    val querying = query.isNotBlank()
    val zone = ZoneId.systemDefault()
    val now by produceState(java.time.Instant.now()) {
        while (true) { value = java.time.Instant.now(); kotlinx.coroutines.delay(60_000) }
    }
    val dayFormat = remember(locale) { DateTimeFormatter.ofPattern(android.text.format.DateFormat.getBestDateTimePattern(locale, "EEEEddMMM"), locale) }
    val days = remember(history, zone) { HostedHistory.byDay(history, zone) }
    val scope = rememberCoroutineScope()
    val dismissOnScroll = rememberDismissKeyboardOnScroll()
    Refreshable(onRefresh = { scope.launch { model.dashboard.refresh(model.store) } }) {
        LazyColumn(Modifier.fillMaxSize().nestedScroll(dismissOnScroll), state = rememberRootListState(onHeaderScrolled), contentPadding = dashboardPadding(bottomClearance)) {
            item {
                Column(Modifier.padding(bottom = 22.dp)) {
                    SmallLabel(stringResource(R.string.tab_search), Modifier.padding(bottom = 6.dp))
                    val count = results?.count
                    Text(if (querying && count != null) pluralStringResource(R.plurals.search_results, count, count) else stringResource(R.string.tab_search),
                        Modifier.semantics { heading() }, style = MaterialTheme.typography.headlineLarge)
                    if (!querying) Text(stringResource(R.string.search_detail), Modifier.padding(top = 4.dp),
                        style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
            }
            item {
                RiverPilotTextField(
                    value = query, onValueChange = { query = it },
                    placeholder = stringResource(R.string.tab_search), filled = true, modifier = Modifier.fillMaxWidth().padding(bottom = 26.dp).testTag("search-field"),
                    leadingIcon = { Icon(Icons.Filled.Search, contentDescription = null, modifier = Modifier.size(20.dp)) },
                    trailingIcon = if (query.isEmpty()) null else {
                        { IconButton(onClick = { query = "" }) { Icon(Icons.Filled.Close, contentDescription = stringResource(R.string.search_clear), modifier = Modifier.size(18.dp)) } }
                    },
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                )
            }
            dashboardAvailability(hosts, boards.keys, errors.keys, connection) {
                model.store.resync()
                scope.launch { model.dashboard.refresh(model.store) }
            }
            if (querying) {
                if (results != null) {
                    if (results.count == 0 && !anyDashboardLoading) item { Unavailable(stringResource(R.string.search_no_matches)) }
                    if (results.threads.isNotEmpty()) {
                        item { DashboardSectionLabel(stringResource(R.string.tab_threads), stringResource(R.string.dashboard_count, results.threads.size)) }
                        itemsIndexed(results.threads, key = { _, row -> "thread/${row.id}" }) { i, row ->
                            SearchRow(
                                row.thread.title.ifBlank { stringResource(R.string.search_untitled) },
                                listOfNotNull(
                                    row.hostName.takeIf { hosts.size > 1 },
                                    row.warpName,
                                    row.activity ?: stringResource(R.string.search_backlog).takeIf { row.thread.placement == Placement.Backlog },
                                ).joinToString(" · "),
                                first = i == 0, mark = row.mark, unread = row.thread.unread,
                            ) { model.open(row.key) }
                        }
                        item { Spacer(Modifier.height(28.dp)) }
                    }
                    if (results.pullRequests.isNotEmpty()) {
                        item { DashboardSectionLabel(stringResource(R.string.tab_pull_requests), stringResource(R.string.dashboard_count, results.pullRequests.size)) }
                        itemsIndexed(results.pullRequests, key = { _, row -> "pr/${row.id}" }) { i, row -> PullRequestRow(model, row, first = i == 0) }
                        item { Spacer(Modifier.height(28.dp)) }
                    }
                    if (results.results.isNotEmpty()) {
                        item { DashboardSectionLabel(stringResource(R.string.search_results_title), stringResource(R.string.dashboard_count, results.results.size)) }
                        historyRows(model, results.results, now, locale, zone)
                        item { Spacer(Modifier.height(28.dp)) }
                    }
                }
            } else {
                if (history.isEmpty() && !anyDashboardLoading) item {
                    Unavailable(stringResource(R.string.search_no_results), description = stringResource(R.string.search_no_results_detail))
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
                    historyRows(model, entries, now, locale, zone)
                    item { Spacer(Modifier.height(26.dp)) }
                }
                if (boards.values.any { it.moreHistory || it.truncated }) {
                    item { Text(stringResource(R.string.search_history_detail), style = MaterialTheme.typography.bodySmall) }
                }
            }
        }
    }
}

private fun LazyListScope.historyRows(model: AppModel, rows: List<HostedHistory>, now: Instant, locale: Locale, zone: ZoneId) {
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
        SearchRow(row.entry.threadTitle.ifBlank { stringResource(R.string.search_untitled) }, row.entry.text, first = i == 0, stamp = stamp) { model.open(row.key) }
    }
}

@Composable
private fun SearchRow(title: String, detail: String, first: Boolean, mark: ThreadMark? = null, unread: Boolean = false, stamp: String? = null, onClick: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val status = mark?.localizedLabel()?.let { label ->
        if (unread && mark != ThreadMark.Unread) stringResource(R.string.dashboard_also_unread, label) else label
    }
    Column {
        if (!first) HorizontalDivider(Modifier.padding(start = 26.dp), thickness = 0.5.dp, color = colors.outlineVariant)
        Row(Modifier.fillMaxWidth().clickable(role = Role.Button, onClick = onClick).heightIn(min = RiverPilotMetrics.touchTarget)
            .semantics { if (status != null) stateDescription = status }
            .padding(horizontal = 2.dp, vertical = 12.dp), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            StateMark(mark ?: ThreadMark.Quiet, Modifier.padding(top = 2.dp), unread = unread)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(title, style = MaterialTheme.typography.bodyLarge, fontWeight = if (unread) FontWeight.SemiBold else FontWeight.Normal, maxLines = if (mark == null) 1 else 2, overflow = TextOverflow.Ellipsis)
                if (mark == null) HistoryPreview(detail) else if (detail.isNotEmpty()) Text(detail, style = MaterialTheme.typography.bodySmall,
                    color = colors.onSurfaceVariant, maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
            if (mark != null) Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, Modifier.size(18.dp), tint = colors.onSurfaceVariant)
            else if (stamp != null) Text(stamp, style = MaterialTheme.typography.bodySmall, color = colors.onSurfaceVariant)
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
    ThreadMark.Stopped -> R.string.thread_mark_stopped
    ThreadMark.Delegating -> R.string.thread_mark_delegating
    ThreadMark.Running -> R.string.work_title
    ThreadMark.Unread -> R.string.thread_mark_unread
    ThreadMark.Quiet -> R.string.thread_mark_idle
})
