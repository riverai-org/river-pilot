package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.BuildConfig
import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.Action
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.Need
import ai.river.pilot.kit.NeedCard
import ai.river.pilot.kit.NeedsInbox
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.foundation.layout.size
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.OutlinedTextField
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import ai.river.pilot.kit.RiverPilotAddress
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material3.ExperimentalMaterial3Api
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
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Surface
import ai.river.pilot.kit.ThreadStore
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.launch
import java.io.IOException
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import kotlinx.coroutines.CancellationException

@Composable
internal fun Caption(
    text: String,
    modifier: Modifier = Modifier,
    color: Color = MaterialTheme.colorScheme.onSurfaceVariant,
) {
    Text(text, modifier, style = MaterialTheme.typography.bodySmall, color = color)
}

internal val pagePadding = PaddingValues(horizontal = RiverPilotMetrics.pageMargin, vertical = 8.dp)

/**
 * What waits on the user on every host, oldest first: pending questions and approvals, then the
 * rest of each host's Needs you list (pull requests, actions and decisions), then what was dismissed.
 */
@Composable
fun QuestionsScreen(model: AppModel) {
    val store = model.store
    val hosts by store.hosts.collectAsStateWithLifecycle()
    val needs by store.needs.collectAsStateWithLifecycle()
    val currentNeeds by store.needsCurrent.collectAsStateWithLifecycle()
    val connection by store.connection.collectAsStateWithLifecycle()
    val inbox = remember(hosts, needs) { NeedsInbox.of(hosts, needs) }
    val cut = remember(hosts, needs) {
        hosts.mapNotNull { host -> needs[host.id]?.takeIf { it.total > it.needs.size }?.let { host to it } }
    }
    var showDismissed by rememberSaveable { mutableStateOf(false) }
    val missing = remember(hosts, currentNeeds, connection) {
        hosts.filter { host ->
            connection != ConnectionState.Open || !host.hasCurrentSnapshot ||
                (host.snapshot?.capabilities?.needs == true && host.id !in currentNeeds)
        }
    }
    val unavailable = remember(missing) { missing.mapTo(HashSet()) { it.id } }
    Refreshable(onRefresh = { store.resync() }) {
        LazyColumn(Modifier.fillMaxSize(), contentPadding = pagePadding, verticalArrangement = Arrangement.spacedBy(16.dp)) {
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
                            TextButton(onClick = { store.resync(host.id) }) { Text(stringResource(R.string.inbox_retry)) }
                        }
                    }
                }
            }
            if (inbox.isEmpty && cut.isEmpty() && hosts.isNotEmpty() && missing.isEmpty()) item {
                Unavailable(stringResource(R.string.inbox_empty), Modifier.fillParentMaxSize().testTag("inbox-empty"), stringResource(R.string.inbox_empty_detail))
            }
            items(inbox.rows, key = { it.id }) { row ->
                val decision = inbox.decisions[row.id]
                Column(Modifier.testTag("inbox-${row.item.id}"), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Column(Modifier.fillMaxWidth().clickable { model.open(row.threadKey) }) {
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                            Text(row.threadTitle, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
                            // When it was asked, as a message says its age: the list is oldest first.
                            messageAge(row.item.at)?.let { Caption(it, Modifier.testTag("inbox-age-${row.item.id}")) }
                        }
                        if (hosts.size > 1) Caption(row.hostName)
                    }
                    // A decision says what it is about before it asks.
                    if (decision != null) ThreadLinks(model, row.threadKey) { NeedDetails(decision.need) }
                    if (row.item.kind == ItemKind.Question) {
                        ThreadLinks(model, row.threadKey) { QuestionCard(row.item, row.hostId, store, model.drafts) }
                    } else ApprovalCard(row.item, row.hostId, store)
                    if (decision != null && row.hostId !in unavailable) {
                        HostActionButton(stringResource(R.string.needs_dismiss), stringResource(R.string.needs_dismissing), "dismiss-need-${decision.need.id}") { store.act(row.hostId, decision.need.dismissal(true)) }
                    }
                }
            }
            items(inbox.open, key = { it.id }) { card -> NeedCardView(model, card, card.hostId !in unavailable, showHost = hosts.size > 1) }
            if (inbox.dismissed.isNotEmpty()) {
                item(key = "dismissed") {
                    TextButton(onClick = { showDismissed = !showDismissed }, modifier = Modifier.testTag("needs-dismissed")) {
                        Text(if (showDismissed) stringResource(R.string.needs_hide_dismissed) else pluralStringResource(R.plurals.needs_dismissed, inbox.dismissed.size, inbox.dismissed.size))
                    }
                }
                if (showDismissed) {
                    items(inbox.dismissed, key = { it.id }) { card -> NeedCardView(model, card, card.hostId !in unavailable, showHost = hosts.size > 1) }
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
private fun NeedDetails(need: Need) {
    val waits = listOfNotNull(need.priority?.uppercase(), need.blockedOn).joinToString(" · ")
    if (waits.isNotEmpty()) Caption(waits)
    (need.context ?: need.body)?.takeIf { it.isNotBlank() }?.let { SelectionContainer { MarkdownView(it) } }
    need.recommendation?.takeIf { it.isNotBlank() }?.let { Caption(stringResource(R.string.needs_recommended, it)) }
}

/**
 * A pull request, an action, or a decision with no pending question: what it is, the thread that
 * declared it, and what the user can do about it here. A dismissed one offers only Restore.
 */
@Composable
private fun NeedCardView(
    model: AppModel,
    card: NeedCard,
    reachable: Boolean,
    showHost: Boolean,
) {
    val need = card.need
    val uris = LocalUriHandler.current
    var linkFailed by remember(card.id) { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth().testTag("need-${need.id}"), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Column(Modifier.fillMaxWidth().clickable(onClickLabel = stringResource(R.string.needs_open_thread)) { model.open(card.threadKey) }) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(need.threadTitle.ifEmpty { stringResource(R.string.conversation_title) }, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
                messageAge(need.since)?.let { Caption(it) }
            }
            if (showHost) Caption(card.hostName)
        }
        // What kind of thing it is, and for a pull request what its GitHub state asks for.
        val kind = when {
            need.isPullRequest -> R.string.needs_kind_pr
            need.isAction -> R.string.needs_kind_action
            need.kind == "question" -> R.string.needs_kind_question
            need.kind == "approval" -> R.string.needs_kind_approval
            else -> R.string.needs_kind_decision
        }
        Caption(listOfNotNull(stringResource(kind), need.action, need.due?.let { dueLabel(it) }).joinToString(" · "))
        Text(need.title, style = MaterialTheme.typography.bodyLarge)
        if (need.dismissed) {
            HostActionButton(stringResource(R.string.needs_restore), stringResource(R.string.needs_restoring), "restore-need-${need.id}", reachable) { model.store.act(card.hostId, need.dismissal(false)) }
            return@Column
        }
        ThreadLinks(model, card.threadKey) { NeedDetails(need) }
        if (need.memory) Caption(stringResource(R.string.needs_memory))
        if (need.legacy) Caption(stringResource(R.string.needs_legacy))
        if (linkFailed) Caption(stringResource(R.string.needs_browser_failed), color = MaterialTheme.colorScheme.error)
        Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            need.link?.let { link ->
                TextButton(
                    modifier = Modifier.testTag("open-need-${need.id}"),
                    onClick = {
                        linkFailed =
                            try {
                                uris.openUri(link)
                                false
                            } catch (failure: IllegalArgumentException) {
                                true
                            }
                    },
                ) { Text(stringResource(if (need.isPullRequest) R.string.conversation_open_pr else R.string.needs_open_link)) }
            }
            if (need.canComplete) {
                HostActionButton(stringResource(R.string.settings_done), stringResource(R.string.needs_marking_done), "complete-need-${need.id}", reachable) {
                    model.store.act(card.hostId, Action.CompleteNeed(need.threadId, need.id, need.version))
                }
            }
            // A decision from before decisions carried a question is settled in its thread, as on the desktop.
            if (!need.legacy) {
                HostActionButton(stringResource(R.string.needs_dismiss), stringResource(R.string.needs_dismissing), "dismiss-need-${need.id}", reachable) { model.store.act(card.hostId, need.dismissal(true)) }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen(
    model: AppModel,
    onDone: () -> Unit,
) {
    var advanced by rememberSaveable { mutableStateOf(false) }
    val formScroll = rememberScrollState()
    var showLicenses by remember { mutableStateOf(false) }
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
    BackHandler(enabled = advanced) { advanced = false }
    Scaffold(
        topBar = {
            CenterAlignedTopAppBar(
                expandedHeight = RiverPilotMetrics.topBarHeight,
                title = { Text(stringResource(if (advanced) R.string.settings_advanced else R.string.settings_title), style = MaterialTheme.typography.titleMedium) },
                navigationIcon = {
                    if (advanced) IconButton(onClick = { advanced = false }) { Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.inbox_back)) }
                },
                actions = { if (!advanced) TextButton(onClick = onDone) { Text(stringResource(R.string.settings_done)) } },
            )
        },
    ) { padding ->
        if (!advanced) {
            SettingsForm(
                model,
                Modifier.padding(padding),
                formScroll,
                onAddComputer = model::openAddComputer,
                onAdvanced = { advanced = true },
                onLicenses = { showLicenses = true },
            )
            return@Scaffold
        }
        val context = LocalContext.current
        val store = model.store
        val hosts by store.hosts.collectAsStateWithLifecycle()
        val connection by store.connection.collectAsStateWithLifecycle()
        val lastFailure by store.lastFailure.collectAsStateWithLifecycle()
        val pairingStatuses by model.pairingStatuses.collectAsStateWithLifecycle()
        val irohPaths by model.irohPaths.collectAsStateWithLifecycle()
        val error by store.error.collectAsStateWithLifecycle()
        val dashboardErrors by model.dashboard.errors.collectAsStateWithLifecycle()
        val now = System.currentTimeMillis()
        var copiedDiagnostics by remember { mutableStateOf(false) }
        LaunchedEffect(copiedDiagnostics) {
            if (copiedDiagnostics) {
                kotlinx.coroutines.delay(1_500)
                copiedDiagnostics = false
            }
        }
        LazyColumn(Modifier.padding(padding).fillMaxSize(), contentPadding = pagePadding, verticalArrangement = Arrangement.spacedBy(8.dp)) {
            val pairedList = model.pairings
            item { SavedConversations(model) }
            if (pairedList.isEmpty()) {
                item { Heading("River Pilot") }
                item {
                    Field(
                        "Connection",
                        when (val state = connection) {
                            ConnectionState.Connecting -> "connecting"
                            ConnectionState.Open -> "connected"
                            is ConnectionState.Offline -> "offline — ${state.reason}"
                        },
                    )
                }
                lastFailure?.let { failure ->
                    item { Field("Last failure", "${timeAgo(failure.atMillis, now)}: ${failure.reason}") }
                }
            } else {
                for (pairing in pairedList) {
                    val status = pairingStatuses[pairing.hostId]
                    val state = status?.state ?: connection
                    val failure = status?.lastFailure
                    val endpointDiag = model.endpointDiagnostics(pairing.hostId)
                    item(key = "heading-${pairing.hostId}") { Heading(pairing.hostName) }
                    pairing.pinned?.let { pinned ->
                        item(key = "addr-${pairing.hostId}") { Field("Address", address(pinned.url)) }
                    }
                    pairing.iroh?.let { iroh ->
                        item(key = "ep-${pairing.hostId}") { Field("Endpoint", iroh.endpointId.take(16) + "…") }
                        item(key = "path-${pairing.hostId}") {
                            Field("Path", irohPaths[iroh.endpointId]?.description ?: "Not connected over Iroh")
                        }
                        item(key = "relay-${pairing.hostId}") {
                            Field("Relay", endpointDiag?.homeRelay ?: "none")
                        }
                        endpointDiag?.lastError?.let { lastErr ->
                            item(key = "diag-err-${pairing.hostId}") { Field("Last error", lastErr) }
                        }
                    }
                    item(key = "conn-${pairing.hostId}") {
                        Field(
                            "Connection",
                            when (state) {
                                ConnectionState.Connecting -> "connecting"
                                ConnectionState.Open -> "connected"
                                is ConnectionState.Offline -> "offline — ${state.reason}"
                            },
                        )
                    }
                    failure?.let { f ->
                        item(key = "fail-${pairing.hostId}") { Field("Last failure", "${timeAgo(f.atMillis, now)}: ${f.reason}") }
                    }
                    item(key = "enc-${pairing.hostId}") {
                        Field(
                            "Encryption",
                            when (pairing.address) {
                                is RiverPilotAddress.Pinned -> "TLS, pinned to this River Pilot’s certificate"
                                is RiverPilotAddress.Iroh -> "QUIC with TLS 1.3, to this River Pilot’s endpoint key"
                            },
                        )
                    }
                }
                item(key = "copy-diagnostics") {
                    TextButton(
                        onClick = {
                            runCatching {
                                context.getSystemService(ClipboardManager::class.java)
                                    ?.setPrimaryClip(ClipData.newPlainText("River Pilot diagnostics", model.diagnosticsReport()))
                                copiedDiagnostics = true
                            }
                        },
                        modifier = Modifier.testTag("copy-diagnostics"),
                    ) {
                        Text(
                            stringResource(
                                if (copiedDiagnostics) R.string.settings_diagnostics_copied
                                else R.string.settings_copy_diagnostics,
                            ),
                        )
                    }
                }
            }

            val diagnostics = listOfNotNull(model.startupError, error) + hosts.mapNotNull { it.error } + dashboardErrors.toSortedMap().values
            item(key = "diagnostics-heading") { Heading("Diagnostics") }
            if (diagnostics.isEmpty()) {
                item(key = "diagnostics-empty") {
                    Caption(stringResource(R.string.settings_diagnostics_empty))
                }
            } else {
                items(diagnostics) { line -> SelectionContainer { Text(line, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace) } }
            }
            item(key = "diagnostics-reconnect") {
                TextButton(
                    onClick = {
                        model.reconnect()
                        store.resync()
                    },
                    modifier = Modifier.testTag("advanced-reconnect"),
                ) { Text(stringResource(R.string.settings_reconnect)) }
            }

            item { Heading("Build") }
            item { Field("Version", BuildConfig.VERSION_NAME) }
        }
    }
}

@Composable
private fun SavedConversations(model: AppModel) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var size by remember { mutableStateOf<Long?>(null) }
    var clearing by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    suspend fun readSize() {
        size = model.store.savedCacheBytes()
    }
    LaunchedEffect(model) { readSize() }
    Column {
        Heading(stringResource(R.string.settings_saved_conversations))
        size?.let {
            Field(
                stringResource(R.string.settings_cache),
                stringResource(
                    R.string.settings_cache_usage,
                    Formatter.formatFileSize(context, it),
                    Formatter.formatFileSize(context, ThreadStore.CACHE_BUDGET_BYTES),
                ),
            )
        }
        TextButton(
            enabled = !clearing && (size ?: 0L) > 0,
            onClick = {
                clearing = true
                scope.launch {
                    try {
                        model.store.clearSavedCache()
                        readSize()
                        failed = false
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (problem: IOException) {
                        model.store.error.value = problem.message
                        failed = true
                    } finally {
                        clearing = false
                    }
                }
            },
        ) { Text(stringResource(if (clearing) R.string.settings_clearing else R.string.settings_clear_cache)) }
        Caption(stringResource(if (failed) R.string.settings_clear_failed else R.string.settings_cache_explanation))
    }
}

@Composable
private fun Heading(text: String) {
    Text(text, Modifier.padding(top = 12.dp), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
}

@Composable
private fun Field(
    label: String,
    value: String,
) {
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Text(label, style = MaterialTheme.typography.bodyMedium)
        Text(
            value,
            Modifier.weight(1f),
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/** `wss://host:port/client` as the user typed the address: `host:port`. */
private fun address(url: String): String =
    runCatching { java.net.URI(url) }.getOrNull()?.let { uri -> if (uri.port > 0) "${uri.host}:${uri.port}" else uri.host } ?: url

/** Scans a pairing code with the camera; the result pairs at once. */
@Composable
private fun rememberScanner(
    model: AppModel,
    onScanned: () -> Unit = {},
): () -> Unit {
    val launcher =
        rememberLauncherForActivityResult(ScanContract()) { result ->
            result.contents?.let { scanned ->
                onScanned()
                model.pair(scanned)
            }
        }
    return {
        launcher.launch(
            ScanOptions()
                .setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                .setPrompt("Scan the code in River Pilot’s Settings → Phones")
                .setBeepEnabled(false)
                .setOrientationLocked(false),
        )
    }
}

/**
 * Holds a pairing link in memory only (never `rememberSaveable`: the link carries a bearer code)
 * above any lazy item, and clears it only when a pairing attempt completes.
 */
@Composable
private fun rememberPairingLinkDraft(model: AppModel): MutableState<String> {
    val link = remember { mutableStateOf("") }
    var lastCompletions by remember { mutableIntStateOf(model.pairingCompletions) }
    LaunchedEffect(model.pairingCompletions) {
        if (model.pairingCompletions != lastCompletions) {
            lastCompletions = model.pairingCompletions
            link.value = ""
        }
    }
    return link
}

/**
 * Pairs this phone with a River Pilot: scan the code in River Pilot's Settings → Phones,
 * or paste its link. The first screen while the phone has nowhere to connect.
 */
@Composable
fun PairingScreen(model: AppModel) {
    val listState = rememberLazyListState()
    val scope = rememberCoroutineScope()
    var link by rememberPairingLinkDraft(model)
    val scrollToTop: () -> Unit = { scope.launch { listState.scrollToItem(0) } }
    val scan = rememberScanner(model, onScanned = scrollToTop)
    val state = model.pairingState
    val pairingConnection by model.pairingConnection.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val offlineReason =
        ((pairingConnection ?: connection) as? ConnectionState.Offline)
            ?.reason
            ?.takeIf { state is AppModel.PairingState.Pairing && state.digits == null }
    LaunchedEffect(state) {
        if (state !is AppModel.PairingState.Idle) {
            listState.scrollToItem(0)
        }
    }
    LaunchedEffect(offlineReason) {
        if (offlineReason != null) {
            listState.scrollToItem(0)
        }
    }
    Scaffold { padding ->
        LazyColumn(
            Modifier.padding(padding).fillMaxSize().testTag("pairing-list"),
            state = listState,
            contentPadding = pagePadding,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            item(key = "pairing-top") {
                Text(
                    "Connect to your River Pilot",
                    Modifier.testTag("pairing-top"),
                    style = MaterialTheme.typography.headlineSmall,
                )
            }
            model.notice?.let { notice ->
                item(key = "pairing-notice") {
                    Text(notice, color = StatusColors.waiting, modifier = Modifier.testTag("pairing-notice"))
                }
            }
            if (!model.connects && state !is AppModel.PairingState.Idle) {
                item(key = "pairing-status") { PairingStatus(model, state) }
            }
            item(key = "on-your-computer") { Heading("On your computer") }
            item(key = "step-1") { Text("1. In River Pilot, open Settings → Phones.") }
            item(key = "step-2") {
                Text(
                    "2. Turn on Allow phones to connect. An older River Pilot also asks for an address this phone can reach: the same Wi-Fi, Tailscale or WireGuard.",
                )
            }
            item(key = "step-3") { Text("3. Choose Pair a phone.") }
            item(key = "on-this-phone") { Heading("On this phone") }
            item(key = "pairing-form") {
                PairingForm(
                    model = model,
                    link = link,
                    onLinkChange = { link = it },
                    scan = scan,
                    onSubmitted = scrollToTop,
                )
            }
        }
    }
}

/**
 * The live pairing progress, 6-digit Allow confirmation, or failure, kept above the setup
 * instructions so every row sits above the fold without clobbering child tags (`pairing-digits`,
 * `pairing-offline`, `pairing-cancel`).
 */
@Composable
private fun PairingStatus(
    model: AppModel,
    state: AppModel.PairingState,
) {
    when (state) {
        AppModel.PairingState.Idle -> {}
        is AppModel.PairingState.Pairing ->
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                val digits = state.digits
                if (digits == null) {
                    Row(
                        Modifier.fillMaxWidth()
                            .testTag("pairing-progress")
                            .semantics(mergeDescendants = true) {},
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                        Text("Connecting to ${state.name}…")
                    }
                    PairingOffline(model)
                } else {
                    ConfirmOnComputer(state.name, digits)
                }
                TextButton(
                    onClick = model::cancelPairing,
                    modifier = Modifier.testTag("pairing-cancel"),
                ) {
                    Text("Cancel")
                }
            }
        is AppModel.PairingState.Failed ->
            Text(
                state.reason,
                color = MaterialTheme.colorScheme.error,
                modifier = Modifier.testTag("pairing-error"),
            )
    }
}

@Composable
private fun PairingForm(
    model: AppModel,
    link: String,
    onLinkChange: (String) -> Unit,
    scan: () -> Unit,
    onSubmitted: () -> Unit = {},
) {
    val context = LocalContext.current
    val pairing = model.pairingState is AppModel.PairingState.Pairing
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Button(onClick = scan, enabled = !pairing, modifier = Modifier.testTag("pairing-scan")) { Text("Scan the pairing code") }
        OutlinedTextField(
            value = link,
            onValueChange = onLinkChange,
            label = { Text("Or paste the pairing link") },
            textStyle = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
            modifier = Modifier.fillMaxWidth().testTag("pairing-link"),
        )
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            TextButton(
                onClick = {
                    val pasted =
                        runCatching {
                            context
                                .getSystemService(ClipboardManager::class.java)
                                ?.primaryClip
                                ?.takeIf { it.itemCount > 0 }
                                ?.getItemAt(0)
                                ?.text
                                ?.toString()
                        }.getOrNull()
                    if (!pasted.isNullOrEmpty()) onLinkChange(pasted)
                },
                enabled = !pairing,
                modifier = Modifier.testTag("pairing-paste"),
            ) {
                Text("Paste")
            }
            Spacer(Modifier.weight(1f))
            TextButton(
                onClick = {
                    onSubmitted()
                    model.pair(link)
                },
                enabled = link.isNotBlank() && !pairing,
                modifier = Modifier.testTag("pairing-connect"),
            ) {
                Text("Connect")
            }
        }
        Caption("The code works once, for a few minutes. Treat it like a password: anyone with it can pair their phone instead.")
    }
}

/**
 * What the user compares while the computer asks them to Allow this phone: the six digits this
 * connection shows, which the computer shows beside its Allow. They change with each connection.
 */
@Composable
private fun ConfirmOnComputer(
    name: String,
    digits: String,
) {
    Column(Modifier.testTag("pairing-confirm"), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(
            "Confirm on $name. It should show",
            Modifier.testTag("pairing-approval"),
            style = MaterialTheme.typography.bodyLarge,
        )
        Text(
            digits.chunked(3).joinToString(" "),
            Modifier
                .testTag("pairing-digits")
                // Read digit by digit, not as two numbers.
                .semantics { contentDescription = digits.toList().joinToString(" ") },
            style = MaterialTheme.typography.headlineMedium,
            fontFamily = FontFamily.Monospace,
        )
        Caption("Choose Allow there only if the digits match.")
    }
}

/** Why a pairing attempt has not reached its River Pilot yet, while it keeps trying. */
@Composable
private fun PairingOffline(model: AppModel) {
    val pairingConnection by model.pairingConnection.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val offline = (pairingConnection ?: connection) as? ConnectionState.Offline ?: return
    Text(
        "Not reached yet: ${offline.reason.trimEnd('.')}. Still trying; check that this phone is on a network that reaches the computer.",
        style = MaterialTheme.typography.bodySmall,
        color = MaterialTheme.colorScheme.error,
        modifier = Modifier.testTag("pairing-offline"),
    )
}

/** Dedicated "Add a computer" screen pushed from Settings, with full instructions and auto-dismiss on completion. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun AddComputerScreen(
    model: AppModel,
    onBack: () -> Unit,
) {
    val listState = rememberLazyListState()
    val scope = rememberCoroutineScope()
    var link by rememberPairingLinkDraft(model)
    val initialCompletions = remember { model.pairingCompletions }
    LaunchedEffect(model.pairingCompletions) {
        if (model.pairingCompletions != initialCompletions) onBack()
    }
    val scrollToTop: () -> Unit = { scope.launch { listState.scrollToItem(0) } }
    val scan = rememberScanner(model, onScanned = scrollToTop)
    val state = model.pairingState
    LaunchedEffect(state) {
        if (state !is AppModel.PairingState.Idle) listState.scrollToItem(0)
    }
    Scaffold(
        topBar = {
            CenterAlignedTopAppBar(
                expandedHeight = RiverPilotMetrics.topBarHeight,
                title = { Text("Add a computer", style = MaterialTheme.typography.titleMedium) },
                navigationIcon = {
                    IconButton(onClick = onBack, modifier = Modifier.testTag("add-computer-back")) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.inbox_back))
                    }
                },
            )
        },
    ) { padding ->
        LazyColumn(
            Modifier.padding(padding).fillMaxSize().testTag("add-computer-list"),
            state = listState,
            contentPadding = pagePadding,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (state !is AppModel.PairingState.Idle) {
                item(key = "pairing-status") { PairingStatus(model, state) }
            }
            val computerHeading = model.pairingTarget?.hostName?.let { "On $it" } ?: "On your computer"
            item(key = "on-your-computer") { Heading(computerHeading) }
            item(key = "step-1") { Text("1. In River Pilot, open Settings → Phones.") }
            item(key = "step-2") {
                Text(
                    "2. Turn on Allow phones to connect. An older River Pilot also asks for an address this phone can reach: the same Wi-Fi, Tailscale or WireGuard.",
                )
            }
            item(key = "step-3") { Text("3. Choose Pair a phone.") }
            item(key = "on-this-phone") { Heading("On this phone") }
            item(key = "pairing-form") {
                PairingForm(
                    model = model,
                    link = link,
                    onLinkChange = { link = it },
                    scan = scan,
                    onSubmitted = scrollToTop,
                )
            }
        }
    }
}

/** Asks before pairing with a link another app opened River Pilot with. */
@Composable
fun OfferedLinkDialog(
    model: AppModel,
    link: ai.river.pilot.kit.PairingLink,
) {
    val name = link.displayName("this River Pilot")
    AlertDialog(
        onDismissRequest = { model.offeredLink = null },
        title = { Text("Pair with $name?") },
        text = {
            Text(
                when (val address = link.address) {
                    is RiverPilotAddress.Pinned -> "This phone will connect to ${address(address.url)} and send it what you type. "
                    is RiverPilotAddress.Iroh ->
                        "This phone will connect to $name (endpoint ${address.endpointId.take(12)}…) and send it what you type. "
                } +
                    "Pair only with a code you just made in River Pilot’s Settings → Phones on your own computer.",
            )
        },
        // The link this dialog shows, not whichever link is offered when the button is tapped.
        confirmButton = { TextButton(onClick = { model.acceptOfferedLink(link) }, modifier = Modifier.testTag("offered-pair")) { Text("Pair") } },
        dismissButton = { TextButton(onClick = { model.offeredLink = null }) { Text("Cancel") } },
    )
}

/**
 * Non-blocking top banner showing a pairing attempt's progress, 6-digit approval code, or failure
 * over the screens of already-paired computers so they remain usable.
 */
@Composable
fun PairingBanner(model: AppModel) {
    val state = model.pairingState
    if (state is AppModel.PairingState.Idle) return
    Surface(
        modifier = Modifier.fillMaxWidth().testTag("pairing-banner"),
        color = MaterialTheme.colorScheme.surfaceContainerHigh,
        contentColor = MaterialTheme.colorScheme.onSurface,
    ) {
        Column(Modifier.statusBarsPadding().padding(horizontal = 16.dp, vertical = 10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            when (state) {
                AppModel.PairingState.Idle -> Unit
                is AppModel.PairingState.Pairing -> {
                    val digits = state.digits
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        if (digits == null) {
                            CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
                            Text("Pairing with ${state.name}…", Modifier.weight(1f))
                        } else {
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                Text("Confirm on ${state.name}. It should show", style = MaterialTheme.typography.bodyMedium)
                                Text(
                                    digits.chunked(3).joinToString(" "),
                                    Modifier.testTag("pairing-digits").semantics { contentDescription = digits.toList().joinToString(" ") },
                                    style = MaterialTheme.typography.titleLarge,
                                    fontFamily = FontFamily.Monospace,
                                )
                            }
                        }
                        TextButton(onClick = model::cancelPairing, modifier = Modifier.testTag("pairing-cancel")) { Text("Cancel") }
                    }
                    if (digits == null) PairingOffline(model)
                }
                is AppModel.PairingState.Failed -> {
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        Text(state.reason, Modifier.weight(1f).testTag("pairing-error"), color = MaterialTheme.colorScheme.error)
                        TextButton(onClick = model::dismissPairingFailure, modifier = Modifier.testTag("pairing-dismiss")) { Text("OK") }
                    }
                }
            }
            HorizontalDivider(thickness = 0.5.dp, color = RiverPilotPalette.border)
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
