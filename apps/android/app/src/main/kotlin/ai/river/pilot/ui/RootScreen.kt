package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.AppTab
import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionNotice
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DashboardSearch
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.PairingConnectionStatus
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.StopAllReport
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.cleanHostDisplayName
import ai.river.pilot.kit.isUnpairedHost
import ai.river.pilot.kit.mark
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.filterNotNull

private val rootControlSize = 34.dp
private val rootControlPadding = (RiverPilotMetrics.touchTarget - rootControlSize) / 2

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun RootScreen(model: AppModel) {
    model.offeredLink?.let { link -> OfferedLinkDialog(model, link) }
    if (!model.connects) {
        PairingScreen(model)
        return
    }
    Column(Modifier.fillMaxSize()) {
        // Non-blocking top banner while pairing another computer so already-paired computers stay usable.
        PairingBanner(model)
        Box(Modifier.weight(1f).fillMaxWidth()) {
            PairedShell(model)
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun PairedShell(model: AppModel) {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    var placement by rememberSaveable { mutableStateOf(Placement.Active) }
    val screens = rememberSaveableStateHolder()
    val route = model.route
    val tab = model.selectedTab

    var composing by rememberSaveable { mutableStateOf(false) }
    var questions by rememberSaveable { mutableStateOf(false) }
    // Keep search index and fleet data warm across thread/settings pushes so Back has zero flash.
    val fleet = remember(hosts) { ThreadTriage.fleet(hosts, includeBacklog = true) }
    val waitingCount = remember(fleet) { fleet.count { it.mark == ThreadMark.Waiting } }
    var cachedSearchIndex by remember { mutableStateOf<DashboardSearch?>(null) }

    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(model, lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) { model.dashboard.follow(model.store) }
    }

    if (model.showSettings) {
        BackHandler { model.showSettings = false }
        SettingsScreen(model, onDone = { model.showSettings = false })
        return
    }
    if (model.showAddComputer) {
        BackHandler { model.closeAddComputer() }
        AddComputerScreen(model, onBack = model::closeAddComputer)
        return
    }
    if (route != null) {
        BackHandler(onBack = model::back)
        val page = "thread/${route.host}/${route.thread}"
        DisposableEffect(route) {
            onDispose { if (!model.retains(route)) screens.removeState(page) }
        }
        screens.SaveableStateProvider(page) {
            ThreadScreen(
                model,
                route,
                onBack = model::back,
                onSettings = { model.showSettings = true },
            )
        }
        return
    }
    if (questions) {
        BackHandler { questions = false }
        Scaffold(topBar = {
            TopAppBar(
                expandedHeight = RiverPilotMetrics.topBarHeight,
                title = { Text(stringResource(R.string.inbox_title), style = MaterialTheme.typography.titleMedium) },
                navigationIcon = { IconButton(onClick = { questions = false }) { Icon(Icons.AutoMirrored.Filled.ArrowBack, stringResource(R.string.inbox_back)) } },
            )
        }) { padding ->
            Box(Modifier.padding(padding).consumeWindowInsets(padding).imePadding()) {
                screens.SaveableStateProvider("questions") { QuestionsScreen(model) }
            }
        }
        return
    }
    val keyboard = WindowInsets.ime.getBottom(LocalDensity.current) > 0
    val threads = tab == AppTab.Threads
    val page = if (tab == AppTab.Threads) "tab/Threads/$placement/${model.orderingHost}" else "tab/${tab.name}"
    var headerScrolled by remember(page) { mutableStateOf(false) }
    val pageColor = RiverPilotPalette.page
    val notices = remember { SnackbarHostState() }
    LaunchedEffect(model) {
        model.stopAllNotice.filterNotNull().collectLatest { message ->
            notices.currentSnackbarData?.dismiss()
            notices.showSnackbar(message)
            model.clearStopAllNotice(message)
        }
    }
    Scaffold(containerColor = pageColor, contentColor = MaterialTheme.colorScheme.onSurface,
        // Above the floating dock, which the page draws over its own content.
        snackbarHost = { SnackbarHost(notices, Modifier.padding(bottom = if (keyboard) 0.dp else floatingDockClearance)) },
        topBar = {
            Box(
                Modifier.fillMaxWidth().background(pageColor).windowInsetsPadding(TopAppBarDefaults.windowInsets)
                    .heightIn(min = RiverPilotMetrics.topBarHeight)
                    .padding(horizontal = RiverPilotMetrics.pageMargin - rootControlPadding),
                contentAlignment = Alignment.Center,
            ) {
                if (headerScrolled) {
                    Text(
                        when (tab) {
                            AppTab.Threads -> if (placement == Placement.Backlog) "Backlog" else stringResource(R.string.tab_threads)
                            AppTab.PullRequests -> stringResource(R.string.tab_pull_requests)
                            AppTab.Search -> stringResource(R.string.tab_search)
                        },
                        modifier = Modifier.padding(horizontal = RiverPilotMetrics.touchTarget).semantics { heading() },
                        style = MaterialTheme.typography.titleMedium, color = RiverPilotPalette.ink,
                        maxLines = 1, overflow = TextOverflow.Ellipsis,
                    )
                }
                val rootHostId = resolveRootHostId(model.orderingHost, hosts, model.pairings)
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                    Box(Modifier.weight(1f)) {
                        ConnectionStatus(
                            model, rootHostId, onSettings = { model.showSettings = true },
                            showHost = true, compact = headerScrolled,
                        )
                    }
                    if (threads) Box {
                        SidebarOptions(model, placement, { placement = it }, { questions = true })
                    }
                }
            }
        },
    ) { padding ->
        Box(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding()) {
            val bottomClearance = if (keyboard) 8.dp else floatingDockClearance
            Column(Modifier.fillMaxSize()) {
                UpdateBanner(model.updates)
                Box(Modifier.weight(1f).fillMaxWidth()) {
                    screens.SaveableStateProvider(page) {
                        when (tab) {
                            AppTab.Threads -> ThreadListScreen(model, placement, fleet, waitingCount, bottomClearance) { headerScrolled = it }
                            AppTab.PullRequests -> PullRequestsScreen(model, bottomClearance) { headerScrolled = it }
                            AppTab.Search -> SearchScreen(model, fleet, bottomClearance, cachedSearchIndex, { cachedSearchIndex = it }) { headerScrolled = it }
                        }
                    }
                }
            }
            if (!keyboard) FloatingDock(tab, waitingCount, model::select, { composing = true }, Modifier.align(Alignment.BottomCenter))
        }
    }
    if (composing) NewMessageSheet(model) { composing = false }
}

/** Choose the sidebar, its placement, or the cross-computer inbox; or stop every thread of the computer shown, and bring them back. */
@Composable
private fun SidebarOptions(
    model: AppModel,
    placement: Placement,
    onPlacement: (Placement) -> Unit,
    onQuestions: () -> Unit,
) {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val hostConnections by model.store.hostConnections.collectAsStateWithLifecycle()
    val pairedStatuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val stopAllBusy by model.stopAllBusy.collectAsStateWithLifecycle()
    var open by remember { mutableStateOf(false) }
    var stopHost by rememberSaveable { mutableStateOf<String?>(null) }
    var scopeDialogStop by rememberSaveable { mutableStateOf<Boolean?>(null) }
    val saved = model.orderingHost
    val unified = ThreadGrouping.isAllHosts(saved)
    val computerEntries = remember(hosts, model.pairings) { model.knownComputerEntries(hosts) }
    val multiComputer = computerEntries.size > 1
    val onlineHosts = remember(hosts, connection, hostConnections, pairedStatuses) {
        hosts.filter { it.online && effectiveHostConnection(it.id, connection, hostConnections, pairedStatuses) == ConnectionState.Open }.sortedBy { it.id }
    }
    val explicitTarget = when { !unified -> hosts.firstOrNull { it.id == saved }; !multiComputer -> hosts.singleOrNull(); else -> null }
    val reachable = (if (unified && multiComputer) onlineHosts.isNotEmpty() else explicitTarget != null && onlineHosts.any { it.id == explicitTarget.id }) && !stopAllBusy

    val pairedNames = remember(model.pairings) { model.pairings.associate { it.hostId to it.hostName } }
    val directHostIds: Set<String>? =
        remember(model.pairings, pairedStatuses) {
            when {
                pairedStatuses.isNotEmpty() -> pairedStatuses.filterValues { it.state == ConnectionState.Open }.keys
                model.pairings.isNotEmpty() -> model.pairings.mapTo(HashSet()) { it.hostId }
                else -> null
            }
        }
    fun runScope(isStop: Boolean, targets: List<HostState>) {
        model.runStopOrResumeAll(isStop, targets)
    }
    IconButton(onClick = { open = true }, modifier = Modifier.testTag("sidebar-options")) {
        Icon(
            painterResource(R.drawable.ic_sidebar_filter), contentDescription = stringResource(R.string.sidebar_options),
            modifier = Modifier.size(rootControlSize).background(RiverPilotPalette.card, CircleShape)
                .border(0.5.dp, RiverPilotPalette.border, CircleShape).padding(9.dp),
            tint = RiverPilotPalette.ink,
        )
    }
    DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
        DropdownMenuItem(text = { Text(stringResource(R.string.inbox_title), style = MaterialTheme.typography.titleMedium) }, onClick = { open = false; onQuestions() }, modifier = Modifier.testTag("needs-inbox"))
        HorizontalDivider()
        DropdownMenuItem(text = { Text(stringResource(R.string.sidebar_stop_threads)) }, enabled = reachable, onClick = {
            open = false
            when { explicitTarget != null -> stopHost = explicitTarget.id; onlineHosts.size == 1 -> stopHost = onlineHosts[0].id; onlineHosts.size > 1 -> scopeDialogStop = true }
        }, modifier = Modifier.testTag("stop-all"))
        DropdownMenuItem(
            text = { Text(stringResource(R.string.sidebar_resume_threads)) },
            enabled = reachable,
            modifier = Modifier.testTag("resume-all"),
            onClick = {
                open = false
                when { explicitTarget != null -> runScope(false, listOf(explicitTarget)); onlineHosts.size == 1 -> runScope(false, onlineHosts); onlineHosts.size > 1 -> scopeDialogStop = false }
            },
        )
        HorizontalDivider()
        val missing = !unified && computerEntries.none { it.id == saved }
        if (computerEntries.size > 1 || missing) {
            Choice(stringResource(R.string.sidebar_all_computers), selected = unified, modifier = Modifier.testTag("sidebar-host-all")) {
                model.chooseOrderingHost(ThreadGrouping.ALL_HOSTS)
                open = false
            }
            if (missing) Choice(stringResource(R.string.sidebar_saved), selected = true) { open = false }
            for (host in computerEntries) {
                val conn = effectiveHostConnection(host.id, connection, hostConnections, pairedStatuses)
                val statusDot =
                    when {
                        host.online && conn == ConnectionState.Open -> StatusColors.online
                        conn == ConnectionState.Connecting -> RiverPilotPalette.subtle
                        else -> MaterialTheme.colorScheme.outline
                    }
                Choice(cleanHostDisplayName(host.name) ?: stringResource(R.string.sidebar_mac), selected = !unified && host.id == saved, modifier = Modifier.testTag("sidebar-host-${host.id}"), statusColor = statusDot) {
                    model.chooseOrderingHost(host.id)
                    open = false
                }
            }
            HorizontalDivider()
        }
        for ((option, label) in listOf(Placement.Active to R.string.sidebar_active, Placement.Backlog to R.string.sidebar_backlog)) {
            Choice(stringResource(label), selected = placement == option) {
                onPlacement(option)
                open = false
            }
        }
    }
    scopeDialogStop?.let { isStop ->
        if (onlineHosts.isEmpty()) LaunchedEffect(isStop) { scopeDialogStop = null }
        else HostScopeDialog(onlineHosts, hosts, pairedNames, directHostIds, isStop, onDismiss = { scopeDialogStop = null }) { scopeDialogStop = null; runScope(isStop, it) }
    }
    if (stopHost != null) {
        val target = onlineHosts.firstOrNull { it.id == stopHost }
        if (target == null) {
            LaunchedEffect(stopHost) { stopHost = null }
        } else {
            StopAllDialog(target, hosts, pairedNames, directHostIds, onDismiss = { stopHost = null }) {
                stopHost = null
                runScope(true, listOf(target))
            }
        }
    }
}

@Composable
private fun HostScopeDialog(
    hosts: List<HostState>,
    allHosts: List<HostState>,
    pairedNames: Map<String, String>,
    directHostIds: Set<String>?,
    isStop: Boolean,
    onDismiss: () -> Unit,
    onConfirm: (List<HostState>) -> Unit,
) {
    var picked by rememberSaveable(isStop) { mutableStateOf<String?>(null) }
    val targets = when (picked) { null -> emptyList(); ThreadGrouping.ALL_HOSTS -> hosts; else -> hosts.filter { it.id == picked } }
    val prefix = if (isStop) "stop-all" else "resume-all"
    @Composable fun Option(label: String, detail: String?, selected: Boolean, tag: String, onSelect: () -> Unit) {
        Row(Modifier.fillMaxWidth().clickable(onClick = onSelect).padding(vertical = 4.dp).testTag(tag), verticalAlignment = Alignment.CenterVertically) {
            RadioButton(selected = selected, onClick = onSelect); Spacer(Modifier.width(8.dp))
            Column { Text(label, style = MaterialTheme.typography.bodyMedium); if (detail != null) Text(detail, style = MaterialTheme.typography.bodySmall, color = RiverPilotPalette.muted) }
        }
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(if (isStop) R.string.sidebar_stop_confirm else R.string.sidebar_resume_threads)) },
        text = {
            Column {
                Text(stringResource(if (isStop) R.string.sidebar_stop_choose_computer else R.string.sidebar_resume_choose_computer))
                Spacer(Modifier.size(8.dp))
                for (host in hosts) {
                    val (running, queued) = StopAllReport.counts(listOf(host), allHosts, directHostIds)
                    val detail = if (isStop) {
                        pluralStringResource(R.plurals.sidebar_stop_running, running, running) +
                            if (queued > 0) " · ${pluralStringResource(R.plurals.sidebar_stop_queued, queued, queued)}" else ""
                    } else null
                    Option(StopAllReport.pickerLabel(host, allHosts, pairedNames, directHostIds), detail, picked == host.id, "$prefix-host-${host.id}") { picked = host.id }
                }
                Option(stringResource(R.string.sidebar_all_computers), pluralStringResource(R.plurals.sidebar_online_computers, hosts.size, hosts.size), picked == ThreadGrouping.ALL_HOSTS, "$prefix-host-all") { picked = ThreadGrouping.ALL_HOSTS }
                if (isStop && targets.isNotEmpty()) {
                    Spacer(Modifier.size(8.dp))
                    Text(StopAllReport.confirmation(targets, allHosts, pairedNames, directHostIds), style = MaterialTheme.typography.bodySmall, color = RiverPilotPalette.muted)
                }
            }
        },
        confirmButton = {
            TextButton(onClick = { if (targets.isNotEmpty()) onConfirm(targets) }, enabled = targets.isNotEmpty(), modifier = Modifier.testTag("$prefix-confirm")) {
                Text(stringResource(if (isStop) R.string.sidebar_stop else R.string.sidebar_resume), color = if (isStop) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.primary)
            }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.common_cancel)) } },
    )
}

/** Says what Stop All will do on `host` before it does it, as the desktop's confirmation does. */
@Composable
private fun StopAllDialog(
    host: HostState,
    allHosts: List<HostState>,
    pairedNames: Map<String, String>,
    directHostIds: Set<String>?,
    onDismiss: () -> Unit,
    onConfirm: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.sidebar_stop_confirm)) },
        text = { Text(StopAllReport.confirmation(listOf(host), allHosts, pairedNames, directHostIds)) },
        confirmButton = { TextButton(onClick = onConfirm, modifier = Modifier.testTag("stop-all-confirm")) { Text(stringResource(R.string.sidebar_stop), color = MaterialTheme.colorScheme.error) } },
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.common_cancel)) } },
    )
}

@Composable
private fun Choice(
    label: String,
    selected: Boolean,
    modifier: Modifier = Modifier,
    statusColor: androidx.compose.ui.graphics.Color? = null,
    onClick: () -> Unit,
) {
    DropdownMenuItem(
        text = { Text(label) },
        leadingIcon = { RadioButton(selected = selected, onClick = null) },
        trailingIcon =
            statusColor?.let { color ->
                { Spacer(Modifier.size(8.dp).background(color, CircleShape)) }
            },
        modifier = modifier,
        onClick = onClick,
    )
}

/**
 * Resolves which computer the home-screen header's ConnectionStatus tracks, ignoring a stale or
 * unpaired `orderingHost` so the header never falls back to "River Pilot · Offline" while a
 * paired computer is online or saved.
 */
internal fun resolveRootHostId(
    orderingHost: String,
    hosts: List<HostState>,
    pairings: List<DirectPairing>,
): String? {
    if (ThreadGrouping.isAllHosts(orderingHost)) {
        val known = (hosts.map { it.id } + pairings.map { it.hostId }).toSet()
        return if (known.size > 1) null else known.firstOrNull()
    }
    return orderingHost.takeIf { id ->
        hosts.any { it.id == id } || pairings.any { it.hostId == id }
    } ?: hosts.firstOrNull { it.online }?.id
        ?: hosts.firstOrNull()?.id
        ?: pairings.firstOrNull()?.hostId
}

/**
 * Resolves `hostId`'s active-route connection state: `MultiRelay`'s per-host
 * route (`hostConnections[hostId]`, which stays open when reachable via a hub
 * proxy even if its direct pairing is offline) takes precedence over the direct
 * pairing slot status, falling back to aggregate `connection` for single-relay
 * transports.
 */
internal fun effectiveHostConnection(
    hostId: String,
    connection: ConnectionState,
    hostConnections: Map<String, ConnectionState> = emptyMap(),
    pairingStatuses: Map<String, PairingConnectionStatus> = emptyMap(),
): ConnectionState = hostConnections[hostId] ?: pairingStatuses[hostId]?.state ?: connection

/** Whether `host` has an open connection and is either synced or actively syncing its snapshot. */
internal fun isHostReachable(
    host: HostState,
    connection: ConnectionState,
    hostConnections: Map<String, ConnectionState> = emptyMap(),
    pairingStatuses: Map<String, PairingConnectionStatus> = emptyMap(),
): Boolean =
    effectiveHostConnection(host.id, connection, hostConnections, pairingStatuses) == ConnectionState.Open &&
        host.online && host.error == null && (host.snapshot != null || host.syncing)

/** Whether `host` is open, online, error-free, and has finished syncing its snapshot. */
internal fun isHostConnected(
    host: HostState,
    connection: ConnectionState,
    hostConnections: Map<String, ConnectionState> = emptyMap(),
    pairingStatuses: Map<String, PairingConnectionStatus> = emptyMap(),
): Boolean =
    effectiveHostConnection(host.id, connection, hostConnections, pairingStatuses) == ConnectionState.Open &&
        host.online && host.error == null && host.snapshot != null && !host.syncing

internal fun isHostSyncing(
    host: HostState,
    connection: ConnectionState,
    hostConnections: Map<String, ConnectionState> = emptyMap(),
    pairingStatuses: Map<String, PairingConnectionStatus> = emptyMap(),
): Boolean =
    effectiveHostConnection(host.id, connection, hostConnections, pairingStatuses) == ConnectionState.Open &&
        host.online && host.error == null && (host.syncing || host.snapshot == null)

/** The settings button; after a sustained outage it says so instead. */
@Composable
fun ConnectionStatus(
    model: AppModel,
    hostId: String?,
    onSettings: () -> Unit,
    showHost: Boolean = false,
    compact: Boolean = false,
    nowMillis: () -> Long = System::currentTimeMillis,
) {
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val hostConnections by model.store.hostConnections.collectAsStateWithLifecycle()
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val pairingStatuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val pairedHostIds = remember(model.pairings) { model.pairings.mapTo(HashSet()) { it.hostId } }
    val unpaired = hostId != null && isUnpairedHost(hostId, hosts, pairedHostIds, connection)
    val reachable =
        !unpaired &&
            hosts.any {
                (hostId == null || it.id == hostId) &&
                    isHostReachable(it, connection, hostConnections, pairingStatuses)
            }
    val connected =
        !unpaired &&
            hosts.any {
                (hostId == null || it.id == hostId) &&
                    isHostConnected(it, connection, hostConnections, pairingStatuses)
            }
    val syncing = !unpaired && !connected && reachable
    var notice by remember(hostId) { mutableStateOf(ConnectionNotice()) }
    var now by remember(hostId) { mutableLongStateOf(nowMillis()) }
    LaunchedEffect(hostId, reachable, unpaired) {
        now = nowMillis()
        notice = notice.update(reachable || unpaired, now)
        while (!reachable && !unpaired) {
            now = nowMillis()
            delay(1_000)
        }
    }
    val offline = !unpaired && !reachable && notice.isVisible(now)
    val host = hosts.firstOrNull { it.id == hostId } ?: hosts.firstOrNull().takeIf { hostId == null }
    val pairedName = hostId?.let { model.pairingFor(it)?.hostName }
    var showingOffline by rememberSaveable(hostId) { mutableStateOf(false) }
    LaunchedEffect(unpaired) {
        if (unpaired) showingOffline = false
    }
    val knownCount = remember(hosts, model.pairings) { (hosts.map { it.id } + model.pairings.map { it.hostId }).toSet().size }
    val hostName = if (hostId == null && knownCount > 1) stringResource(R.string.sidebar_all_computers) else cleanHostDisplayName(host?.name) ?: cleanHostDisplayName(pairedName) ?: stringResource(R.string.app_name)
    if (showHost) {
        val state = stringResource(when {
            offline -> R.string.connection_offline
            connected -> R.string.connection_connected
            syncing -> R.string.connection_syncing
            else -> R.string.connection_connecting
        })
        val settingsLabel = stringResource(if (offline) R.string.connection_settings else R.string.nav_settings)
        val dot = when {
            offline -> RiverPilotPalette.error
            connected -> RiverPilotPalette.success
            else -> RiverPilotPalette.subtle
        }
        val touchTarget = if (compact) Modifier.size(RiverPilotMetrics.touchTarget) else Modifier.heightIn(min = RiverPilotMetrics.touchTarget)
        TextButton(
            onClick = { if (offline) showingOffline = true else onSettings() },
            contentPadding = PaddingValues(horizontal = rootControlPadding),
            modifier = touchTarget.testTag("settings").semantics {
                contentDescription = hostName
                stateDescription = state
                onClick(label = settingsLabel, action = null)
            },
        ) {
            Box(Modifier.size(rootControlSize).background(RiverPilotPalette.ink, CircleShape), contentAlignment = Alignment.Center) {
                Icon(painterResource(R.drawable.ic_river_pilot_mark), null, Modifier.size(18.dp), tint = RiverPilotPalette.page)
                Spacer(Modifier.align(Alignment.BottomEnd).offset(x = 1.dp, y = 1.dp)
                    .size(13.dp).background(RiverPilotPalette.page, CircleShape).padding(2.dp).background(dot, CircleShape))
            }
            if (!compact) {
                Spacer(Modifier.width(8.dp))
                Text(hostName, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.titleSmall,
                    color = RiverPilotPalette.ink, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Spacer(Modifier.width(6.dp))
                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, Modifier.size(16.dp), tint = RiverPilotPalette.muted)
            }
        }
    } else if (offline) {
        TextButton(onClick = { showingOffline = true }, modifier = Modifier.testTag("settings")) {
            Text(stringResource(R.string.connection_host_offline, hostName), maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
    } else {
        IconButton(onClick = onSettings, modifier = Modifier.testTag("settings")) {
            Icon(Icons.Filled.Settings, contentDescription = stringResource(R.string.nav_settings))
        }
    }
    if (showingOffline) OfflineSheet(model, hostId, onDismiss = { showingOffline = false }, onSettings = {
        showingOffline = false
        onSettings()
    })
}

@Composable
internal fun rememberRootListState(onHeaderScrolled: (Boolean) -> Unit): LazyListState {
    val state = rememberLazyListState()
    val threshold = with(LocalDensity.current) { 96.dp.roundToPx() }
    val scrolled by remember(state, threshold) {
        derivedStateOf { state.firstVisibleItemIndex > 0 || state.firstVisibleItemScrollOffset > threshold }
    }
    LaunchedEffect(scrolled) { onHeaderScrolled(scrolled) }
    return state
}
