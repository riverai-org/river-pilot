package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.Action
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.PairingConnectionStatus
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.WarpSection
import ai.river.pilot.kit.mark
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.AnchoredDraggableState
import androidx.compose.foundation.gestures.DraggableAnchors
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.anchoredDraggable
import androidx.compose.foundation.gestures.animateTo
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
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.time.Instant
import kotlin.math.roundToInt
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun Refreshable(onRefresh: () -> Unit, content: @Composable () -> Unit) {
    PullToRefreshBox(isRefreshing = false, onRefresh = onRefresh, modifier = Modifier.fillMaxSize()) { content() }
}

internal sealed interface SyncBannerState {
    val isBusy: Boolean get() = this !is SyncError
    data object Syncing : SyncBannerState
    data object Connecting : SyncBannerState
    data class SyncError(val hostId: String) : SyncBannerState
}

internal sealed interface ThreadListEmptyState {
    data object Syncing : ThreadListEmptyState
    data object Connecting : ThreadListEmptyState
    data class Unavailable(val retryHostId: String?) : ThreadListEmptyState
    data class Offline(val retryHostId: String?) : ThreadListEmptyState
    data object Empty : ThreadListEmptyState
}

/** Never claims "No threads" while the host has no snapshot and is connecting, syncing, or offline. */
internal fun resolveThreadListEmptyState(
    host: HostState?,
    connection: ConnectionState,
    hostConnections: Map<String, ConnectionState> = emptyMap(),
    pairingStatuses: Map<String, PairingConnectionStatus> = emptyMap(),
    hasPairings: Boolean = false,
    fallbackHostId: String? = null,
): ThreadListEmptyState {
    if (host == null) {
        val state =
            fallbackHostId?.let { effectiveHostConnection(it, connection, hostConnections, pairingStatuses) }
                ?: connection
        return when {
            state == ConnectionState.Connecting -> ThreadListEmptyState.Connecting
            hasPairings || state is ConnectionState.Offline -> ThreadListEmptyState.Offline(fallbackHostId)
            else -> ThreadListEmptyState.Empty
        }
    }
    val state = effectiveHostConnection(host.id, connection, hostConnections, pairingStatuses)
    return when {
        state == ConnectionState.Open && host.online && host.error == null && (host.syncing || host.snapshot == null) ->
            ThreadListEmptyState.Syncing
        host.snapshot == null && host.error == null && state == ConnectionState.Connecting ->
            ThreadListEmptyState.Connecting
        host.error != null -> ThreadListEmptyState.Unavailable(host.id)
        host.snapshot == null -> ThreadListEmptyState.Offline(host.id)
        else -> ThreadListEmptyState.Empty
    }
}

/** Resolves the top sync banner, suppressing it when the empty state already shows sync/connect status. */
internal fun resolveSyncBannerState(
    host: HostState?,
    connection: ConnectionState,
    hostConnections: Map<String, ConnectionState> = emptyMap(),
    pairingStatuses: Map<String, PairingConnectionStatus> = emptyMap(),
    hasRows: Boolean,
    emptyState: ThreadListEmptyState,
): SyncBannerState? {
    if (host == null || (!hasRows && emptyState != ThreadListEmptyState.Empty)) return null
    val state = effectiveHostConnection(host.id, connection, hostConnections, pairingStatuses)
    return when {
        state == ConnectionState.Open && host.online && host.error == null && (host.syncing || host.snapshot == null) ->
            SyncBannerState.Syncing
        !host.online && host.error == null && state == ConnectionState.Connecting -> SyncBannerState.Connecting
        host.error != null -> SyncBannerState.SyncError(host.id)
        else -> null
    }
}

@Composable
internal fun ThreadListSyncBanner(state: SyncBannerState, onRetry: ((String) -> Unit)? = null) {
    val text = stringResource(when (state) {
        SyncBannerState.Syncing -> R.string.sync_banner_syncing
        SyncBannerState.Connecting -> R.string.sync_banner_connecting
        is SyncBannerState.SyncError -> R.string.sync_banner_error
    })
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
            if (state.isBusy) {
                CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp, color = RiverPilotPalette.ink)
            }
            Text(
                text, Modifier.weight(1f), style = MaterialTheme.typography.bodySmall,
                fontWeight = FontWeight.Medium,
                color = if (isError) MaterialTheme.colorScheme.error else RiverPilotPalette.muted,
                maxLines = 1, overflow = TextOverflow.Ellipsis,
            )
            if (state is SyncBannerState.SyncError && onRetry != null) {
                TextButton(onClick = { onRetry(state.hostId) }, modifier = Modifier.testTag("sync-banner-retry")) {
                    Text("Retry")
                }
            }
        }
    }
}

@Composable
fun ThreadListScreen(model: AppModel, placement: Placement, fleet: List<ThreadRow>, waitingCount: Int, bottomClearance: Dp, onHeaderScrolled: (Boolean) -> Unit) {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val pairingStatuses by model.pairingStatuses.collectAsStateWithLifecycle()
    val selected = model.orderingHost
    val host = if (selected.isEmpty()) hosts.minByOrNull { it.id } else hosts.firstOrNull { it.id == selected }
    val fallbackHostId =
        selected.takeIf { it.isNotEmpty() && model.pairingFor(it) != null }
            ?: model.pairings.firstOrNull()?.hostId
    val sections = remember(hosts, host?.id, placement) { host?.let { ThreadTriage.sections(hosts, it.id, placement) }.orEmpty() }
    val chief = remember(fleet, host?.id) { ThreadTriage.chief(fleet, host?.id) }
    val needsOnly = model.sidebarNeedsYou
    var editing by rememberSaveable(selected, placement) { mutableStateOf(false) }
    val expanded = remember(selected, placement) { mutableStateMapOf<String, Boolean>() }
    var expandedVersion by remember(selected, placement) { mutableIntStateOf(0) }
    val folds = remember(sections, needsOnly, expandedVersion) {
        val now = Instant.now()
        sections.associate { it.id to ThreadTriage.fold(it.rows, expanded[it.id] == true, now, needsOnly) }
    }
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val hostConnections by model.store.hostConnections.collectAsStateWithLifecycle()
    val owners = remember(hosts) { hosts.associateBy { it.id } }
    val scope = rememberCoroutineScope()
    val editable = host?.snapshot?.capabilities?.warpEdits == true
    val counts = remember(sections) { sections.flatMap { it.rows }.groupingBy { it.overviewState }.eachCount() }
    val rowTextInset = listInset + with(LocalDensity.current) { 16.sp.toDp() } + rowGap
    val needsCount = counts.getOrDefault(OverviewState.NeedsYou, 0) + counts.getOrDefault(OverviewState.Stopped, 0)
    val emptyState = remember(host, connection, hostConnections, pairingStatuses, model.pairings.isNotEmpty(), fallbackHostId) {
        resolveThreadListEmptyState(host, connection, hostConnections, pairingStatuses, model.pairings.isNotEmpty(), fallbackHostId)
    }
    val syncBanner = remember(host, connection, hostConnections, pairingStatuses, sections.isNotEmpty(), emptyState) {
        resolveSyncBannerState(host, connection, hostConnections, pairingStatuses, sections.isNotEmpty(), emptyState)
    }
    Refreshable(onRefresh = { model.store.resync(host?.id) }) {
        LazyColumn(Modifier.fillMaxSize().testTag("thread-list"), state = rememberRootListState(onHeaderScrolled), contentPadding = PaddingValues(bottom = bottomClearance)) {
            item(key = "overview") {
                ThreadOverview(placement, counts)
                Column(Modifier.padding(horizontal = listInset)) {
                    if (syncBanner != null) {
                        ThreadListSyncBanner(syncBanner) { retryId -> model.store.resync(retryId) }
                    }
                    if (placement == Placement.Active && chief != null) {
                        ChiefCard(chief, waitingCount, onClick = { model.open(chief.key) })
                        Spacer(Modifier.height(10.dp))
                    }
                    ThreadFocusSwitch(needsOnly, needsCount, model::filterSidebar)
                }
            }
            if (sections.isEmpty()) {
                item {
                    when (val state = emptyState) {
                        ThreadListEmptyState.Syncing ->
                            Unavailable(stringResource(R.string.threads_syncing), Modifier.testTag("threads-loading"))
                        ThreadListEmptyState.Connecting ->
                            Unavailable(stringResource(R.string.threads_connecting), Modifier.testTag("threads-loading"))
                        is ThreadListEmptyState.Unavailable ->
                            Unavailable("Threads unavailable", Modifier.testTag("threads-unavailable"), "Try loading this sidebar again.") {
                                Button(onClick = { model.store.resync(state.retryHostId) }, modifier = Modifier.testTag("threads-retry")) { Text("Retry") }
                            }
                        is ThreadListEmptyState.Offline ->
                            Unavailable(stringResource(R.string.threads_offline), Modifier.testTag("threads-unavailable"), stringResource(R.string.threads_offline_detail)) {
                                Button(onClick = { model.reconnect(state.retryHostId); model.store.resync(state.retryHostId) }, modifier = Modifier.testTag("threads-retry")) { Text("Retry") }
                            }
                        ThreadListEmptyState.Empty ->
                            Unavailable("No threads", Modifier.testTag("threads-empty"), "Threads in this placement appear here.")
                    }
                }
            } else if (needsOnly && needsCount == 0) {
                item { Unavailable("All caught up") }
            } else {
                var firstSection = true
                for (section in sections) {
                    val fold = folds.getValue(section.id)
                    if (fold.members.isEmpty()) continue
                    val project = section.warpId != null
                    val gap = if (firstSection) 10.dp else 14.dp
                    firstSection = false
                    item(key = "space/${section.id}") { Spacer(Modifier.height(gap)) }
                    if (project) item(key = section.id) {
                        val titleInset = listInset + if (section.color == null) 0.dp else 17.dp
                        val canCollapse = expanded[section.id] == true && fold.quiet > 0
                        SectionSurface(section.color, first = true, last = false, dividerStart = titleInset) {
                            ProjectHeader(
                                section,
                                canArrange = editable,
                                onCollapse = if (canCollapse) ({ expanded[section.id] = false; expandedVersion++ }) else null,
                                arrange = { editing = true },
                            )
                        }
                    }
                    itemsIndexed(fold.members, key = { _, member -> "${section.id}/${member.row.id}" }) { index, member ->
                        val row = member.row
                        val owner = owners[row.hostId]
                        val online = connection == ConnectionState.Open && owner?.online == true && !owner.syncing && owner.error == null
                        SectionSurface(
                            section.color, first = !project && index == 0,
                            last = index == fold.members.lastIndex && fold.quiet == 0,
                            dividerStart = rowTextInset + threadIndent(member.depth),
                        ) {
                            ThreadRowView(row, member.depth, hosts.size > 1, online, onOpen = { model.open(row.key) },
                                onAction = { action -> scope.launch { model.store.act(row.hostId, action) } })
                        }
                    }
                    if (fold.quiet > 0) item(key = "fold/${section.id}") {
                        SectionSurface(section.color, first = false, last = true) {
                            TextButton(onClick = { expanded[section.id] = expanded[section.id] != true; expandedVersion++ }) {
                                Text(if (expanded[section.id] == true) "Hide quiet threads" else "Show ${fold.quiet} quiet families")
                            }
                        }
                    }
                }
            }
        }
    }
    if (editing && editable) {
        ArrangeWarpsSheet(model, host.id, placement, sections, onClose = { editing = false })
    }
}

private val listInset = 16.dp
private val rowGap = 10.dp
private fun threadIndent(depth: Int) = 22.dp * depth.coerceIn(0, 4)

/** Paint the lazy items as one inset card so long projects still compose only their visible rows. */
@Composable
private fun SectionSurface(
    color: Int?, first: Boolean, last: Boolean, dividerStart: Dp = listInset, content: @Composable () -> Unit,
) {
    val card = RiverPilotPalette.card
    val fill = color?.let { lerp(card, StatusColors.warp(it), .10f) } ?: card
    val top = if (first) 26.dp else 0.dp
    val foot = if (last) 26.dp else 0.dp
    Surface(
        modifier = Modifier.fillMaxWidth().padding(horizontal = listInset),
        color = fill, contentColor = RiverPilotPalette.primaryText,
        shape = RoundedCornerShape(topStart = top, topEnd = top, bottomStart = foot, bottomEnd = foot),
    ) {
        Box {
            content()
            if (!last) HorizontalDivider(
                Modifier.align(Alignment.BottomStart).padding(start = dividerStart, end = listInset),
                thickness = .5.dp, color = RiverPilotPalette.border,
            )
        }
    }
}

@Composable
internal fun ProjectHeader(
    section: WarpSection,
    canArrange: Boolean,
    onCollapse: (() -> Unit)? = null,
    arrange: () -> Unit,
) {
    val counts = remember(section.rows) {
        section.rows.groupingBy { it.overviewState }.eachCount().filterKeys { it != OverviewState.Quiet }
    }
    val largeType = LocalDensity.current.fontScale > 1.3f
    val edit = if (canArrange) Modifier.clickable(
        role = Role.Button, onClickLabel = "Arrange warps", onClick = arrange,
    ) else Modifier
    Column(
        Modifier.fillMaxWidth().then(edit).heightIn(min = 54.dp)
            .padding(horizontal = listInset).padding(top = 8.dp, bottom = 4.dp),
        verticalArrangement = Arrangement.Center,
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            section.color?.let { Spacer(Modifier.size(9.dp).background(StatusColors.warp(it), CircleShape)) }
            Text(
                section.title, Modifier.weight(1f).semantics { heading() },
                style = MaterialTheme.typography.titleMedium, color = RiverPilotPalette.primaryText,
                maxLines = if (largeType) Int.MAX_VALUE else 2, overflow = TextOverflow.Ellipsis,
            )
            if (!largeType && counts.isNotEmpty()) ProjectCounts(counts)
            if (onCollapse != null) {
                IconButton(onClick = onCollapse, modifier = Modifier.size(RiverPilotMetrics.touchTarget).testTag("collapse-${section.id}")) {
                    Icon(Icons.Filled.KeyboardArrowUp, "Hide quiet threads", Modifier.size(18.dp), tint = RiverPilotPalette.muted)
                }
            }
            if (canArrange) Icon(Icons.Default.MoreVert, "Arrange warps", Modifier.size(18.dp), tint = RiverPilotPalette.muted)
        }
        if (largeType && counts.isNotEmpty()) {
            val titleInset = if (section.color == null) 0.dp else 17.dp
            ProjectCounts(counts, Modifier.padding(start = titleInset, top = 4.dp))
        }
    }
}

@Composable
private fun ProjectCounts(counts: Map<OverviewState, Int>, modifier: Modifier = Modifier) {
    FlowRow(modifier, horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
        for (state in OverviewState.entries) {
            val count = counts[state] ?: continue
            val mark = when (state) {
                OverviewState.NeedsYou -> ThreadMark.Waiting
                OverviewState.Stopped -> ThreadMark.Failed
                OverviewState.Working -> ThreadMark.Running
                OverviewState.Finished -> ThreadMark.Unread
                OverviewState.Quiet -> continue
            }
            Row(
                Modifier.semantics(mergeDescendants = true) { contentDescription = "$count ${mark.label}" },
                verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                StateMark(mark, dimension = 13.sp, color = state.color)
                Text(count.toString(), style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                    fontWeight = FontWeight.Medium, color = RiverPilotPalette.muted)
            }
        }
    }
}

@Composable
internal fun ThreadRowView(
    row: ThreadRow, depth: Int, showHost: Boolean, online: Boolean, onOpen: () -> Unit, onAction: (Action) -> Unit,
) {
    val thread = row.thread
    var menu by remember(row.key, online) { mutableStateOf(false) }
    var actionWidth by remember { mutableIntStateOf(0) }
    val swipe = remember(row.key, online, thread.unread, thread.isRunning) { AnchoredDraggableState(false) }
    val anchors = remember(actionWidth) { DraggableAnchors { false at 0f; if (actionWidth > 0) true at -actionWidth.toFloat() } }
    SideEffect { swipe.updateAnchors(anchors) }
    val scope = rememberCoroutineScope()
    fun closeActions() { scope.launch { swipe.animateTo(false) } }
    fun perform(action: Action) {
        menu = false
        closeActions()
        onAction(action)
    }
    val readLabel = if (thread.unread) "Mark as read" else "Mark as unread"
    val changeRead = { perform(Action.SetUnread(thread.id, !thread.unread)) }
    val stop = { perform(Action.Stop(thread.id)) }
    val indent = threadIndent(depth)
    val windowWidth = LocalWindowInfo.current.containerSize.width
    val inlineTime = with(LocalDensity.current) { windowWidth.toDp() - indent >= 300.dp && fontScale <= 1.3f }
    val time = messageAge(thread.lastUsedAt, sidebar = true)
    val detail = listOfNotNull(row.activity, row.hostName.takeIf { showHost }, time.takeUnless { inlineTime }).joinToString(" · ")
    Box(Modifier.fillMaxWidth().clipToBounds().anchoredDraggable(swipe, Orientation.Horizontal, enabled = online)) {
        if (online) {
            // Slide the actions in with the thread. Even a full swipe only reveals them.
            val revealed = swipe.settledValue
            Row(Modifier.align(Alignment.CenterEnd).offset {
                IntOffset(actionWidth + swipe.requireOffset().roundToInt(), 0)
            }.onSizeChanged { actionWidth = it.width }
                .then(if (revealed) Modifier else Modifier.clearAndSetSemantics {})) {
                TextButton(enabled = revealed, onClick = changeRead, modifier = Modifier.testTag("row-read")) {
                    Text(if (thread.unread) "Read" else "Unread")
                }
                if (thread.isRunning) TextButton(enabled = revealed, onClick = stop, modifier = Modifier.testTag("row-stop")) {
                    Text("Stop", color = MaterialTheme.colorScheme.error)
                }
            }
        }
        Box(
            Modifier.fillMaxWidth().offset { IntOffset(swipe.requireOffset().roundToInt(), 0) }
                .combinedClickable(role = Role.Button, onClick = { if (swipe.settledValue) closeActions() else onOpen() },
                    onLongClickLabel = "Thread actions", onLongClick = if (online) ({ menu = true }) else null)
                .testTag("thread-${thread.id}").semantics {
                    stateDescription = if (thread.unread && row.mark != ThreadMark.Unread) "${row.mark.label}, unread" else row.mark.label
                    if (online) customActions = buildList {
                        add(CustomAccessibilityAction(readLabel) { changeRead(); true })
                        if (thread.isRunning) add(CustomAccessibilityAction("Stop") { stop(); true })
                    }
                }.heightIn(min = if (detail.isEmpty()) RiverPilotMetrics.touchTarget else 67.dp)
                .padding(start = listInset + indent, end = listInset, top = 12.dp, bottom = 12.dp),
            contentAlignment = Alignment.CenterStart,
        ) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(rowGap), verticalAlignment = Alignment.Top) {
                StateMark(row.mark, Modifier.padding(top = 2.dp), unread = thread.unread)
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(thread.title.ifEmpty { "Untitled" }, style = MaterialTheme.typography.bodyLarge,
                        color = RiverPilotPalette.primaryText, fontWeight = if (thread.unread) FontWeight.SemiBold else FontWeight.Normal,
                        maxLines = 2, overflow = TextOverflow.Ellipsis)
                    if (detail.isNotEmpty()) Text(detail, style = MaterialTheme.typography.bodySmall, color = RiverPilotPalette.muted,
                        maxLines = if (inlineTime) 1 else Int.MAX_VALUE, overflow = TextOverflow.Ellipsis)
                }
                if (inlineTime && time != null) Text(time, style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                    color = RiverPilotPalette.subtle, maxLines = 1)
            }
        }
        DropdownMenu(expanded = menu && online, onDismissRequest = { menu = false }) {
            DropdownMenuItem(text = { Text(readLabel) }, onClick = changeRead)
            if (thread.isRunning) DropdownMenuItem(text = { Text("Stop") }, onClick = stop)
        }
    }
}

@Composable
private fun markColor(mark: ThreadMark): Color = when (mark) {
    ThreadMark.Failed, ThreadMark.Disconnected -> RiverPilotPalette.error
    ThreadMark.Waiting -> RiverPilotPalette.needsYou
    ThreadMark.Unread -> RiverPilotPalette.unread
    ThreadMark.Running -> RiverPilotPalette.primaryText
    ThreadMark.Delegating -> RiverPilotPalette.muted
    ThreadMark.Stopped, ThreadMark.Quiet -> RiverPilotPalette.subtle
}

@Composable
internal fun StateMark(
    mark: ThreadMark, modifier: Modifier = Modifier, dimension: TextUnit = 16.sp,
    color: Color = markColor(mark), unread: Boolean = false,
) {
    val unreadInk = RiverPilotPalette.unread
    val markSize = with(LocalDensity.current) { dimension.toDp() }
    val spin = if (mark == ThreadMark.Running) {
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
        when (mark) {
            ThreadMark.Waiting -> drawPath(Path().apply {
                moveTo(center.x, center.y - radius)
                lineTo(center.x + radius, center.y)
                lineTo(center.x, center.y + radius)
                lineTo(center.x - radius, center.y)
                close()
            }, color)
            ThreadMark.Failed, ThreadMark.Disconnected, ThreadMark.Stopped -> drawRoundRect(color, corner, bounds, CornerRadius(2f * unit))
            ThreadMark.Delegating -> drawCircle(color, radius = 4.25f * unit, style = Stroke(width = stroke.width, cap = StrokeCap.Round,
                pathEffect = PathEffect.dashPathEffect(floatArrayOf(2.7f * unit, 1.8f * unit))))
            ThreadMark.Running -> drawArc(color, -45f, 270f, useCenter = false, topLeft = corner, size = bounds,
                style = Stroke(width = 2f * unit, cap = StrokeCap.Round))
            ThreadMark.Unread -> drawCircle(color, radius = radius)
            ThreadMark.Quiet -> drawCircle(color, radius = 4.25f * unit, style = stroke)
        }
        if (unread && mark != ThreadMark.Unread) {
            if (mark == ThreadMark.Running) drawCircle(unreadInk, radius = 3f * unit)
            else drawCircle(unreadInk, radius = 2.5f * unit, center = Offset(size.width - 2.5f * unit, 2.5f * unit))
        }
    }
}

