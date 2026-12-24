package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.Action
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DashboardPR
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.ImportantThreads
import ai.river.pilot.kit.PairingConnectionStatus
import ai.river.pilot.kit.NewThreadOptions
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.PlacementConfirmation
import ai.river.pilot.kit.PlacementUndo
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.MarkShape
import ai.river.pilot.kit.MarkTone
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.ThreadWait
import ai.river.pilot.kit.cleanHostDisplayName
import ai.river.pilot.kit.WarpSection
import ai.river.pilot.kit.placementActions
import ai.river.pilot.kit.placementConfirmation
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.AnimationVector1D
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.key
import androidx.compose.runtime.State
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.layout.layout
import kotlin.math.roundToInt
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.progressSemantics
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.time.Instant
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun Refreshable(onRefresh: () -> Unit, isRefreshing: Boolean = false, content: @Composable () -> Unit) {
    PullToRefreshBox(isRefreshing = isRefreshing, onRefresh = onRefresh, modifier = Modifier.fillMaxSize()) { content() }
}

internal sealed interface SyncBannerState {
    enum class Kind { Syncing, Connecting, Offline }
    val isBusy: Boolean get() = this is Syncing || this is Connecting || (this is HostStatus && kind != Kind.Offline)
    data object Syncing : SyncBannerState
    data object Connecting : SyncBannerState
    data class SyncError(val hostId: String?, val hostName: String? = null, val count: Int = 1) : SyncBannerState
    data class HostStatus(val kind: Kind, val hostName: String?, val count: Int) : SyncBannerState
}

internal sealed interface ThreadListEmptyState {
    data object Syncing : ThreadListEmptyState
    data object Connecting : ThreadListEmptyState
    data class Unavailable(val retryHostId: String?) : ThreadListEmptyState
    data class Offline(val retryHostId: String?) : ThreadListEmptyState
    data object Empty : ThreadListEmptyState
}

/**
 * Whether `hostId`'s `Connecting` state comes solely from automatic background retries rather than
 * an initial connect or an explicit user/foreground reconnect. Proxied computers have no direct
 * slot entry, so once their hub drops from `hostConnections` they fall back to the aggregate
 * connection and inherit retrying from the active pairing slots.
 */
private fun isBackgroundRetrying(
    hostId: String?,
    hostConnections: Map<String, ConnectionState>,
    pairingStatuses: Map<String, PairingConnectionStatus>,
): Boolean {
    hostId?.let { id ->
        pairingStatuses[id]?.let { return it.retrying }
        if (hostConnections[id] != null) return false
    }
    val connecting = pairingStatuses.values.filter { it.state == ConnectionState.Connecting }
    return if (connecting.isNotEmpty()) connecting.all { it.retrying }
    else pairingStatuses.isNotEmpty() && pairingStatuses.values.all { it.retrying }
}

/** Never claims "No threads" while the host has no snapshot and is connecting, syncing, or offline. */
internal fun resolveThreadListEmptyState(
    hosts: List<HostState>,
    connection: ConnectionState,
    hostConnections: Map<String, ConnectionState> = emptyMap(),
    pairingStatuses: Map<String, PairingConnectionStatus> = emptyMap(),
    hasPairings: Boolean = false,
    fallbackHostId: String? = null,
): ThreadListEmptyState {
    if (hosts.isEmpty()) {
        val state =
            fallbackHostId?.let { effectiveHostConnection(it, connection, hostConnections, pairingStatuses) }
                ?: connection
        val retrying = isBackgroundRetrying(fallbackHostId, hostConnections, pairingStatuses)
        return when {
            state == ConnectionState.Connecting && !retrying -> ThreadListEmptyState.Connecting
            hasPairings || state is ConnectionState.Offline -> ThreadListEmptyState.Offline(fallbackHostId)
            else -> ThreadListEmptyState.Empty
        }
    }
    if (hosts.any { isHostSyncing(it, connection, hostConnections, pairingStatuses) }) return ThreadListEmptyState.Syncing
    if (hosts.any { it.snapshot == null && it.error == null && effectiveHostConnection(it.id, connection, hostConnections, pairingStatuses) == ConnectionState.Connecting && !isBackgroundRetrying(it.id, hostConnections, pairingStatuses) }) {
        return ThreadListEmptyState.Connecting
    }
    val anySnapshot = hosts.any { it.snapshot != null && it.error == null }
    val errored = hosts.filter { it.error != null }
    return when {
        !anySnapshot && errored.isNotEmpty() -> ThreadListEmptyState.Unavailable(errored.singleOrNull()?.id)
        !anySnapshot -> ThreadListEmptyState.Offline(hosts.singleOrNull()?.id)
        else -> ThreadListEmptyState.Empty
    }
}

internal fun resolveThreadListEmptyState(
    host: HostState?, connection: ConnectionState, hostConnections: Map<String, ConnectionState> = emptyMap(),
    pairingStatuses: Map<String, PairingConnectionStatus> = emptyMap(), hasPairings: Boolean = false, fallbackHostId: String? = null,
): ThreadListEmptyState = resolveThreadListEmptyState(listOfNotNull(host), connection, hostConnections, pairingStatuses, hasPairings, fallbackHostId)

/** Include paired computers that have not announced themselves yet, but not automatic retries. */
internal fun resolveSyncActivity(
    hosts: List<HostState>, connection: ConnectionState,
    hostConnections: Map<String, ConnectionState>, pairingStatuses: Map<String, PairingConnectionStatus>,
): SyncBannerState? {
    val syncing = hosts.filter { isHostSyncing(it, connection, hostConnections, pairingStatuses) }
    if (syncing.isNotEmpty()) return if (hosts.size == 1) SyncBannerState.Syncing else SyncBannerState.HostStatus(SyncBannerState.Kind.Syncing, cleanHostDisplayName(syncing.singleOrNull()?.name), syncing.size)
    val connecting = hosts.filter { !it.online && it.error == null && effectiveHostConnection(it.id, connection, hostConnections, pairingStatuses) == ConnectionState.Connecting && !isBackgroundRetrying(it.id, hostConnections, pairingStatuses) }
    if (connecting.isEmpty()) return null
    return if (hosts.size == 1) SyncBannerState.Connecting else SyncBannerState.HostStatus(SyncBannerState.Kind.Connecting, cleanHostDisplayName(connecting.singleOrNull()?.name), connecting.size)
}

private fun HostState.awaitingInitialSync(statuses: Map<String, PairingConnectionStatus>): Boolean =
    syncGeneration == 0 && error == null && statuses[id]?.suspended != true

/** Suppress a duplicate notice when the empty state already explains the problem. */
internal fun resolveSyncBannerState(
    hosts: List<HostState>,
    connection: ConnectionState,
    hostConnections: Map<String, ConnectionState> = emptyMap(),
    pairingStatuses: Map<String, PairingConnectionStatus> = emptyMap(),
    hasRows: Boolean,
    emptyState: ThreadListEmptyState,
    opening: Boolean = false,
): SyncBannerState? {
    if (hosts.isEmpty() || (!hasRows && emptyState != ThreadListEmptyState.Empty)) return null
    val multi = hosts.size > 1
    val errored = hosts.filter { it.error != null }
    if (errored.isNotEmpty()) return if (!multi) SyncBannerState.SyncError(errored[0].id) else SyncBannerState.SyncError(errored.singleOrNull()?.id, cleanHostDisplayName(errored.singleOrNull()?.name), errored.size)
    if (multi) {
        val offline = hosts.filter {
            if (opening && it.awaitingInitialSync(pairingStatuses)) return@filter false
            val state = effectiveHostConnection(it.id, connection, hostConnections, pairingStatuses)
            if (state == ConnectionState.Connecting) isBackgroundRetrying(it.id, hostConnections, pairingStatuses)
            else !it.online || state != ConnectionState.Open
        }
        if (offline.isNotEmpty() && (hasRows || offline.size < hosts.size)) return SyncBannerState.HostStatus(SyncBannerState.Kind.Offline, cleanHostDisplayName(offline.singleOrNull()?.name), offline.size)
    }
    return resolveSyncActivity(hosts, connection, hostConnections, pairingStatuses)
}

internal fun resolveSyncBannerState(
    host: HostState?, connection: ConnectionState, hostConnections: Map<String, ConnectionState> = emptyMap(),
    pairingStatuses: Map<String, PairingConnectionStatus> = emptyMap(), hasRows: Boolean, emptyState: ThreadListEmptyState,
): SyncBannerState? = resolveSyncBannerState(listOfNotNull(host), connection, hostConnections, pairingStatuses, hasRows, emptyState)

@Composable
internal fun syncLabel(state: SyncBannerState): String = when (state) {
        SyncBannerState.Syncing -> stringResource(R.string.sync_banner_syncing)
        SyncBannerState.Connecting -> stringResource(R.string.sync_banner_connecting)
        is SyncBannerState.SyncError -> when {
            state.count > 1 -> pluralStringResource(R.plurals.sync_banner_error_many, state.count, state.count)
            state.hostName != null -> stringResource(R.string.sync_banner_error_host, state.hostName)
            else -> stringResource(R.string.sync_banner_error)
        }
        is SyncBannerState.HostStatus -> when (state.kind) {
            SyncBannerState.Kind.Syncing -> if (state.count > 1 || state.hostName == null) pluralStringResource(R.plurals.sync_banner_syncing_many, state.count, state.count) else stringResource(R.string.sync_banner_syncing_host, state.hostName)
            SyncBannerState.Kind.Connecting -> if (state.count > 1 || state.hostName == null) pluralStringResource(R.plurals.sync_banner_connecting_many, state.count, state.count) else stringResource(R.string.sync_banner_connecting_host, state.hostName)
            SyncBannerState.Kind.Offline -> if (state.count > 1 || state.hostName == null) pluralStringResource(R.plurals.sync_banner_many_offline, state.count, state.count) else stringResource(R.string.sync_banner_host_offline, state.hostName)
        }
    }

@Composable
internal fun ThreadListSyncBanner(state: SyncBannerState, onRetry: ((String?) -> Unit)? = null) {
    val text = syncLabel(state)
    val isError = state is SyncBannerState.SyncError
    Surface(
        modifier = Modifier.fillMaxWidth().padding(bottom = 10.dp).testTag("sync-banner")
            .semantics { liveRegion = LiveRegionMode.Polite },
        color = RiverPilotPalette.card,
        contentColor = if (isError) MaterialTheme.colorScheme.error else RiverPilotPalette.primaryText,
        shape = RoundedCornerShape(14.dp),
        border = BorderStroke(0.5.dp, RiverPilotPalette.border),
    ) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                text, Modifier.weight(1f), style = MaterialTheme.typography.bodySmall,
                fontWeight = FontWeight.Medium,
                color = if (isError) MaterialTheme.colorScheme.error else RiverPilotPalette.muted,
                maxLines = 1, overflow = TextOverflow.Ellipsis,
            )
            if (state is SyncBannerState.SyncError && onRetry != null) {
                TextButton(onClick = hapticClick { onRetry(state.hostId) }, modifier = Modifier.testTag("sync-banner-retry")) {
                    Text("Retry")
                }
            }
        }
    }
}

@Composable
internal fun PlacementHeading(label: Int, onShowActive: () -> Unit) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Text(stringResource(label), Modifier.weight(1f).semantics { heading() }, style = MaterialTheme.typography.titleMedium)
        TextButton(onClick = hapticClick(action = onShowActive), modifier = Modifier.testTag("show-active")) { Text(stringResource(R.string.sidebar_show_active)) }
    }
}

/** The sidebar can include known computers without a current snapshot. */
internal data class ThreadComputers(
    val hosts: List<HostState>,
    val entries: List<HostState>,
    val selected: String,
    val pairedNames: Map<String, String>,
    val connection: ConnectionState,
    val hostConnections: Map<String, ConnectionState>,
    val pairingStatuses: Map<String, PairingConnectionStatus>,
    val silentSince: Map<String, String> = emptyMap(),
) {
    val unified = ThreadGrouping.isAllHosts(selected)
    val shown = if (unified) entries else entries.filter { it.id == selected }
    val activity get() = resolveSyncActivity(shown, connection, hostConnections, pairingStatuses)
    val liveHosts = hosts.mapNotNullTo(mutableSetOf()) { host ->
        host.id.takeIf { !host.hubCopy && isHostConnected(host, connection, hostConnections, pairingStatuses) }
    }
}

@Composable
internal fun rememberThreadComputers(model: AppModel): ThreadComputers {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val hostConnections by model.store.hostConnections.collectAsStateWithLifecycle()
    val statuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val names = remember(model.pairings) { model.pairings.associate { it.hostId to it.hostName } }
    val entries = remember(hosts, model.pairings) { model.knownComputerEntries(hosts) }
    val selected = model.orderingHost
    val silence by model.store.silentSince.collectAsStateWithLifecycle()
    return remember(hosts, entries, selected, names, connection, hostConnections, statuses, silence) {
        ThreadComputers(hosts, entries, selected, names, connection, hostConnections, statuses, silence)
    }
}

internal class ThreadRowActions(
    val selected: () -> ThreadKey?,
    val open: (ThreadKey) -> Unit,
    val peek: (ThreadKey) -> Unit,
    val rename: (ThreadKey) -> Unit,
    val notifications: (ThreadKey) -> ThreadNotificationOptions?,
)

@Composable
fun ThreadListScreen(
    model: AppModel,
    placement: Placement,
    bottomClearance: Dp,
    notices: SnackbarHostState? = null,
    onShowActive: () -> Unit,
) {
    val computers = rememberThreadComputers(model)
    val hosts = computers.hosts
    val selected = computers.selected
    var peek by remember(selected, placement) { mutableStateOf<ThreadKey?>(null) }
    var renaming by remember(selected, placement) { mutableStateOf<ThreadKey?>(null) }
    peek?.let { key ->
        // A split detail already retains its transcript. Dismissing Peek must not release it.
        if (model.route != key) RetainInboxTranscript(model.store, key)
        InboxPeek(model, key, onClose = { peek = null })
    }
    renaming?.let { key -> RenameThreadDialog(model.store, key) { renaming = null } }
    val rows = remember(model, selected, placement) {
        ThreadRowActions({ model.route }, model::selectThread, { peek = it }, { renaming = it }, model.alerts::options)
    }
    val moves by model.store.placementUndo.moves.collectAsStateWithLifecycle()
    val busy = remember(moves) { moves.filter { it.pending || it.undoing }.mapTo(HashSet()) { it.key } }
    val dashboardRows = model.dashboardRows()
    val pullRequests = remember(dashboardRows) { openThreadPRs(dashboardRows) }
    if (placement == Placement.Retired) {
        RetiredThreads(model, computers, bottomClearance, onShowActive, rows, busy, pullRequests)
        return
    }
    val preferredHostId = remember(hosts, model.pairings) { model.unifiedOrderingHost(hosts) }
    val pairedNames = computers.pairedNames
    var startHost by rememberSaveable { mutableStateOf<String?>(null) }
    var startWarp by rememberSaveable { mutableStateOf<String?>(null) }
    var arrangingHostId by rememberSaveable(selected, placement) { mutableStateOf<String?>(null) }
    var renameWarpId by rememberSaveable(selected, placement) { mutableStateOf<String?>(null) }
    var confirmingMove by remember(selected, placement) { mutableStateOf<Pair<String, PlacementConfirmation>?>(null) }
    val scope = rememberCoroutineScope()
    ThreadListContent(
        computers, placement, bottomClearance, rows, preferredHostId, pullRequests, busy,
        opening = model.startupGrace,
        collapsed = model.collapsedWarps,
        foldIdle = placement == Placement.Active && model.foldIdleThreads,
        important = model.importantThreads,
        onToggleImportant = model::toggleImportant,
        onShowActive = onShowActive,
        onRefresh = model.store::resync,
        onReconnect = { model.reconnect(it); model.store.resync(it) },
        onToggle = model::toggleWarp,
        onStart = { host, warp -> startHost = host; startWarp = warp },
        onArrange = { host, warp -> arrangingHostId = host; renameWarpId = warp },
        onAction = { host, action -> scope.launch { model.store.act(host, action) } },
        onSetPlacement = { row, target, reversible ->
            if (target != Placement.Active && reversible) {
                model.store.placementUndo.place(row.key, row.thread.placement, target, model::hasUnsentWork)
            } else if (target != Placement.Active) {
                placementConfirmation(row.thread, target, hosts, row.hostId)?.let {
                    confirmingMove = row.hostId to it
                }
            } else {
                scope.launch {
                    try {
                        model.store.performAction(row.hostId, Action.SetPlacement(row.thread.id, target))
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (failure: Exception) {
                        notices?.showSnackbar(failure.message ?: "Could not update thread placement.")
                    }
                }
            }
        },
        savedDrafts = {
            val drafts by model.recoveredDrafts.collectAsStateWithLifecycle()
            if (drafts.isNotEmpty()) {
                TextButton(
                    onClick = { model.settingsEntry = SettingsPage.Drafts },
                    modifier = Modifier.padding(horizontal = listInset).testTag("open-saved-drafts"),
                ) { Text(stringResource(R.string.draft_saved_drafts)) }
            }
        },
    )
    startHost?.let { id ->
        NewMessageSheet(model, NewThreadOptions(id, startWarp)) { startHost = null; startWarp = null }
    }
    arrangingHostId?.let { targetHostId ->
        if (hosts.firstOrNull { it.id == targetHostId }?.snapshot?.capabilities?.warpEdits == true) {
            val hostSections = remember(hosts, targetHostId, placement, pairedNames) {
                ThreadTriage.arrangeSections(ThreadTriage.sections(hosts, targetHostId, placement, pairedHostNames = pairedNames))
            }
            ArrangeWarpsSheet(model, targetHostId, placement, hostSections, renameWarpId) {
                arrangingHostId = null
                renameWarpId = null
            }
        }
    }
    confirmingMove?.let { (hostId, confirmation) ->
        PlacementConfirmDialog(
            confirmation = confirmation,
            thread = hosts.firstOrNull { it.id == hostId }?.snapshot?.threads?.firstOrNull { it.id == confirmation.thread.id } ?: confirmation.thread,
            onDismiss = { confirmingMove = null },
            onConfirm = {
                val rootKey = ThreadKey(hostId, confirmation.thread.id)
                if (model.store.host(hostId)?.snapshot?.capabilities?.placementUndo == true) {
                    model.store.placementUndo.place(rootKey, confirmation.thread.placement, confirmation.target, model::hasUnsentWork)
                    return@PlacementConfirmDialog
                }
                if (confirmation.target == Placement.Retired) {
                    if (model.hasUnsentWork(listOf(rootKey))) {
                        throw IllegalStateException(PlacementUndo.UNSENT_WORK)
                    }
                    val descendants = confirmation.familyKeys - rootKey
                    if (descendants.isNotEmpty() && model.hasUnsentWork(descendants)) {
                        throw IllegalStateException(
                            "A subthread has an unsent message or draft. Send, copy, or clear it before retiring this thread."
                        )
                    }
                }
                model.store.performAction(hostId, Action.SetPlacement(confirmation.thread.id, confirmation.target))
            },
        )
    }
}

@Composable
internal fun ThreadListContent(
    computers: ThreadComputers,
    placement: Placement,
    bottomClearance: Dp,
    rows: ThreadRowActions,
    preferredHostId: String?,
    pullRequests: Map<ThreadKey, List<DashboardPR>>,
    busy: Set<ThreadKey>,
    collapsed: Set<String>,
    foldIdle: Boolean,
    important: Set<ThreadKey> = emptySet(),
    onToggleImportant: ((ThreadKey) -> Unit)? = null,
    onShowActive: () -> Unit,
    onRefresh: (String?) -> Unit,
    onReconnect: (String?) -> Unit,
    onToggle: (String) -> Unit,
    onStart: (String, String?) -> Unit,
    onArrange: (String, String?) -> Unit,
    onAction: (String, Action) -> Unit,
    onSetPlacement: (ThreadRow, Placement, Boolean) -> Unit,
    savedDrafts: @Composable () -> Unit = {},
    initialRowMenu: ThreadKey? = null,
    initialWarpMenu: String? = null,
    opening: Boolean = false,
) {
    val (hosts, _, selected, pairedNames, connection, hostConnections, pairingStatuses) = computers
    val unified = computers.unified
    val shownHosts = computers.shown
    val host = if (unified) null else shownHosts.firstOrNull()
    val fallbackHostId = selected.takeIf { !unified && it in pairedNames } ?: pairedNames.keys.firstOrNull()
    val sections = remember(hosts, selected, preferredHostId, placement, pairedNames, computers.liveHosts) {
        if (unified) ThreadTriage.sections(hosts, null, placement, preferredHostId, pairedNames, computers.liveHosts)
        else host?.let { ThreadTriage.sections(hosts, it.id, placement, pairedHostNames = pairedNames, liveHosts = computers.liveHosts) }.orEmpty()
    }
    val importantRows = remember(sections, important, placement) {
        ImportantThreads.rows(sections, important, placement)
    }
    val showHost = remember(sections) { sections.asSequence().flatMap { it.rows.asSequence() }.map { it.hostId }.toSet().size > 1 }
    var expanded by remember(selected, placement) { mutableStateOf(emptySet<String>()) }
    val moving = key(selected, placement) { rememberReveals { it !in collapsed } }
    val quietMoving = key(selected, placement, foldIdle) { rememberReveals { it in expanded } }
    // Only the animating group needs a single clip. Measure at most one screen of its rows.
    val windowHeight = LocalWindowInfo.current.containerSize.height
    val visibleRows = with(LocalDensity.current) { windowHeight / threadRowHeight.roundToPx() + 2 }
    val folds = remember(sections, foldIdle) {
        val now = Instant.now()
        sections.associate { it.id to ThreadTriage.fold(it.rows, false, now, foldIdle = foldIdle) }
    }
    // LazyColumn may remeasure before this composable runs again. Use one snapshot for
    // the expanded rows and their clip so a closing list never gets a frame without its clip.
    val quietReveals = quietMoving.toMap()
    val unfolded = expanded + quietReveals.keys
    val fullMembers = remember(sections, folds, unfolded) {
        val now = Instant.now()
        sections.filter { it.id in unfolded && folds.getValue(it.id).quiet > 0 }
            .associate { it.id to ThreadTriage.fold(it.rows, true, now, foldIdle = false).members }
    }
    // A sidebar can show a paired computer's rows before that computer announces itself.
    val owners = remember(computers.entries) { computers.entries.associateBy { it.id } }
    val liveHosts = computers.liveHosts
    val fullRowIds = remember(hosts) { hosts.associate { h -> h.id to h.snapshot?.threads.orEmpty().mapTo(HashSet()) { it.id } } }
    val emptyState = remember(shownHosts, connection, hostConnections, pairingStatuses, pairedNames.isNotEmpty(), fallbackHostId, opening) {
        val state = resolveThreadListEmptyState(shownHosts, connection, hostConnections, pairingStatuses, pairedNames.isNotEmpty(), fallbackHostId)
        when {
            !opening -> state
            state is ThreadListEmptyState.Offline && shownHosts.all { it.awaitingInitialSync(pairingStatuses) } -> ThreadListEmptyState.Connecting
            state == ThreadListEmptyState.Empty && shownHosts.none { it.error != null || pairingStatuses[it.id]?.suspended == true } &&
                shownHosts.any { it.snapshot == null && it.awaitingInitialSync(pairingStatuses) } -> ThreadListEmptyState.Connecting
            else -> state
        }
    }
    val loading = emptyState == ThreadListEmptyState.Connecting || emptyState == ThreadListEmptyState.Syncing
    val syncBanner = remember(shownHosts, connection, hostConnections, pairingStatuses, sections.isNotEmpty(), emptyState, opening) {
        resolveSyncBannerState(shownHosts, connection, hostConnections, pairingStatuses, sections.isNotEmpty(), emptyState, opening)
    }
    fun retrySync(id: String?) {
        for (owner in shownHosts) {
            if (owner.error == null || (id != null && owner.id != id)) continue
            val open = effectiveHostConnection(owner.id, connection, hostConnections, pairingStatuses) == ConnectionState.Open
            if (owner.online && open) onRefresh(owner.id) else onReconnect(owner.id)
        }
    }
    Refreshable(onRefresh = { onRefresh(host?.id) }) {
        LazyColumn(Modifier.fillMaxSize().testTag("thread-list"), contentPadding = PaddingValues(bottom = bottomClearance),
            verticalArrangement = if (sections.isEmpty() && !loading) EmptyPageArrangement else Arrangement.Top) {
            if (placement == Placement.Backlog) item(key = "placement") {
                Box(Modifier.padding(horizontal = listInset)) { PlacementHeading(R.string.sidebar_backlog, onShowActive) }
            }
            if (placement == Placement.Active) item(key = "saved-drafts") { savedDrafts() }
            if (syncBanner != null && !syncBanner.isBusy) item(key = "sync") {
                Box(Modifier.padding(horizontal = listInset)) {
                    ThreadListSyncBanner(syncBanner, ::retrySync)
                }
            }
            if (sections.isEmpty()) {
                item {
                    val area = Modifier.padding(horizontal = listInset)
                    when (val state = emptyState) {
                        ThreadListEmptyState.Syncing -> ThreadPlaceholders(stringResource(R.string.threads_syncing))
                        ThreadListEmptyState.Connecting -> ThreadPlaceholders(stringResource(R.string.threads_connecting))
                        is ThreadListEmptyState.Unavailable -> EmptyPage(
                            EmptyArt.Retry, stringResource(R.string.threads_unavailable), area.testTag("threads-unavailable"),
                            compact = true, retry = hapticClick { retrySync(state.retryHostId) }, retryModifier = Modifier.testTag("threads-retry"),
                        )
                        is ThreadListEmptyState.Offline -> {
                            val name = cleanHostDisplayName(shownHosts.singleOrNull()?.name)
                            val title = when {
                                shownHosts.size > 1 -> stringResource(R.string.threads_offline_many)
                                name != null -> stringResource(R.string.threads_named_offline, name)
                                else -> stringResource(R.string.threads_offline)
                            }
                            EmptyPage(EmptyArt.Offline, title, area.testTag("threads-unavailable"), stringResource(R.string.threads_offline_detail),
                                compact = true, retry = hapticClick { onReconnect(state.retryHostId) }, retryModifier = Modifier.testTag("threads-retry"))
                        }
                        ThreadListEmptyState.Empty -> if (placement == Placement.Backlog) {
                            EmptyPage(EmptyArt.Backlog, stringResource(R.string.thread_backlog_empty), area.testTag("threads-empty"), stringResource(R.string.thread_backlog_help))
                        } else {
                            EmptyPage(EmptyArt.Threads, stringResource(R.string.threads_empty), area.testTag("threads-empty"), stringResource(R.string.threads_empty_detail))
                        }
                    }
                }
            } else {
                if (importantRows.isNotEmpty()) {
                    item(key = "space/important") { Spacer(Modifier.height(12.dp)) }
                    item(key = "important") {
                        SectionSurface(color = null, first = true, last = false) {
                            ImportantHeader(importantRows, liveHosts)
                        }
                    }
                    itemsIndexed(importantRows, key = { _, row -> "important/${row.id}" }) { index, row ->
                        SectionSurface(
                            color = null,
                            first = false,
                            last = index == importantRows.lastIndex,
                        ) {
                            SidebarThreadRow(
                                row = row,
                                depth = 0,
                                showHost = showHost,
                                showWarp = true,
                                isImportant = true,
                                showImportantFlag = false,
                                rowTag = "important-thread-${row.thread.id}",
                                initialMenu = false,
                                placement = placement,
                                computers = computers,
                                opening = opening,
                                owners = owners,
                                fullRowIds = fullRowIds,
                                pullRequests = pullRequests,
                                busy = busy,
                                rows = rows,
                                onAction = onAction,
                                onSetPlacement = onSetPlacement,
                                onToggleImportant = onToggleImportant,
                            )
                        }
                    }
                }
                for (section in sections) {
                    val fold = folds.getValue(section.id)
                    if (fold.members.isEmpty()) continue
                    val members = fullMembers[section.id] ?: fold.members
                    val hiddenCount = section.rows.size - fold.members.size
                    val showAll = section.id in expanded
                    val project = section.warpId != null
                    val closed = project && section.id in collapsed
                    val reveal = moving[section.id]?.asState()
                    item(key = "space/${section.id}") { Spacer(Modifier.height(12.dp)) }
                    val header: @Composable () -> Unit = {
                        val editor = owners[section.hostId]
                        val available = editor != null && editor.hasCurrentSnapshot && isHostConnected(editor, connection, hostConnections, pairingStatuses)
                        val capabilities = editor?.snapshot?.capabilities
                        // A linked computer can supply a warp name missing from the sidebar owner.
                        val ownsWarp = available && editor.warps.any { it.id == section.warpId }
                        val canStart =
                            placement == Placement.Active &&
                                ownsWarp &&
                                capabilities?.newThreads == true
                        ProjectHeader(
                            section, liveHosts = liveHosts, collapsed = closed,
                            onToggle = {
                                moving.getOrPut(section.id) { Animatable(if (closed) 0f else 1f) }
                                onToggle(section.id)
                            },
                            needs = if (!closed) 0 else ThreadTriage.branchNeeds(section.rows, rows.selected()) { row ->
                                owners[row.hostId]?.snapshot?.waitingByThread?.get(row.thread.id) ?: 0
                            },
                            canArrange = available && capabilities?.warpEdits == true,
                            onStart = if (canStart) hapticClick { onStart(section.hostId, section.warpId) } else null,
                            onRename = if (ownsWarp) hapticClick(HapticFeedbackType.SegmentTick) { onArrange(section.hostId, section.warpId) } else null,
                            initialMenu = initialWarpMenu == section.warpId,
                            arrange = hapticClick(HapticFeedbackType.SegmentTick) { onArrange(section.hostId, null) },
                        )
                    }
                    val memberContent: @Composable (ThreadTriage.Member) -> Unit = { member ->
                        val row = member.row
                        val isImportant = row.key in important
                        SidebarThreadRow(
                            row = row,
                            depth = member.depth,
                            showHost = showHost,
                            showWarp = false,
                            isImportant = isImportant,
                            showImportantFlag = isImportant,
                            rowTag = "thread-${row.thread.id}",
                            initialMenu = initialRowMenu == row.key,
                            placement = placement,
                            computers = computers,
                            opening = opening,
                            owners = owners,
                            fullRowIds = fullRowIds,
                            pullRequests = pullRequests,
                            busy = busy,
                            rows = rows,
                            onAction = onAction,
                            onSetPlacement = onSetPlacement,
                            onToggleImportant = onToggleImportant,
                        )
                    }
                    val quietButton: @Composable () -> Unit = {
                        QuietThreadsButton(section.id, hiddenCount, showAll) {
                            quietMoving.getOrPut(section.id) { Animatable(if (showAll) 1f else 0f) }
                            expanded = if (showAll) expanded - section.id else expanded + section.id
                        }
                    }
                    if (project) item(key = section.id) {
                        // One outline encloses the header and reveal, even at zero row height.
                        SectionSurface(section.color, first = true, last = closed || reveal != null) {
                            Column {
                                header()
                                if (reveal != null) Column(Modifier.warpReveal(reveal)) {
                                    for (member in members.take(visibleRows)) {
                                        key(member.row.id) { memberContent(member) }
                                    }
                                    if (hiddenCount > 0 && members.size <= visibleRows) quietButton()
                                }
                            }
                        }
                    }
                    if (!closed && reveal == null) {
                        val quietReveal = quietReveals[section.id]?.asState()
                        if (quietReveal != null && hiddenCount > 0) {
                            revealQuietRows(section, members, fold.members, quietReveal, visibleRows, memberContent)
                        } else {
                            itemsIndexed(members, key = { _, member -> "${section.id}/${member.row.id}" }) { index, member ->
                                SectionSurface(
                                    section.color, first = !project && index == 0,
                                    last = index == members.lastIndex && hiddenCount == 0,
                                ) { memberContent(member) }
                            }
                        }
                        if (hiddenCount > 0) item(key = "fold/${section.id}") {
                            SectionSurface(section.color, first = false, last = true, content = quietButton)
                        }
                    }
                }
            }
        }
    }
}

// Animate only explicit toggles. A second tap reverses from the current height.
@Composable
private fun rememberReveals(isOpen: (String) -> Boolean): MutableMap<String, Animatable<Float, AnimationVector1D>> {
    val moving = remember { mutableStateMapOf<String, Animatable<Float, AnimationVector1D>>() }
    for ((id, reveal) in moving) key(id) {
        val open = isOpen(id)
        LaunchedEffect(reveal, open) {
            reveal.animateTo(if (open) 1f else 0f, tween(230))
            moving.remove(id)
        }
    }
    return moving
}

private fun LazyListScope.revealQuietRows(
    section: WarpSection,
    members: List<ThreadTriage.Member>,
    retained: List<ThreadTriage.Member>,
    progress: State<Float>,
    visibleRows: Int,
    content: @Composable (ThreadTriage.Member) -> Unit,
) {
    val kept = retained.mapTo(hashSetOf()) { it.row.key }
    var index = 0
    while (index < members.size) {
        val first = index
        val member = members[index++]
        val quiet = member.row.key !in kept
        if (quiet) while (index < members.size && members[index].row.key !in kept) index++
        val end = minOf(index, first + visibleRows)
        item(key = "${section.id}/${member.row.id}") {
            SectionSurface(section.color, first = section.warpId == null && first == 0, last = false) {
                if (!quiet) content(member)
                else Column(Modifier.warpReveal(progress)) {
                    for (i in first until end) key(members[i].row.id) { content(members[i]) }
                }
            }
        }
    }
}

@Composable
private fun QuietThreadsButton(id: String, count: Int, expanded: Boolean, toggle: () -> Unit) {
    val rotation by animateFloatAsState(if (expanded) 180f else 0f, tween(230), label = "Quiet threads")
    val titleInset = listInset + with(LocalDensity.current) { 16.sp.toDp() } + rowGap
    Row(
        Modifier.fillMaxWidth().testTag("fold-quiet-$id")
            .clickable(interactionSource = null, indication = null, role = Role.Button, onClick = foldClick(expanded, toggle))
            .heightIn(min = RiverPilotMetrics.touchTarget).padding(start = titleInset, end = listInset),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        Text(
            if (expanded) stringResource(R.string.thread_show_fewer) else pluralStringResource(R.plurals.thread_quiet_count, count, count),
            modifier = Modifier.weight(1f, fill = false), style = MaterialTheme.typography.bodySmall,
            color = RiverPilotPalette.muted,
        )
        Icon(Icons.Filled.KeyboardArrowDown, null, Modifier.size(16.dp).graphicsLayer { rotationZ = rotation }, tint = RiverPilotPalette.muted)
    }
}

private val threadRowHeight = 41.dp
private val listInset = 14.dp
private val rowGap = 8.dp
private fun threadIndent(depth: Int) = 18.dp * depth.coerceIn(0, 4)

@Composable
private fun SidebarThreadRow(
    row: ThreadRow,
    depth: Int,
    showHost: Boolean,
    showWarp: Boolean,
    isImportant: Boolean,
    showImportantFlag: Boolean,
    rowTag: String,
    initialMenu: Boolean,
    placement: Placement,
    computers: ThreadComputers,
    opening: Boolean,
    owners: Map<String, HostState>,
    fullRowIds: Map<String, Set<String>>,
    pullRequests: Map<ThreadKey, List<DashboardPR>>,
    busy: Set<ThreadKey>,
    rows: ThreadRowActions,
    onAction: (String, Action) -> Unit,
    onSetPlacement: (ThreadRow, Placement, Boolean) -> Unit,
    onToggleImportant: ((ThreadKey) -> Unit)?,
) {
    val owner = owners[row.hostId]
    val online = row.hostId in computers.liveHosts
    // The header ring owns sync activity. Cached rows still cannot perform live actions.
    val syncing = owner != null && !owner.hubCopy &&
        ((opening && owner.awaitingInitialSync(computers.pairingStatuses)) ||
            isHostSyncing(owner, computers.connection, computers.hostConnections, computers.pairingStatuses))
    // Gate placement moves on having the owner's full thread row (which ThreadTriage.sections
    // already merges into `row.thread`) so a sidebar-only stub lacking `persistent`/`delegate`
    // can never bypass confirmation or pin rules.
    val hasFullRow = row.thread.id in fullRowIds[row.hostId].orEmpty()
    val capabilities = owner?.snapshot?.capabilities
    val reversible = capabilities?.placementUndo == true
    val canEditPlacement = online && hasFullRow && row.key !in busy && owner?.hasCurrentSnapshot == true &&
        (reversible || capabilities?.placementEdits == true)
    ThreadRowView(
        row = row,
        isSelected = rows.selected() == row.key,
        initialMenu = initialMenu,
        placement = placement,
        silentSince = computers.silentSince[row.hostId],
        connectionLabel = when {
            owner?.hubCopy == true -> stringResource(R.string.connection_hub_copy)
            online || syncing -> null
            owner == null && row.hostId !in computers.pairedNames -> stringResource(R.string.conversation_host_not_paired_title)
            owner?.error != null -> stringResource(R.string.sync_banner_error)
            effectiveHostConnection(row.hostId, computers.connection, computers.hostConnections, computers.pairingStatuses) == ConnectionState.Connecting &&
                !isBackgroundRetrying(row.hostId, computers.hostConnections, computers.pairingStatuses) -> stringResource(R.string.connection_connecting)
            // Only a mixed list needs to distinguish offline rows from live ones.
            computers.unified && computers.liveHosts.isNotEmpty() -> stringResource(R.string.connection_offline)
            else -> null
        },
        pullRequests = pullRequests[row.key].orEmpty(),
        waiting = owner?.snapshot?.waitingByThread?.get(row.thread.id) ?: 0,
        waitingOn = owner?.snapshot?.waitOf(row.thread),
        syncing = syncing,
        onPeek = { rows.peek(row.key) },
        onNotifications = if (row.hostId in computers.pairedNames) ({ rows.notifications(row.key) }) else null,
        onRename = if (online && owner?.canRenameThread(row.thread.id) == true) ({ rows.rename(row.key) }) else null,
        depth = depth,
        showHost = showHost,
        showWarp = showWarp,
        important = isImportant,
        showImportantFlag = showImportantFlag,
        rowTag = rowTag,
        onToggleImportant = onToggleImportant?.let { toggle -> { toggle(row.key) } },
        online = online,
        canEditPlacement = canEditPlacement,
        pendingApproval = reversible && row.thread.id in owner?.snapshot?.threadsWithApproval.orEmpty(),
        onOpen = { rows.open(row.key) },
        onAction = { onAction(row.hostId, it) },
        onSetPlacement = { onSetPlacement(row, it, reversible) },
    )
}

/** One loading announcement and one draw-phase animation for the whole list. */
@Composable
private fun ThreadPlaceholders(label: String) {
    val phase by rememberInfiniteTransition(label = "Thread placeholders").animateFloat(
        initialValue = -.4f, targetValue = 1.4f,
        animationSpec = infiniteRepeatable(tween(1400, easing = LinearEasing)), label = "Highlight",
    )
    val ink = RiverPilotPalette.muted
    val shades = remember(ink) { listOf(ink.copy(alpha = .13f), ink.copy(alpha = .26f), ink.copy(alpha = .13f)) }
    val widths = remember { floatArrayOf(.42f, .67f, .54f, .75f, .49f, .62f, .38f, .71f) }
    Column(Modifier.testTag("threads-loading").progressSemantics().semantics { contentDescription = label }
        .padding(top = 14.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
        repeat(2) { section ->
            SectionSurface(null, first = true, last = true) {
                Canvas(Modifier.fillMaxWidth().height(threadRowHeight * 5)) {
                    val x = size.width * phase
                    val brush = Brush.horizontalGradient(shades, x - size.width * .4f, x + size.width * .4f)
                    val row = threadRowHeight.toPx()
                    val offset = 16.dp.toPx()
                    val radius = 5.dp.toPx()
                    fun bar(start: Float, y: Float, width: Float) {
                        drawRoundRect(brush, Offset(start, y - radius), Size(width, 2 * radius), CornerRadius(radius))
                    }
                    bar(offset, row / 2, size.width * .34f)
                    repeat(4) { index ->
                        val y = row * (index + 1.5f)
                        drawCircle(brush, radius, Offset(offset + radius, y))
                        bar(offset + 20.dp.toPx(), y, (size.width - 88.dp.toPx()).coerceAtLeast(0f) * widths[section * 4 + index])
                        bar(size.width - 40.dp.toPx(), y, 24.dp.toPx())
                    }
                }
            }
        }
    }
}

/** Paint the lazy items as one inset card so long projects still compose only their visible rows. */
@Composable
private fun SectionSurface(
    color: Int?, first: Boolean, last: Boolean, content: @Composable () -> Unit,
) {
    val card = RiverPilotPalette.card
    val tint = color?.let { StatusColors.warp(it) }
    val fill = tint?.let { lerp(card, it, .06f) } ?: card
    val edge = tint?.copy(alpha = .26f) ?: RiverPilotPalette.border
    val radius = 14.dp
    val top = if (first) radius else 0.dp
    val foot = if (last) radius else 0.dp
    Surface(
        modifier = Modifier.fillMaxWidth().padding(horizontal = listInset).drawWithCache {
            // Extend shared ends past the clip, so adjacent lazy items don't double-stroke a seam.
            val r = radius.toPx()
            val stroke = Stroke(1.dp.toPx())
            val y = if (first) 0f else -r
            val height = size.height - y + if (last) 0f else r
            onDrawWithContent {
                drawContent()
                clipRect {
                    drawRoundRect(edge, Offset(stroke.width / 2, y + stroke.width / 2),
                        Size(size.width - stroke.width, height - stroke.width), CornerRadius(r), style = stroke)
                }
            }
        },
        color = fill, contentColor = RiverPilotPalette.primaryText,
        shape = RoundedCornerShape(topStart = top, topEnd = top, bottomStart = foot, bottomEnd = foot),
    ) {
        content()
    }
}

/** The rows stay at their final positions. Only the bottom edge of the card moves. */
private fun Modifier.warpReveal(progress: State<Float>) = clipToBounds().layout { measurable, constraints ->
    val rows = measurable.measure(constraints)
    val height = (rows.height * progress.value).roundToInt().coerceIn(constraints.minHeight, constraints.maxHeight)
    layout(rows.width, height) { rows.place(0, 0) }
}

private data class ProjectCount(val mark: ThreadMark, val count: Int)

private fun sectionStatusCounts(
    rows: List<ThreadRow>,
    liveHosts: Set<String>,
    includeUnread: Boolean = false,
): List<ProjectCount> {
    var running = 0
    var waiting = 0
    var failed = 0
    var disconnected = 0
    var unread = 0
    for (row in rows) {
        if (row.thread.delegation == "finished" || row.thread.placement == Placement.Retired) continue
        when (row.thread.status) {
            ThreadStatus.Running -> if (row.hostId in liveHosts) running++
            ThreadStatus.Waiting -> waiting++
            ThreadStatus.Failed -> failed++
            ThreadStatus.Disconnected -> disconnected++
            else -> if (includeUnread && row.thread.unread) unread++
        }
    }
    return buildList {
        if (running > 0) add(ProjectCount(ThreadMark.Running, running))
        if (waiting > 0) add(ProjectCount(ThreadMark.Waiting, waiting))
        if (failed > 0) add(ProjectCount(ThreadMark.Failed, failed))
        if (disconnected > 0) add(ProjectCount(ThreadMark.Disconnected, disconnected))
        if (unread > 0) add(ProjectCount(ThreadMark.Unread, unread))
    }
}

@Composable
internal fun ImportantHeader(rows: List<ThreadRow>, liveHosts: Set<String>) {
    val counts = remember(rows, liveHosts) { sectionStatusCounts(rows, liveHosts) }
    val largeType = LocalDensity.current.fontScale > 1.3f && counts.size > 1
    Column(
        Modifier.fillMaxWidth().testTag("important-section")
            .heightIn(min = 40.dp)
            .padding(horizontal = listInset),
        verticalArrangement = Arrangement.Center,
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            ImportantGlyph(Modifier.size(16.dp))
            Text(
                stringResource(R.string.thread_important_section),
                Modifier.weight(1f).semantics { heading() },
                style = MaterialTheme.typography.bodyLarge,
                fontWeight = FontWeight.SemiBold,
                color = RiverPilotPalette.ink,
                maxLines = if (largeType) Int.MAX_VALUE else 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (!largeType && counts.isNotEmpty()) ProjectCounts(counts)
        }
        if (largeType && counts.isNotEmpty()) {
            ProjectCounts(counts, Modifier.padding(start = 24.dp, bottom = 8.dp))
        }
    }
}

@Composable
internal fun ProjectHeader(
    section: WarpSection,
    canArrange: Boolean,
    liveHosts: Set<String>,
    collapsed: Boolean = false,
    needs: Int = 0,
    onToggle: () -> Unit,
    onStart: (() -> Unit)? = null,
    onRename: (() -> Unit)? = null,
    initialMenu: Boolean = false,
    arrange: () -> Unit,
) {
    val counts = remember(section.rows, liveHosts, collapsed) {
        sectionStatusCounts(section.rows, liveHosts, includeUnread = collapsed)
    }
    val largeType = LocalDensity.current.fontScale > 1.3f
    val titleColor = section.color?.let { StatusColors.warp(it) } ?: RiverPilotPalette.muted
    val card = RiverPilotPalette.card
    val tint = section.color?.let { StatusColors.warp(it) }
    val previewFill = tint?.let { lerp(card, it, .06f) } ?: card
    val previewBorder = tint?.copy(alpha = .26f) ?: RiverPilotPalette.border
    val renameLabel = stringResource(R.string.thread_warp_rename)
    val arrangeLabel = stringResource(R.string.thread_warp_arrange)
    val startLabel = "New thread in ${section.title}"
    val hasMenu = canArrange || onStart != null
    var menu by remember(section.id, section.hostId, hasMenu) { mutableStateOf(initialMenu && hasMenu) }
    var anchor by remember(section.id, section.hostId) { mutableStateOf<HoldOverlayAnchor?>(null) }
    Box(Modifier.fillMaxWidth()) {
        ProjectHeaderContent(
            section = section,
            counts = counts,
            needs = needs,
            collapsed = collapsed,
            largeType = largeType,
            titleColor = titleColor,
            onStart = onStart,
            startLabel = startLabel,
            modifier =
                Modifier.fillMaxWidth()
                    .captureHoldAnchor { anchor = it }
                    .graphicsLayer { alpha = if (hasMenu && menu) 0f else 1f }
                    .testTag("collapse-${section.warpId}")
                    .semantics {
                        stateDescription = if (collapsed) "Collapsed" else "Expanded"
                        customActions = buildList {
                            if (onStart != null) add(CustomAccessibilityAction(startLabel) { onStart(); true })
                            if (canArrange && onRename != null) add(CustomAccessibilityAction(renameLabel) { onRename(); true })
                            if (canArrange) add(CustomAccessibilityAction(arrangeLabel) { arrange(); true })
                        }
                    }
                    .combinedClickable(
                        interactionSource = null, indication = null,
                        role = Role.Button,
                        onClickLabel = if (collapsed) "Expand warp" else "Collapse warp",
                        onClick = foldClick(expanded = !collapsed, toggle = onToggle),
                        onLongClickLabel = if (hasMenu) stringResource(R.string.thread_warp_options, section.title) else null,
                        onLongClick = if (hasMenu) ({ menu = true }) else null,
                    ),
        )
        if (hasMenu) {
            ThreadHoldOverlay(
                overlayKey = "${section.hostId}/${section.id}",
                page = ThreadMenuPage.Actions.takeIf { menu },
                anchor = if (menu) anchor else null,
                navigate = { if (it == null) menu = false },
                previewFill = previewFill,
                previewBorder = previewBorder,
                preview = {
                    ProjectHeaderContent(
                        section = section,
                        counts = counts,
                        needs = needs,
                        collapsed = collapsed,
                        largeType = largeType,
                        titleColor = titleColor,
                        onStart = onStart,
                        startLabel = startLabel,
                        interactive = false,
                    )
                },
            ) { _, runAndDismiss ->
                if (onStart != null) {
                    PilotMenuItem(
                        ThreadGlyph.Add,
                        "$startLabel…",
                        modifier = Modifier.testTag("warp-new-${section.warpId}"),
                    ) {
                        runAndDismiss(onStart)
                    }
                }
                if (canArrange && onRename != null) {
                    PilotMenuItem(
                        ThreadGlyph.Rename,
                        renameLabel,
                        modifier = Modifier.testTag("warp-rename-${section.warpId}"),
                    ) {
                        runAndDismiss(onRename)
                    }
                }
                if (canArrange) {
                    PilotMenuItem(
                        ThreadGlyph.Arrange,
                        arrangeLabel,
                        modifier = Modifier.testTag("warp-arrange-${section.warpId}"),
                    ) {
                        runAndDismiss(arrange)
                    }
                }
            }
        }
    }
}

@Composable
private fun ProjectHeaderContent(
    section: WarpSection,
    counts: List<ProjectCount>,
    needs: Int,
    collapsed: Boolean,
    largeType: Boolean,
    titleColor: Color,
    onStart: (() -> Unit)?,
    startLabel: String,
    modifier: Modifier = Modifier,
    interactive: Boolean = true,
) {
    val rotation by animateFloatAsState(if (collapsed) -90f else 0f, tween(230), label = "Warp chevron")
    Column(
        modifier
            .animateContentSize(tween(230))
            .heightIn(min = 40.dp)
            .padding(start = listInset, end = if (onStart != null) 0.dp else listInset),
        verticalArrangement = Arrangement.Center,
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Icon(
                Icons.Filled.KeyboardArrowDown,
                null,
                Modifier.size(16.dp).graphicsLayer { rotationZ = rotation },
                tint = titleColor,
            )
            Text(
                section.title,
                Modifier.weight(1f).then(if (interactive) Modifier.semantics { heading() } else Modifier),
                style = MaterialTheme.typography.bodyLarge,
                fontWeight = FontWeight.SemiBold,
                color = titleColor,
                maxLines = if (largeType) Int.MAX_VALUE else 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (needs > 0) {
                val label = pluralStringResource(R.plurals.threads_waiting, needs, needs)
                Box(Modifier.semantics { contentDescription = label }) { ThreadBadges(null, needs) }
            }
            if (!largeType && counts.isNotEmpty()) ProjectCounts(counts)
            if (onStart != null) {
                if (interactive) {
                    IconButton(
                        onClick = onStart,
                        modifier = Modifier.size(width = 44.dp, height = 40.dp).testTag("new-in-${section.warpId}"),
                    ) {
                        Icon(Icons.Default.Add, startLabel, Modifier.size(18.dp), tint = RiverPilotPalette.muted)
                    }
                } else {
                    Box(Modifier.size(width = 44.dp, height = 40.dp), contentAlignment = Alignment.Center) {
                        Icon(Icons.Default.Add, null, Modifier.size(18.dp), tint = RiverPilotPalette.muted)
                    }
                }
            }
        }
        if (largeType && counts.isNotEmpty()) {
            ProjectCounts(counts, Modifier.padding(start = 24.dp, bottom = 8.dp))
        }
    }
}

@Composable
private fun ProjectCounts(counts: List<ProjectCount>, modifier: Modifier = Modifier) {
    FlowRow(modifier, horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
        for ((mark, count) in counts) {
            val tint = when (mark) {
                ThreadMark.Running -> RiverPilotPalette.muted
                ThreadMark.Waiting -> RiverPilotPalette.needsYouMark
                ThreadMark.Failed, ThreadMark.Disconnected -> RiverPilotPalette.error
                ThreadMark.Unread -> RiverPilotPalette.unread
                else -> RiverPilotPalette.muted
            }
            val description = stringResource(R.string.thread_mark_count, count, mark.localizedLabel())
            Row(
                Modifier.semantics(mergeDescendants = true) { contentDescription = description },
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(1.dp),
            ) {
                StateMark(mark, dimension = 13.sp, color = tint, spins = false)
                Text(
                    count.toString(),
                    style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                    fontWeight = FontWeight.Medium,
                    color = tint,
                )
            }
        }
    }
}

internal fun placementLabel(target: Placement): String = when (target) {
    Placement.Active -> "Move to Active"
    Placement.Backlog -> "Move to Backlog"
    Placement.Retired -> "Retire"
}

@Composable
internal fun PlacementConfirmDialog(
    confirmation: PlacementConfirmation,
    thread: RiverPilotThread = confirmation.thread,
    onDismiss: () -> Unit,
    onConfirm: suspend () -> Unit,
) {
    val scope = rememberCoroutineScope()
    var moving by remember(confirmation) { mutableStateOf(false) }
    var refusal by remember(confirmation) { mutableStateOf<String?>(null) }
    val verb = placementLabel(confirmation.target)
    val busyVerb = if (confirmation.target == Placement.Retired) "Retiring…" else "Moving…"
    val title = thread.title.ifEmpty { "Untitled" }
    val blocked = confirmation.target == Placement.Retired && thread.isRunning
    val effect =
        if (confirmation.target == Placement.Retired) {
            "Persistence turns off, so it stops waking itself."
        } else {
            "It keeps waking itself. To stop that, use Stop persisting."
        }
    val subthreads = confirmation.subthreads
    val subthreadNote =
        if (subthreads.isEmpty()) {
            null
        } else {
            val one = subthreads.size == 1
            val prefix =
                if (confirmation.target == Placement.Backlog) {
                    if (one) "Its persistent subthread moves with it and keeps waking itself"
                    else "${subthreads.size} persistent subthreads move with it and keep waking themselves"
                } else {
                    if (one) "Its persistent subthread retires with it"
                    else "${subthreads.size} persistent subthreads retire with it"
                }
            "$prefix: ${subthreads.joinToString(", ")}"
        }
    val unknownSubthreads = confirmation.unknownSubthreads
    val unknownNote =
        if (unknownSubthreads.isEmpty()) {
            null
        } else {
            val one = unknownSubthreads.size == 1
            val prefix =
                if (confirmation.target == Placement.Backlog) {
                    if (one) "Subthread persistence on another computer couldn’t be checked; if persistent it keeps waking itself"
                    else "Persistence for ${unknownSubthreads.size} subthreads on another computer couldn’t be checked; persistent ones keep waking themselves"
                } else {
                    if (one) "Subthread persistence on another computer couldn’t be checked; retiring turns persistence off"
                    else "Persistence for ${unknownSubthreads.size} subthreads on another computer couldn’t be checked; retiring turns persistence off"
                }
            "$prefix: ${unknownSubthreads.joinToString(", ")}"
        }
    CompactDialog(
        onDismissRequest = { if (!moving) onDismiss() },
        title = if (confirmation.target == Placement.Retired) "Retire thread?" else "Move to Backlog?",
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (confirmation.target == Placement.Retired) {
                    // Phone snapshots omit `closable`, so explain both outcomes rather than guessing from local history.
                    Text("“$title” will leave this list. Threads without saved content are permanently deleted. You can restore saved threads on your computer.")
                    if (blocked) {
                        Text("Stop the active turn before retiring this thread.", color = RiverPilotPalette.error)
                    } else if (thread.status == ThreadStatus.Waiting) {
                        Text("Retiring ends the current turn and skips the open question.", color = RiverPilotPalette.error)
                    }
                } else {
                    Text("“$title” will leave Active. You can move it back anytime.")
                    if (thread.isRunning) Text("Work will continue in Backlog.")
                }
                val otherChildren = confirmation.familyKeys.size - 1 - subthreads.size - unknownSubthreads.size
                if (otherChildren > 0) {
                    val count = if (otherChildren == 1) "1 subthread" else "$otherChildren subthreads"
                    Text("This move also affects $count.")
                }
                if (thread.isPersistent) Text(effect)
                if (subthreadNote != null) Text(subthreadNote)
                if (unknownNote != null) Text(unknownNote)
                refusal?.let { message ->
                    Text(
                        message,
                        color = MaterialTheme.colorScheme.error,
                        modifier = Modifier.testTag("placement-confirm-error").semantics { liveRegion = LiveRegionMode.Polite },
                    )
                }
            }
        },
    ) {
        DialogAction(stringResource(R.string.common_cancel), onDismiss, Modifier.testTag("placement-confirm-cancel"), enabled = !moving)
        DialogAction(
            if (moving) busyVerb else verb,
            primary = true,
            destructive = confirmation.target == Placement.Retired,
            enabled = !moving && !blocked,
            onClick = {
                if (moving) return@DialogAction
                moving = true
                refusal = null
                scope.launch {
                    try {
                        onConfirm()
                        onDismiss()
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (failure: Exception) {
                        refusal = failure.message ?: "Could not update thread placement."
                        moving = false
                    }
                }
            },
            modifier = Modifier.testTag("placement-confirm-accept"),
        )
    }
}

@Composable
internal fun ThreadRowView(
    row: ThreadRow,
    depth: Int,
    showHost: Boolean,
    online: Boolean,
    onOpen: () -> Unit,
    onAction: (Action) -> Unit,
    canEditPlacement: Boolean = false,
    pendingApproval: Boolean = false,
    onSetPlacement: ((Placement) -> Unit)? = null,
    isSelected: Boolean = false,
    connectionLabel: String? = null,
    pullRequests: List<DashboardPR> = emptyList(),
    waiting: Int = 0,
    waitingOn: ThreadWait? = null,
    syncing: Boolean = false,
    onPeek: (() -> Unit)? = null,
    onRename: (() -> Unit)? = null,
    onNotifications: (() -> ThreadNotificationOptions?)? = null,
    initialMenu: Boolean = false,
    placement: Placement = row.thread.placement,
    silentSince: String? = null,
    showWarp: Boolean = false,
    important: Boolean = false,
    showImportantFlag: Boolean = important,
    rowTag: String = "thread-${row.thread.id}",
    onToggleImportant: (() -> Unit)? = null,
) {
    val thread = row.thread
    var menu by remember(row.key) { mutableStateOf(ThreadMenuPage.Actions.takeIf { initialMenu }) }
    var anchor by remember(row.key) { mutableStateOf<HoldOverlayAnchor?>(null) }
    fun choose(action: () -> Unit) {
        menu = null
        action()
    }
    val peekLabel = stringResource(R.string.thread_peek_latest)
    val importantLabel = stringResource(if (important) R.string.thread_unmark_important else R.string.thread_mark_important)
    val renameLabel = stringResource(R.string.thread_rename)
    val notificationLabel = stringResource(R.string.thread_alerts)
    val readLabel = if (thread.unread) "Mark as read" else "Mark as unread"
    val changeRead = { onAction(Action.SetUnread(thread.id, !thread.unread)) }
    val stop = { onAction(Action.Stop(thread.id)) }
    val moves = remember(thread, canEditPlacement, pendingApproval, onSetPlacement != null) {
        if (onSetPlacement == null) emptyList() else placementActions(thread, canEditPlacement, pendingApproval)
    }
    val indent = threadIndent(depth)
    val windowWidth = LocalWindowInfo.current.containerSize.width
    val live = online && connectionLabel == null
    val reachable = live || syncing
    val pullRequest = threadPRBadge(pullRequests, live)
    val mark = row.displayMark(silentSince, live)
    val status = if (syncing && mark == ThreadMark.Cached) stringResource(R.string.thread_cached_status) else connectionLabel
    val label = thread.markLabel(mark, row.alerts, waitingOn, status)
    val computer = row.hostName.takeIf { showHost || connectionLabel != null }
    val state = listOfNotNull(
        if (!reachable && mark != ThreadMark.Cached) connectionLabel ?: stringResource(R.string.connection_offline) else null,
        label,
        thread.badgeLabels(important),
        if (live) row.activity else null,
        pullRequest?.description,
        if (waiting > 0) pluralStringResource(R.plurals.threads_waiting, waiting, waiting) else null,
    ).joinToString(", ")
    val inlineTime = with(LocalDensity.current) { windowWidth.toDp() - indent >= 300.dp && fontScale <= 1.3f }
    val time = when {
        placement != Placement.Active -> null
        thread.delegation == "finished" -> stringResource(R.string.conversation_finished)
        else -> messageAge(thread.lastUsedAt, relative = true)
    }
    val detail = listOfNotNull(
        connectionLabel,
        if (thread.role?.kind == "reviewer") stringResource(R.string.thread_reviewer) else null,
        row.warpName?.takeIf { showWarp && it.isNotBlank() },
        row.hostName.takeIf { showHost && it.isNotEmpty() },
        time.takeUnless { inlineTime },
    ).joinToString(" · ")
    Box(Modifier.fillMaxWidth()) {
        Box(
            Modifier.fillMaxWidth()
                .captureHoldAnchor { anchor = it }
                .graphicsLayer { alpha = if (menu != null) 0f else 1f }
                .then(if (isSelected) Modifier.background(RiverPilotPalette.ink.copy(alpha = 0.08f)).semantics { selected = true } else Modifier)
                .combinedClickable(
                    interactionSource = null, indication = null,
                    role = Role.Button,
                    onClick = hapticClick(action = onOpen),
                    onLongClickLabel = "Thread actions",
                    onLongClick =
                        if (online || onPeek != null || onNotifications != null || onToggleImportant != null) ({
                            menu = ThreadMenuPage.Actions
                        })
                        else null,
                )
                .testTag(rowTag).semantics {
                    stateDescription = state
                    customActions = buildList {
                        if (onPeek != null) add(CustomAccessibilityAction(peekLabel) { choose(onPeek); true })
                        if (onToggleImportant != null) add(CustomAccessibilityAction(importantLabel) { choose(onToggleImportant); true })
                        if (onNotifications != null)
                            add(
                                CustomAccessibilityAction(notificationLabel) {
                                    menu = ThreadMenuPage.Notifications
                                    true
                                }
                            )
                        if (!online) return@buildList
                        if (onRename != null) add(CustomAccessibilityAction(renameLabel) { choose(onRename); true })
                        add(CustomAccessibilityAction(readLabel) { choose(changeRead); true })
                        if (thread.isRunning) add(CustomAccessibilityAction("Stop") { choose(stop); true })
                        for (move in moves) {
                            if (move.enabled) add(CustomAccessibilityAction(placementLabel(move.placement)) { choose { onSetPlacement?.invoke(move.placement) }; true })
                        }
                    }
                }
                .heightIn(min = threadRowHeight)
                .padding(
                    start = listInset + indent,
                    end = listInset,
                    top = 6.dp,
                    bottom = 6.dp,
                ),
            contentAlignment = Alignment.CenterStart,
        ) {
            ThreadRowBody(
                thread = thread,
                mark = mark.takeIf { placement == Placement.Active },
                reachable = reachable,
                computer = computer,
                detail = detail,
                inlineTime = inlineTime,
                pullRequest = pullRequest,
                waiting = waiting,
                time = time,
                showImportantFlag = showImportantFlag,
            )
        }
        ThreadHoldOverlay(
            overlayKey = row.key,
            page = menu,
            anchor = if (menu != null) anchor else null,
            notifications = onNotifications,
            navigate = { menu = it },
            preview = {
                Box(
                    Modifier.fillMaxWidth()
                        .heightIn(min = threadRowHeight)
                        .padding(start = listInset + indent, end = listInset, top = 6.dp, bottom = 6.dp),
                    contentAlignment = Alignment.CenterStart,
                ) {
                    ThreadRowBody(
                        thread = thread,
                        mark = mark.takeIf { placement == Placement.Active },
                        reachable = reachable,
                        computer = computer,
                        detail = detail,
                        inlineTime = inlineTime,
                        pullRequest = pullRequest,
                        waiting = waiting,
                        time = time,
                        showImportantFlag = showImportantFlag,
                    )
                }
            },
        ) { choice, runAndDismiss ->
            if (onPeek != null) PilotMenuItem(ThreadGlyph.Peek, peekLabel) { runAndDismiss(onPeek) }
            if (onToggleImportant != null) {
                PilotMenuItem(
                    if (important) ThreadGlyph.StarOff else ThreadGlyph.Star,
                    importantLabel,
                    modifier = Modifier.testTag("row-thread-important"),
                ) {
                    runAndDismiss(onToggleImportant)
                }
            }
            if (online) {
                PilotMenuItem(if (thread.unread) ThreadGlyph.Read else ThreadGlyph.Unread, readLabel) {
                    runAndDismiss(changeRead)
                }
                if (thread.isRunning) PilotMenuItem(ThreadGlyph.Stop, "Stop") { runAndDismiss(stop) }
            }
            if (choice != null || online && onRename != null) {
                if (online || onPeek != null || onToggleImportant != null) PilotMenuDivider()
                if (choice != null) ThreadNotificationMenuItem(choice, "row-thread-alerts") {
                    menu = ThreadMenuPage.Notifications
                }
                if (online && onRename != null) RenameThreadMenuItem { runAndDismiss(onRename) }
            }
            if (online && moves.isNotEmpty()) {
                PilotMenuDivider()
                for (move in moves) {
                    PilotMenuItem(move.placement.menuGlyph, placementLabel(move.placement), enabled = move.enabled,
                        destructive = move.placement == Placement.Retired) {
                        runAndDismiss { onSetPlacement?.invoke(move.placement) }
                    }
                }
            }
        }
    }
}

@Composable
private fun ThreadRowBody(
    thread: RiverPilotThread,
    mark: ThreadMark?,
    reachable: Boolean,
    detail: String,
    inlineTime: Boolean,
    pullRequest: ThreadPRBadge?,
    computer: String?,
    waiting: Int,
    time: String?,
    showImportantFlag: Boolean = false,
) {
    Row(
        Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(rowGap),
        verticalAlignment = if (detail.isEmpty() && inlineTime) Alignment.CenterVertically else Alignment.Top,
    ) {
        if (mark != null) StateMark(
            mark,
            if (detail.isEmpty() && inlineTime) Modifier else Modifier.padding(top = 2.dp),
            unread = thread.unread && mark != ThreadMark.Waiting,
        )
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Text(
                    thread.title.ifEmpty { "Untitled" },
                    Modifier.weight(1f, fill = false),
                    style = MaterialTheme.typography.bodyLarge,
                    color = RiverPilotPalette.primaryText.copy(alpha = if (reachable) 1f else 0.6f),
                    fontWeight = if (thread.unread) FontWeight.SemiBold else FontWeight.Normal,
                    maxLines = if (inlineTime) 1 else 3,
                    overflow = TextOverflow.Ellipsis,
                )
                ThreadFlags(thread, showImportantFlag)
            }
            if (detail.isNotEmpty()) Row(verticalAlignment = Alignment.CenterVertically) {
                if (computer != null) ComputerMark(computer, reachable, syncing = false)
                Text(detail, style = MaterialTheme.typography.bodySmall, color = RiverPilotPalette.muted,
                    maxLines = if (inlineTime) 1 else Int.MAX_VALUE, overflow = TextOverflow.Ellipsis)
            }
            if (!inlineTime) ThreadBadges(pullRequest, waiting)
        }
        if (inlineTime) ThreadBadges(pullRequest, waiting, time)
    }
}

@Composable
private fun markColor(mark: ThreadMark): Color = when (mark.tone) {
    MarkTone.Error -> RiverPilotPalette.error
    MarkTone.Warning -> RiverPilotPalette.needsYouMark
    MarkTone.Unread -> RiverPilotPalette.unread
    MarkTone.Text -> RiverPilotPalette.ink
    MarkTone.Muted -> RiverPilotPalette.muted
    MarkTone.Subtle -> RiverPilotPalette.subtle
}

@Composable
internal fun StateMark(
    mark: ThreadMark, modifier: Modifier = Modifier, dimension: TextUnit = 16.sp,
    color: Color = markColor(mark), unread: Boolean = false, spins: Boolean = true,
) {
    val unreadInk = RiverPilotPalette.unread
    val markSize = with(LocalDensity.current) { dimension.toDp() }
    val spin = if (mark == ThreadMark.Running && spins) {
        val angle by rememberInfiniteTransition(label = "Running thread").animateFloat(
            initialValue = 0f,
            targetValue = 360f,
            animationSpec = infiniteRepeatable(tween(1150, easing = LinearEasing)),
            label = "Arc rotation",
        )
        Modifier.graphicsLayer { rotationZ = angle }
    } else Modifier
    Canvas(modifier.size(markSize).then(spin)) {
        val unit = size.minDimension / 16f
        val radius = 5f * unit
        val corner = Offset(center.x - radius, center.y - radius)
        val bounds = Size(radius * 2, radius * 2)
        val stroke = Stroke(width = 1.5f * unit)
        when (mark.shape) {
            MarkShape.Diamond -> drawPath(Path().apply {
                moveTo(center.x, center.y - radius)
                lineTo(center.x + radius, center.y)
                lineTo(center.x, center.y + radius)
                lineTo(center.x - radius, center.y)
                close()
            }, color)
            MarkShape.Square -> drawRoundRect(color, corner, bounds, CornerRadius(2f * unit))
            MarkShape.DashedRing -> drawCircle(color, radius = 4.25f * unit, style = Stroke(width = stroke.width,
                pathEffect = PathEffect.dashPathEffect(floatArrayOf(2.7f * unit, 1.8f * unit))))
            MarkShape.Arc -> drawArc(color, -45f, 270f, useCenter = false, topLeft = corner, size = bounds,
                style = Stroke(width = 2f * unit, cap = StrokeCap.Round))
            MarkShape.Dot -> drawCircle(color, radius = radius)
            MarkShape.Ring -> drawCircle(color, radius = 4.25f * unit, style = stroke)
        }
        if (unread && mark != ThreadMark.Unread) {
            if (mark == ThreadMark.Running) drawCircle(unreadInk, radius = 3f * unit)
            else drawCircle(unreadInk, radius = 2.5f * unit, center = Offset(13f * unit, 3f * unit))
        }
    }
}

