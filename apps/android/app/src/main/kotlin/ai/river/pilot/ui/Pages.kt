package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.BuildConfig
import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.Action
import ai.river.pilot.kit.NeedFilter
import ai.river.pilot.kit.Need
import ai.river.pilot.kit.NeedCard
import ai.river.pilot.kit.NeedsInbox
import ai.river.pilot.kit.SnoozedRequests
import androidx.activity.compose.BackHandler
import androidx.annotation.DrawableRes
import androidx.annotation.StringRes
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.foundation.layout.size
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import ai.river.pilot.kit.ConnectionFailure
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.IrohDiagnostics
import ai.river.pilot.kit.IrohPath
import ai.river.pilot.kit.PairingConnectionStatus
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.RiverPilotAddress
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.key
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.CenterAlignedTopAppBar
import android.content.ClipData
import android.content.ClipboardManager
import android.text.format.Formatter
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Surface
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.NeedsList
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.InboxNeed
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ThreadStore
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle

@Composable
internal fun Caption(
    text: String,
    modifier: Modifier = Modifier,
    color: Color = MaterialTheme.colorScheme.onSurfaceVariant,
) {
    Text(text, modifier, style = MaterialTheme.typography.bodySmall, color = color)
}

internal val pagePadding = PaddingValues(horizontal = RiverPilotMetrics.pageMargin, vertical = 8.dp)

/** Keep review on the same request across live updates, not the same list index. */
@Composable
fun QuestionsScreen(model: AppModel, selected: String?, select: (String?) -> Unit) {
    val store = model.store
    val hosts by store.hosts.collectAsStateWithLifecycle()
    val needs by store.needs.collectAsStateWithLifecycle()
    val currentNeeds by store.needsCurrent.collectAsStateWithLifecycle()
    val connection by store.connection.collectAsStateWithLifecycle()
    val snoozed by model.snoozes.state.collectAsStateWithLifecycle()
    val snoozeNow = remember(snoozed) { model.snoozeNowMillis() }
    QuestionsContent(
        hosts, needs, currentNeeds, connection, selected, select,
        onRefresh = store::resync,
        onOpen = model::open,
        retain = { RetainInboxTranscript(store, it) },
        preview = { thread, pending, close -> InboxPeek(model, thread, pending, close) },
        review = { row, current -> RequestBody(model, row, current) },
        dismissed = { card, current -> NeedCardView(model, card, current, showHost = hosts.size > 1) },
        snoozed = snoozed,
        snoozeNowMillis = snoozeNow,
        onUnsnooze = { row ->
            row.item?.let { model.snoozes.unsnooze(row.threadKey.host, row.threadKey.thread, it.id) }
        },
    )
}

@Composable
internal fun QuestionsContent(
    hosts: List<HostState>,
    needs: Map<String, NeedsList>,
    currentNeeds: Set<String>,
    connection: ConnectionState,
    selected: String?,
    select: (String?) -> Unit,
    onRefresh: (String?) -> Unit,
    onOpen: (ThreadKey) -> Unit,
    retain: @Composable (ThreadKey) -> Unit,
    preview: @Composable (ThreadKey, Item?, () -> Unit) -> Unit,
    review: @Composable (InboxNeed, Boolean) -> Unit,
    dismissed: @Composable (NeedCard, Boolean) -> Unit,
    initialFilter: NeedFilter = NeedFilter.All,
    initialPeek: InboxNeed? = null,
    initialChipOffset: Int = 0,
    initiallyShowDismissed: Boolean = false,
    snoozed: SnoozedRequests = SnoozedRequests(),
    snoozeNowMillis: Long = System.currentTimeMillis(),
    onUnsnooze: ((InboxNeed) -> Unit)? = null,
) {
    val inbox = remember(hosts, needs, snoozed, snoozeNowMillis) {
        NeedsInbox.of(hosts, needs, snoozed, snoozeNowMillis)
    }
    val byHost = remember(hosts) { hosts.associateBy { it.id } }
    val connected = connection == ConnectionState.Open
    val cut = remember(hosts, needs) {
        hosts.mapNotNull { host -> needs[host.id]?.takeIf { it.total > it.needs.size }?.let { host to it } }
    }
    var showDismissed by rememberSaveable { mutableStateOf(initiallyShowDismissed) }
    var showSnoozed by rememberSaveable { mutableStateOf(false) }
    val missing = remember(hosts, currentNeeds, connection) {
        hosts.filter { host ->
            connection != ConnectionState.Open || !host.hasCurrentSnapshot ||
                (host.snapshot?.capabilities?.needs == true && host.id !in currentNeeds)
        }
    }
    val unavailable = remember(missing) { missing.mapTo(HashSet()) { it.id } }
    var filter by rememberSaveable { mutableStateOf(initialFilter) }
    var peek by remember { mutableStateOf(initialPeek) }
    val chipScroll = rememberScrollState(initialChipOffset)
    val rows = remember(inbox, filter) { inbox.filtered(filter) }
    val ids = remember(rows) { rows.map { it.id } }
    var previous by remember { mutableStateOf(ids) }
    val focus = selected?.let { NeedsInbox.advance(it, previous, ids) }
    SideEffect {
        previous = ids
        if (focus != selected) select(focus)
    }
    val list = key(filter) { rememberLazyListState() }
    val index = ids.indexOf(focus)
    val focused = rows.getOrNull(index)
    val cutApproval = focused?.takeIf { it.filter == NeedFilter.Approvals && it.item?.textBytes != null }?.threadKey
    // A transcript has one owner in the store. Share it between Peek and a cut approval.
    for (thread in setOfNotNull(peek?.threadKey, cutApproval)) key(thread) {
        retain(thread)
    }
    peek?.let { shown ->
        // Keep the preview on its original thread even if a request resolves while it is open.
        val pending =
            rows
                .firstOrNull { it.id == shown.id && it.threadKey == shown.threadKey }
                ?.item
                ?.takeIf { it.kind == ItemKind.Question && shown.threadKey.host !in unavailable }
        preview(shown.threadKey, pending) { peek = null }
    }
    if (focused != null) {
        key(focused.id) {
            val current = focused.threadKey.host !in unavailable
            RequestReview(
                byHost[focused.threadKey.host], connected, onOpen, focused, index, ids.size, current,
                onList = { select(null) },
                onStep = { offset -> ids.getOrNull(index + offset)?.let(select) },
                onPeek = { peek = focused },
            ) { review(focused, current) }
        }
        return
    }
    InboxList({ onRefresh(null) }, inbox, filter, chipScroll, onFilter = { filter = it }) {
        LazyColumn(
            Modifier.fillMaxSize().testTag("needs-list"),
            state = list,
            contentPadding = pagePadding,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            if (hosts.isEmpty()) item {
                val message = if (connection is ConnectionState.Offline) R.string.inbox_relay_offline else R.string.inbox_no_hosts
                Unavailable(stringResource(message), Modifier.fillParentMaxSize().testTag("inbox-unavailable"))
            }
            if (missing.isNotEmpty()) item {
                Column(Modifier.testTag("inbox-unavailable")) {
                    Text(pluralStringResource(R.plurals.inbox_unconfirmed, missing.size, missing.size), style = MaterialTheme.typography.titleSmall)
                    for (host in missing) {
                        val waitingForNeeds = host.hasCurrentSnapshot && host.id !in currentNeeds
                        val message = when {
                            connection != ConnectionState.Open || !host.online -> R.string.inbox_host_offline
                            host.error != null -> R.string.inbox_host_error
                            waitingForNeeds -> R.string.needs_waiting
                            else -> R.string.inbox_host_loading
                        }
                        Caption(stringResource(message, host.name))
                        if ((host.error != null || waitingForNeeds) && host.online && connection == ConnectionState.Open) {
                            TextButton(onClick = { onRefresh(host.id) }) { Text(stringResource(R.string.inbox_retry)) }
                        }
                    }
                }
            }
            if (rows.isEmpty() && cut.isEmpty() && hosts.isNotEmpty() && missing.isEmpty()) item {
                if (filter != NeedFilter.All) Caption(stringResource(R.string.review_none))
                else if (inbox.isEmpty) Unavailable(stringResource(R.string.inbox_empty), Modifier.fillParentMaxSize().testTag("inbox-empty"), stringResource(R.string.inbox_empty_detail))
            }
            items(rows, key = { it.id }) { row ->
                InboxRow(
                    byHost[row.threadKey.host], connected, onOpen, row, row.threadKey.host !in unavailable,
                    onReview = { select(row.id) },
                    onPeek = { peek = row },
                )
            }
            if (filter == NeedFilter.All && inbox.snoozed.isNotEmpty()) {
                item(key = "snoozed") {
                    TextButton(onClick = { showSnoozed = !showSnoozed }, modifier = Modifier.testTag("needs-snoozed")) {
                        Text(if (showSnoozed) stringResource(R.string.needs_hide_snoozed) else pluralStringResource(R.plurals.needs_snoozed, inbox.snoozed.size, inbox.snoozed.size))
                    }
                }
                if (showSnoozed) {
                    items(inbox.snoozed, key = { "snoozed-${it.id}" }) { row ->
                        val until = row.item?.let { snoozed.untilMillis(row.threadKey.host, row.threadKey.thread, it.id, snoozeNowMillis) }
                        Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            InboxRow(
                                byHost[row.threadKey.host], connected, onOpen, row, row.threadKey.host !in unavailable,
                                onReview = { onUnsnooze?.invoke(row); select(row.id) },
                                onPeek = { peek = row },
                            )
                            Row(
                                Modifier.fillMaxWidth().padding(horizontal = 6.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.SpaceBetween,
                            ) {
                                if (until != null) Caption(snoozedUntilLabel(until, snoozeNowMillis))
                                if (onUnsnooze != null) {
                                    TextButton(
                                        onClick = { onUnsnooze(row) },
                                        modifier = Modifier.testTag("needs-unsnooze-${row.id}"),
                                    ) {
                                        Text(stringResource(R.string.question_unsnooze))
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if (filter == NeedFilter.All && inbox.dismissed.isNotEmpty()) {
                item(key = "dismissed") {
                    TextButton(onClick = { showDismissed = !showDismissed }, modifier = Modifier.testTag("needs-dismissed")) {
                        Text(if (showDismissed) stringResource(R.string.needs_hide_dismissed) else pluralStringResource(R.plurals.needs_dismissed, inbox.dismissed.size, inbox.dismissed.size))
                    }
                }
                if (showDismissed) {
                    items(inbox.dismissed, key = { it.id }) { card -> dismissed(card, card.hostId !in unavailable) }
                }
            }
            // A computer sends what still waits first and stops at a limit; say so rather than look complete.
            // By ID: two computers can share a name.
            items(cut, key = { "cut-${it.first.id}" }) { (host, list) ->
                Caption(pluralStringResource(R.plurals.needs_truncated, list.total, host.name, list.total, list.needs.size), Modifier.testTag("needs-cut"))
            }
        }
    }
}

/** When an action is due, in the phone's zone and format; null for a time the host wrote another way. */
@Composable
private fun dueLabel(due: String): String? {
    val locale = LocalConfiguration.current.locales[0]
    val stamp = runCatching {
        val local = OffsetDateTime.parse(due).atZoneSameInstant(ZoneId.systemDefault())
        DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT).withLocale(locale).format(local)
    }.getOrNull()
    return stamp?.let { stringResource(R.string.needs_due, it) }
}

/** What a Needs you item says beyond its title: what it waits for, its situation or steps, and the choice its thread would make. */
@Composable
internal fun NeedDetails(need: Need) {
    need.blockedOn?.takeIf { it.isNotBlank() }?.let { Caption(it) }
    val context = need.context?.takeIf { it.isNotBlank() }
    if (context != null) SelectionContainer { MarkdownView(context) }
    if (need.isAction || context == null) {
        need.body
            ?.takeIf { it.isNotBlank() && it != context }
            ?.let { SelectionContainer { MarkdownView(it) } }
    }
    need.recommendation
        ?.takeIf { it.isNotBlank() }
        ?.let { Caption(stringResource(R.string.needs_recommended, it)) }
}

/**
 * A pull request, an action, or a decision with no pending question: what it is, the thread that
 * declared it, and what the user can do about it here. A dismissed one offers only Restore.
 */
@Composable
internal fun NeedCardView(
    model: AppModel,
    card: NeedCard,
    reachable: Boolean,
    showHost: Boolean,
) {
    val uris = LocalUriHandler.current
    NeedCardContent(
        card, reachable, showHost,
        onOpen = { model.open(card.threadKey) },
        onLink = { link ->
            val row = if (card.need.isPullRequest) model.dashboard.pullRequests(model.store).singleOrNull(card::matches) else null
            if (row != null) model.selectedPR = row else uris.openUri(link)
        },
        onAction = { model.store.act(card.hostId, it) },
        pullRequest = { NeedPullRequest(model, card, reachable) },
        details = { ThreadLinks(model, card.threadKey) { NeedDetails(card.need) } },
    )
}

@Composable
internal fun NeedCardContent(
    card: NeedCard,
    reachable: Boolean,
    showHost: Boolean,
    onOpen: () -> Unit,
    onLink: (String) -> Unit,
    onAction: suspend (Action) -> Boolean,
    pullRequest: @Composable () -> Unit,
    details: @Composable () -> Unit,
) {
    val need = card.need
    var linkFailed by remember(card.id) { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth().testTag("need-${need.id}"), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (need.dismissed) Column(Modifier.fillMaxWidth().clickable(onClickLabel = stringResource(R.string.needs_open_thread), onClick = onOpen)) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(need.threadTitle.ifEmpty { stringResource(R.string.conversation_title) }, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
                messageAge(need.since, sidebar = true)?.let { Caption(it) }
            }
            if (showHost) Caption(card.hostName)
        }
        // Only dismissed cards lack the review header. Keep the PR status paired with its label.
        val kind =
            when {
                need.isPullRequest && !need.action.isNullOrBlank() -> R.string.needs_kind_pr
                !need.dismissed -> null
                need.isPullRequest -> R.string.needs_kind_pr
                need.isAction -> R.string.needs_kind_action
                need.kind == "question" -> R.string.needs_kind_question
                need.kind == "approval" -> R.string.needs_kind_approval
                else -> R.string.needs_kind_decision
            }
        val detail =
            listOfNotNull(
                kind?.let { stringResource(it) },
                need.action?.takeIf { it.isNotBlank() },
                need.due?.let { dueLabel(it) },
            )
        if (detail.isNotEmpty()) Caption(detail.joinToString(" · "))
        Text(need.title, style = MaterialTheme.typography.titleMedium)
        if (need.dismissed) {
            HostActionButton(stringResource(R.string.needs_restore), stringResource(R.string.needs_restoring), "restore-need-${need.id}", reachable) { onAction(need.dismissal(false)) }
            return@Column
        }
        if (need.isPullRequest) pullRequest()
        details()
        if (need.memory) Caption(stringResource(R.string.needs_memory))
        if (need.legacy) Caption(stringResource(R.string.needs_legacy))
        if (linkFailed) Caption(stringResource(R.string.needs_browser_failed), color = MaterialTheme.colorScheme.error)
        FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            (if (need.isPullRequest) need.pullRequestLink else need.link)?.let { link ->
                val modifier = if (need.canComplete) Modifier.fillMaxWidth() else Modifier
                TextButton(
                    modifier = modifier.testTag("open-need-${need.id}"),
                    onClick = {
                        linkFailed =
                            try {
                                onLink(link)
                                false
                            } catch (failure: IllegalArgumentException) {
                                true
                            }
                    },
                ) { Text(stringResource(if (need.isPullRequest) R.string.conversation_open_pr else R.string.needs_open_link)) }
            }
            // A decision from before decisions carried a question is settled in its thread.
            if (!need.legacy) {
                HostActionButton(
                    stringResource(R.string.needs_dismiss),
                    stringResource(R.string.needs_dismissing),
                    "dismiss-need-${need.id}",
                    reachable,
                    modifier = if (need.canComplete) Modifier.weight(1f) else Modifier,
                    style = if (need.canComplete) HostActionStyle.Outlined else HostActionStyle.Text,
                ) {
                    onAction(need.dismissal(true))
                }
            }
            if (need.canComplete) {
                HostActionButton(
                    stringResource(R.string.settings_done),
                    stringResource(R.string.needs_marking_done),
                    "complete-need-${need.id}",
                    reachable,
                    modifier = Modifier.weight(1f),
                    style = HostActionStyle.Filled,
                ) {
                    onAction(Action.CompleteNeed(need.threadId, need.id, need.version))
                }
            }
        }
    }
}

@Composable
fun SettingsScreen(model: AppModel, onDone: () -> Unit) {
    var page by rememberSaveable { mutableStateOf(model.settingsEntry ?: SettingsPage.Overview) }
    val overviewScroll = rememberScrollState()
    val detailScroll = key(page.scrollKey) { rememberScrollState() }
    var showLicenses by rememberSaveable { mutableStateOf(false) }
    if (showLicenses) {
        BackHandler { showLicenses = false }
        ThirdPartyLicensesScreen(onBack = { showLicenses = false })
        return
    }
    if (model.showAddComputer) {
        BackHandler { model.closeAddComputer() }
        AddComputerScreen(model, onBack = model::closeAddComputer)
        return
    }
    val parent = if (page == model.settingsEntry) null else page.parent
    SettingsScaffold(page, onBack = { if (parent == null) onDone() else page = parent }) { modifier ->
        SettingsForm(
            model,
            modifier,
            if (page == SettingsPage.Overview) overviewScroll else detailScroll,
            page = page,
            onOpen = { page = it },
            onAddComputer = model::openAddComputer,
            onLicenses = { showLicenses = true },
        )
    }
}

@Composable
internal fun StorageSettings(model: AppModel, entries: List<HostState>, onDetails: () -> Unit) {
    val context = LocalContext.current
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val routes by model.store.hostConnections.collectAsStateWithLifecycle()
    val statuses by model.pairingStatuses.collectAsStateWithLifecycle()
    fun state(host: HostState) = effectiveHostConnection(host.id, connection, routes, statuses)
    SavedConversations(model)
    DiagnosticsActions(
        status =
            if (entries.size > 1) {
                val connected = entries.count { it.onlineInSettings(state(it)) }
                pluralStringResource(
                    R.plurals.settings_connected_count,
                    entries.size,
                    connected,
                    entries.size,
                )
            } else connectionLabel(entries.singleOrNull()?.let(::state) ?: connection),
        onDetails = onDetails,
        onCopy = {
            checkNotNull(context.getSystemService(ClipboardManager::class.java))
                .setPrimaryClip(ClipData.newPlainText("River Pilot diagnostics", model.diagnosticsReport()))
        },
        onReconnect = {
            model.reconnect()
            model.store.resync()
        },
    )
}

@Composable
internal fun ConnectionDetails(model: AppModel) {
    val store = model.store
    val hosts by store.hosts.collectAsStateWithLifecycle()
    val connection by store.connection.collectAsStateWithLifecycle()
    val lastFailure by store.lastFailure.collectAsStateWithLifecycle()
    val pairingStatuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val irohPaths by model.irohPaths.collectAsStateWithLifecycle()
    val error by store.error.collectAsStateWithLifecycle()
    val dashboardErrors by model.dashboard.errors.collectAsStateWithLifecycle()
    ConnectionDetailsContent(
        pairedList = model.pairings,
        connection = connection,
        lastFailure = lastFailure,
        pairingStatuses = pairingStatuses,
        irohPaths = irohPaths,
        endpointDiagnostics = model::endpointDiagnostics,
        diagnostics =
            listOfNotNull(model.startupError, error) +
                hosts.mapNotNull { it.error } +
                dashboardErrors.toSortedMap().values,
        now = System.currentTimeMillis(),
    )
}

@Composable
internal fun ConnectionDetailsContent(
    pairedList: List<DirectPairing>,
    connection: ConnectionState,
    lastFailure: ConnectionFailure?,
    pairingStatuses: Map<String, PairingConnectionStatus>,
    irohPaths: Map<String, IrohPath>,
    endpointDiagnostics: (String) -> IrohDiagnostics?,
    diagnostics: List<String>,
    now: Long,
) {
    LazyColumn(
        Modifier.fillMaxSize().testTag("connection-details-list"),
        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(18.dp),
    ) {
        if (pairedList.isEmpty())
            item {
                SettingsSection(stringResource(R.string.app_name)) {
                    ConnectionFields(connection, lastFailure, now)
                }
            }
        items(pairedList, key = { it.hostId }) { pairing ->
            val status = pairingStatuses[pairing.hostId]
            SettingsSection(pairing.hostName) {
                ConnectionFields(status?.state ?: connection, status?.lastFailure, now)
                pairing.pinned?.let { DetailField(R.string.settings_address, address(it.url)) }
                pairing.iroh?.let { iroh ->
                    val endpoint = endpointDiagnostics(pairing.hostId)
                    DetailField(R.string.settings_endpoint, iroh.endpointId.take(16) + "…")
                    DetailField(
                        R.string.settings_path,
                        irohPaths[iroh.endpointId]?.description
                            ?: stringResource(R.string.settings_path_unavailable),
                    )
                    DetailField(
                        R.string.settings_relay,
                        endpoint?.homeRelay ?: stringResource(R.string.settings_limits_none),
                    )
                    endpoint?.lastError?.let { DetailField(R.string.settings_last_error, it) }
                }
                val encryption =
                    when (pairing.address) {
                        is RiverPilotAddress.Pinned -> R.string.settings_pinned_tls
                        is RiverPilotAddress.Iroh -> R.string.settings_iroh_tls
                    }
                DetailField(R.string.settings_encryption, stringResource(encryption))
            }
        }
        item {
            SettingsSection(stringResource(R.string.settings_diagnostics)) {
                if (diagnostics.isEmpty())
                    SettingsRow { Caption(stringResource(R.string.settings_diagnostics_empty)) }
                diagnostics.forEachIndexed { index, line ->
                    if (index > 0) SettingsDivider()
                    SettingsRow {
                        SelectionContainer {
                            Text(
                                line,
                                style = MaterialTheme.typography.bodySmall,
                                fontFamily = FontFamily.Monospace,
                            )
                        }
                    }
                }
            }
        }
        item {
            SettingsSection(stringResource(R.string.settings_build)) {
                SettingsValue(stringResource(R.string.settings_version), BuildConfig.VERSION_NAME)
            }
        }
    }
}

@Composable
internal fun connectionLabel(state: ConnectionState) =
    stringResource(
        when (state) {
            ConnectionState.Connecting -> R.string.connection_connecting
            ConnectionState.Open -> R.string.connection_connected
            is ConnectionState.Offline -> R.string.connection_offline
        }
    )

@Composable
private fun ConnectionFields(state: ConnectionState, failure: ConnectionFailure?, now: Long) {
    val label = connectionLabel(state)
    DetailField(
        R.string.settings_connection,
        if (state is ConnectionState.Offline) "$label — ${state.reason}" else label,
        divider = false,
    )
    failure?.let {
        DetailField(R.string.settings_last_failure, "${timeAgo(it.atMillis, now)}: ${it.reason}")
    }
}

@Composable
private fun SavedConversations(model: AppModel) {
    val pending by model.store.pending.collectAsStateWithLifecycle()
    val waiting = pending.values.sumOf { it.size }
    val clearJob = model.cacheClearJob
    var size by remember(model, clearJob) { mutableStateOf<Long?>(null) }
    LaunchedEffect(model, clearJob) {
        clearJob?.join()
        size = model.store.savedCacheBytes()
    }
    SavedConversationsContent(
        size,
        waiting,
        clearJob?.isActive == true,
        model.cacheClearFailed,
        model::clearSavedCache,
    )
}

@Composable
internal fun SavedConversationsContent(
    size: Long?,
    waiting: Int,
    clearing: Boolean,
    failed: Boolean,
    onClear: () -> Unit,
    initiallyConfirming: Boolean = false,
) {
    val context = LocalContext.current
    var confirming by rememberSaveable { mutableStateOf(initiallyConfirming) }
    val canClear = !clearing && (size ?: 0L) > 0
    SettingsSection(
        stringResource(R.string.settings_saved_conversations),
        stringResource(
            if (failed) R.string.settings_clear_failed else R.string.settings_cache_explanation
        ),
    ) {
        DetailField(
            R.string.settings_cache,
            stringResource(
                R.string.settings_cache_usage,
                size?.let { Formatter.formatFileSize(context, it) } ?: "…",
                Formatter.formatFileSize(context, ThreadStore.CACHE_BUDGET_BYTES),
            ),
            modifier = Modifier.testTag("cache-usage"),
            divider = false,
        )
        DetailField(
            R.string.settings_waiting_to_send,
            waiting.toString(),
            Modifier.testTag("outbox-count"),
        )
        SettingsDivider()
        SettingsAction(
            R.drawable.ic_settings_trash,
            if (clearing) R.string.settings_clearing else R.string.settings_clear_cache,
            "clear-cache",
            enabled = canClear,
            destructive = true,
        ) {
            confirming = true
        }
    }
    if (confirming) {
        CompactDialog(
            onDismissRequest = { confirming = false },
            title = stringResource(R.string.settings_clear_cache_title),
            text = { Text(stringResource(R.string.settings_clear_cache_detail, waiting)) },
        ) {
            DialogAction(stringResource(R.string.common_cancel), onClick = { confirming = false })
            DialogAction(
                stringResource(R.string.settings_clear_cache),
                modifier = Modifier.testTag("clear-cache-confirm"),
                enabled = canClear,
                primary = true,
                destructive = true,
                onClick = {
                    confirming = false
                    onClear()
                },
            )
        }
    }
}

@Composable
private fun DetailField(
    @StringRes label: Int,
    value: String,
    modifier: Modifier = Modifier,
    divider: Boolean = true,
) {
    if (divider) SettingsDivider()
    SettingsRow(modifier.semantics(mergeDescendants = true) {}) {
        FlowRow(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalArrangement = Arrangement.spacedBy(3.dp),
        ) {
            Text(
                stringResource(label),
                Modifier.padding(end = 12.dp).align(Alignment.CenterVertically),
                style = MaterialTheme.typography.bodyLarge,
            )
            Text(
                value,
                Modifier.align(Alignment.CenterVertically),
                style =
                    MaterialTheme.typography.bodyMedium.copy(
                        textDirection = TextDirection.ContentOrLtr
                    ),
                color = RiverPilotPalette.muted,
            )
        }
    }
}

@Composable
internal fun DiagnosticsActions(
    status: String,
    onDetails: () -> Unit,
    onCopy: () -> Unit,
    onReconnect: () -> Unit,
) {
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            kotlinx.coroutines.delay(1_500)
            copied = false
        }
    }
    SettingsSection(stringResource(R.string.settings_diagnostics)) {
        SettingsLink(
            R.drawable.ic_computer,
            R.string.settings_connection_details,
            "connection-details",
            status,
            onClick = onDetails,
        )
        SettingsDivider(start = 46.dp)
        SettingsAction(
            R.drawable.ic_settings_copy,
            if (copied) R.string.settings_diagnostics_copied else R.string.settings_copy_diagnostics,
            "copy-diagnostics",
        ) {
            copied = runCatching { onCopy() }.isSuccess
        }
        SettingsDivider(start = 46.dp)
        SettingsAction(
            R.drawable.ic_settings_reconnect,
            R.string.settings_reconnect,
            "advanced-reconnect",
            onClick = onReconnect,
        )
    }
}

@Composable
private fun SettingsAction(
    @DrawableRes icon: Int,
    @StringRes label: Int,
    tag: String,
    enabled: Boolean = true,
    destructive: Boolean = false,
    onClick: () -> Unit,
) {
    val color =
        when {
            !enabled -> RiverPilotPalette.ink.copy(alpha = 0.38f)
            destructive -> MaterialTheme.colorScheme.error
            else -> RiverPilotPalette.ink
        }
    SettingsRow(
        Modifier.testTag(tag).clickable(enabled = enabled, role = Role.Button, onClick = onClick)
    ) {
        Icon(painterResource(icon), null, Modifier.size(20.dp), tint = color)
        Text(stringResource(label), style = MaterialTheme.typography.bodyLarge, color = color)
    }
}

/** `wss://host:port/client` as the user typed the address: `host:port`. */
private fun address(url: String): String =
    runCatching { java.net.URI(url) }.getOrNull()?.let { uri -> if (uri.port > 0) "${uri.host}:${uri.port}" else uri.host } ?: url

/** Why a pairing attempt has not reached its River Pilot yet, while it keeps trying. */
@Composable
internal fun PairingOffline(
    model: AppModel,
    ink: Color = MaterialTheme.colorScheme.error,
) {
    val pairingConnection by model.pairingConnection.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val offline = (pairingConnection ?: connection) as? ConnectionState.Offline ?: return
    Text(
        "Not reached yet: ${offline.reason.trimEnd('.')}. Still trying; check that this phone is on a network that reaches the computer.",
        style = MaterialTheme.typography.bodySmall,
        color = ink,
        modifier = Modifier.testTag("pairing-offline"),
    )
}

/** Asks before pairing with a link another app opened River Pilot with. */
@Composable
fun OfferedLinkDialog(
    model: AppModel,
    link: PairingLink,
) {
    OfferedLinkContent(
        link = link,
        // The link this dialog shows, not whichever link is offered when the button is tapped.
        onPair = { model.acceptOfferedLink(link) },
        onDismiss = { model.offeredLink = null },
    )
}

@Composable
internal fun OfferedLinkContent(link: PairingLink, onPair: () -> Unit, onDismiss: () -> Unit) {
    val name = link.displayName("this River Pilot")
    CompactDialog(
        onDismissRequest = onDismiss,
        title = "Pair with $name?",
        detail = when (val address = link.address) {
            is RiverPilotAddress.Pinned -> address(address.url)
            is RiverPilotAddress.Iroh -> "Endpoint ${address.endpointId.take(12)}…"
        },
        text = {
            Text("This computer will receive what you type. Only pair if you just created this code on your own computer in")
            Text("River Pilot → Settings → Phones.", style = MaterialTheme.typography.labelLarge, color = RiverPilotPalette.ink)
        },
    ) {
        DialogAction(stringResource(R.string.common_cancel), onDismiss)
        DialogAction("Pair", onPair, Modifier.testTag("offered-pair"), primary = true)
    }
}

/**
 * Non-blocking top banner showing a pairing attempt's progress, 6-digit approval code, or failure
 * over the screens of already-paired computers so they remain usable.
 */
@Composable
fun PairingBanner(model: AppModel, overSheet: Boolean = false) {
    val state = model.pairingState
    if (state is AppModel.PairingState.Idle) return
    val pairing = state is AppModel.PairingState.Pairing
    val dismiss = if (pairing) model::cancelPairing else model::dismissPairingFailure
    val label = if (pairing) stringResource(R.string.common_cancel) else "OK"
    val action = Modifier.testTag(if (pairing) "pairing-cancel" else "pairing-dismiss")
    if (overSheet) {
        CompactDialog(
            onDismissRequest = dismiss,
            text = {
                PairingMessage(state)
                if (state is AppModel.PairingState.Pairing && state.digits == null) PairingOffline(model)
            },
        ) { DialogAction(label, dismiss, action) }
        return
    }
    Surface(
        modifier = Modifier.fillMaxWidth().testTag("pairing-banner"),
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        contentColor = MaterialTheme.colorScheme.onSurface,
    ) {
        Column(Modifier.statusBarsPadding().padding(horizontal = 16.dp, vertical = 10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Column(Modifier.weight(1f)) { PairingMessage(state) }
                TextButton(onClick = dismiss, modifier = action) { Text(label) }
            }
            if (state is AppModel.PairingState.Pairing && state.digits == null) PairingOffline(model)
            HorizontalDivider(thickness = 0.5.dp, color = RiverPilotPalette.border)
        }
    }
}

@Composable
private fun PairingMessage(state: AppModel.PairingState) {
    when (state) {
        AppModel.PairingState.Idle -> Unit
        is AppModel.PairingState.Failed ->
            Text(state.reason, Modifier.testTag("pairing-error"), color = MaterialTheme.colorScheme.error)
        is AppModel.PairingState.Pairing -> {
            val digits = state.digits
            if (digits == null) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                    Text("Pairing with ${state.name}…")
                }
            } else {
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text("Confirm on ${state.name}. It should show", style = MaterialTheme.typography.bodyMedium)
                    Text(
                        digits.chunked(3).joinToString(" "),
                        Modifier.testTag("pairing-digits").semantics { contentDescription = digits.toList().joinToString(" ") },
                        style = MaterialTheme.typography.titleLarge,
                        fontFamily = FontFamily.Monospace,
                    )
                }
            }
        }
    }
}

@Composable
internal fun timeAgo(since: Long, now: Long): String {
    val minutes = (now - since) / 60_000
    if (minutes < 1) return stringResource(R.string.time_just_now)
    val (quantity, count) = when {
        minutes < 60 -> R.plurals.time_minutes_ago to minutes
        minutes < 24 * 60 -> R.plurals.time_hours_ago to minutes / 60
        else -> R.plurals.time_days_ago to minutes / (24 * 60)
    }
    return pluralStringResource(quantity, count.toInt(), count)
}
