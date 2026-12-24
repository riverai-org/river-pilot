package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.AppModel
import ai.river.pilot.kit.UsageEvent
import ai.river.pilot.MessageDraft
import ai.river.pilot.kit.Action
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.AnswerLinks
import ai.river.pilot.kit.Delivery
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.ActionFeedback
import ai.river.pilot.kit.ActionSubmission
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.PendingSend
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.PullUpRefresh
import ai.river.pilot.kit.QuestionDraft
import ai.river.pilot.kit.QueuedChange
import ai.river.pilot.kit.QueuedMessage
import ai.river.pilot.kit.SendReceipt
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.Sought
import ai.river.pilot.kit.ChildWork
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.cleanHostDisplayName
import ai.river.pilot.kit.isUnpairedHost
import ai.river.pilot.kit.mark
import ai.river.pilot.kit.owner
import ai.river.pilot.kit.ownerHostName
import ai.river.pilot.kit.threadTitle
import androidx.core.text.BidiFormatter
import ai.river.pilot.kit.ThreadSyncStatus
import ai.river.pilot.kit.TranscriptEntry
import ai.river.pilot.kit.TurnReading
import androidx.compose.foundation.background
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.expandVertically
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.semantics.Role
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.ui.focus.FocusRequester
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableIntState
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

private const val BOTTOM = "bottom"

/** Where the transcript stands, held above `Conversation` so leaving the page and returning keeps it. */
@Stable
private class ScrollFollow(
    val follow: MutableState<Boolean>,
    val pendingCount: MutableIntState,
)

// Keep the ends of the opened group across rotation. A long run need not fill the saved-state bundle.
private val workSelection = listSaver<TranscriptEntry.Work?, String>(
    save = { work -> if (work == null) emptyList() else listOf(work.first, work.itemIds.last(), work.running.toString()) },
    restore = { saved -> TranscriptEntry.Work(saved[0], saved.take(2), saved[2].toBoolean()) },
)

/** An index past the end is clamped to the last row when the list is next measured. */
private suspend fun LazyListState.scrollToEnd() = scrollToItem(Int.MAX_VALUE)

/**
 * Narrow derived slice for a thread whose owner host is not yet loaded. Returning `null` whenever
 * the thread itself is present lets `distinctUntilChanged()` ignore every background event from
 * other computers so an open thread never recomposes when another host streams.
 */
internal data class FallbackHostInfo(
    val unpaired: Boolean,
    val ownerHostName: String?,
    val fallbackTitle: String?,
)

internal fun computeFallbackHostInfo(
    key: ThreadKey,
    hosts: List<HostState>,
    pairedHostIds: Set<String>,
    connection: ConnectionState,
    pairedName: String?,
): FallbackHostInfo? {
    if (hosts.firstOrNull { it.id == key.host }?.thread(key.thread) != null) return null
    return FallbackHostInfo(
        unpaired = isUnpairedHost(key.host, hosts, pairedHostIds, connection),
        ownerHostName = hosts.ownerHostName(key.host, key.thread, pairedName),
        fallbackTitle = hosts.threadTitle(key.thread)?.takeIf { it.isNotBlank() },
    )
}

internal fun initialFallbackHostInfo(
    store: ai.river.pilot.kit.ThreadStore,
    key: ThreadKey,
    pairedHostIds: Set<String>,
    pairedName: String?,
): FallbackHostInfo? =
    computeFallbackHostInfo(
        key,
        store.hosts.value,
        pairedHostIds,
        store.connection.value,
        pairedName,
    )

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ThreadScreen(
    model: AppModel,
    key: ThreadKey,
    onBack: () -> Unit,
    onSettings: () -> Unit,
    onPairHost: (hostId: String, hostName: String?) -> Unit = model::pairHost,
    onPlacementMove: () -> Unit = onBack,
    visible: Boolean = true,
) {
    val store = model.store
    val hostState by remember(store, key.host) { store.observeHost(key.host) }.collectAsStateWithLifecycle(store.host(key.host))
    val host = hostState
    val scope = rememberCoroutineScope()
    val connection by store.connection.collectAsStateWithLifecycle()
    val pairedHostIds = remember(model.pairings) { model.pairings.mapTo(HashSet()) { it.hostId } }
    val pairedName = remember(model.pairings, key.host) { model.pairingFor(key.host)?.hostName }
    val fallbackInfo by
        remember(store, key, pairedHostIds, pairedName) {
            combine(store.hosts, store.connection) { hosts, conn ->
                computeFallbackHostInfo(key, hosts, pairedHostIds, conn, pairedName)
            }.distinctUntilChanged()
        }.collectAsStateWithLifecycle(
            remember(store, key, pairedHostIds, pairedName) {
                initialFallbackHostInfo(store, key, pairedHostIds, pairedName)
            }
        )
    val sync by remember(store, key) { store.syncStatus(key) }.collectAsStateWithLifecycle(remember(store, key) { store.currentSyncStatus(key) })
    val unpairedHost = fallbackInfo?.unpaired == true
    val ownerHostName = fallbackInfo?.ownerHostName
    val fallbackTitle = fallbackInfo?.fallbackTitle
    val thread = host?.thread(key.thread)
    var stop by remember(key) { mutableStateOf(ActionSubmission()) }
    val workState = rememberSaveable(key.host, key.thread, stateSaver = workSelection) { mutableStateOf<TranscriptEntry.Work?>(null) }
    var work by workState
    var changingReadState by remember(key) { mutableStateOf(false) }
    var showTimes by rememberSaveable(key.host, key.thread) { mutableStateOf(false) }
    val navigation = rememberSaveable(key.host, key.thread, saver = ThreadHistory.saver) { ThreadHistory() }
    if (visible) ReportScreen(model, if (navigation.documents) UsageEvent.Screen.Docs else UsageEvent.Screen.Thread)
    var finding by rememberSaveable(key.host, key.thread) { mutableStateOf(false) }
    val findSession = rememberThreadFindSession(key.host, key.thread, active = finding)
    val list = rememberLazyListState()
    val draft = rememberMessageDraft(model, key, key)
    val transientInput = remember(key) { mutableStateOf(false) }
    val choosingModelState = rememberSaveable(key.host, key.thread) { mutableStateOf(false) }
    var choosingModel by choosingModelState
    val inspectedStep = rememberSaveable(key.host, key.thread) { mutableStateOf<String?>(null) }
    val onWork = remember(workState, inspectedStep) {
        { opened: TranscriptEntry.Work, target: String? ->
            inspectedStep.value = target
            workState.value = opened
        }
    }
    val onChooseModel = remember(choosingModelState) { { choosingModelState.value = true } }
    var forceStopping by remember(key) { mutableStateOf(false) }
    val followState = rememberSaveable(key.host, key.thread) { mutableStateOf(true) }
    val pendingCountState = rememberSaveable(key.host, key.thread) { mutableIntStateOf(0) }
    val scroll = remember(key, followState, pendingCountState) { ScrollFollow(followState, pendingCountState) }

    fun setUnread(unread: Boolean) {
        if (changingReadState) return
        changingReadState = true
        scope.launch {
            try {
                val updated = store.act(key.host, Action.SetUnread(key.thread, unread))
                if (unread && model.route == key && !model.showSettings) {
                    // A timeout can follow the host event that already confirmed the change.
                    if (updated || store.host(key.host)?.thread(key.thread)?.unread == true) onBack()
                }
            } finally {
                changingReadState = false
            }
        }
    }

    DisposableEffect(key) {
        store.ensureTranscript(key)
        onDispose { store.releaseTranscript(key) }
    }
    LaunchedEffect(key, host?.syncGeneration) {
        store.ensureTranscript(key)
        stop = stop.reconcile(effectConfirmed = thread?.isRunning != true)
    }
    LaunchedEffect(thread?.status?.isBusy) { if (thread?.status?.isBusy != true) stop = stop.reconcile(effectConfirmed = true) }

    val reconnecting = (sync as? ThreadSyncStatus.Reconnecting)?.takeUnless { unpairedHost }
    var showConnection by rememberSaveable(key.host, unpairedHost) { mutableStateOf(false) }
    if (showConnection && !unpairedHost) {
        OfflineSheet(model, key.host, onDismiss = { showConnection = false }, onSettings = {
            showConnection = false
            onSettings()
        })
    }
    val openConnection = { if (reconnecting?.reason != null) showConnection = true else onSettings() }
    DetailScaffold(
        onBack,
        reconnecting = reconnecting != null,
        syncOverlay = {
            if (!unpairedHost) key(key) {
                SyncActivityLine(
                    if (sync == ThreadSyncStatus.Checking) stringResource(R.string.conversation_sync_checking) else null,
                    sync == ThreadSyncStatus.UpToDate,
                )
            }
        },
        find = findSession.takeIf { thread != null && host?.snapshot != null },
        finding = finding,
        canFind = !transientInput.value,
        onFindingChange = { if (!it || !transientInput.value) finding = it },
        title = {
                    // A child can run on another computer. Resolve the same families as the sidebar,
                    // off the UI thread. Keep the subscription across turns so a status change
                    // never removes the heading or resets it to the previous thread's state.
                    val needsFamily = thread?.status == ThreadStatus.Idle || thread?.status == ThreadStatus.Delegating
                    val ordering = model.orderingHost
                    val links by store.hostConnections.collectAsStateWithLifecycle()
                    val pairings by model.pairingStatuses.collectAsStateWithLifecycle()
                    val family =
                        remember(store, key, ordering, connection, links, pairings) {
                            store.hosts.distinctUntilChanged { old, new ->
                                old.size == new.size && old.indices.all { i ->
                                    old[i].id == new[i].id && old[i].online == new[i].online &&
                                        old[i].syncing == new[i].syncing && old[i].error == new[i].error &&
                                        old[i].hubCopy == new[i].hubCopy &&
                                        old[i].snapshot?.threads === new[i].snapshot?.threads &&
                                        old[i].snapshot?.sidebarThreads === new[i].snapshot?.sidebarThreads
                                }
                            }.map { hosts ->
                                val liveHosts = hosts.mapNotNullTo(mutableSetOf()) { owner ->
                                    owner.id.takeIf { !owner.hubCopy && isHostConnected(owner, connection, links, pairings) }
                                }
                                key to ThreadGrouping.childWork(hosts, ordering, key, liveHosts)
                            }.flowOn(Dispatchers.Default)
                        }.collectAsStateWithLifecycle(initialValue = null).value
                    if (thread == null || (needsFamily && family?.first != key)) {
                        Column {
                            Text(
                                thread?.title ?: fallbackTitle ?: stringResource(R.string.conversation_title),
                                style = MaterialTheme.typography.titleMedium,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            if (reconnecting != null) ReconnectingSubtitle(reconnecting, openConnection)
                        }
                    } else {
                        val multipleHosts by
                            remember(store) {
                                    store.hosts.map { it.size > 1 }.distinctUntilChanged()
                                }
                                .collectAsStateWithLifecycle(initialValue = false)
                        val computer =
                            if (multipleHosts || pairedHostIds.any { it != key.host }) {
                                cleanHostDisplayName(host.name) ?: cleanHostDisplayName(pairedName)
                            } else null
                        val live = !host.hubCopy && isHostConnected(host, connection, links, pairings)
                        val silence by store.silentSince.collectAsStateWithLifecycle()
                        ThreadHeading(
                            thread, host, computer, live,
                            family?.second, silence[key.host], reconnecting, onConnection = openConnection,
                            important = model.isImportant(key),
                        )
                    }
                },
        actions = {
                    if (reconnecting == null && (thread == null || changingReadState || !host.online || host.error != null || connection != ConnectionState.Open)) {
                        ConnectionStatus(model, hostId = key.host, onSettings = onSettings, compact = true)
                    }
                    if (host?.error != null) {
                        IconButton(onClick = { store.resync(key.host) }, enabled = host.online, modifier = Modifier.size(RiverPilotMetrics.touchTarget).testTag("retry-thread")) {
                            Icon(Icons.Filled.Refresh, contentDescription = stringResource(R.string.inbox_retry))
                        }
                    }
                    if (thread != null) {
                        var renaming by remember(key) { mutableStateOf(false) }
                        if (renaming) RenameThreadDialog(store, key) { renaming = false }
                        val important = model.isImportant(key)
                        ConversationMenu(
                            key, host, thread, navigation, connection == ConnectionState.Open, changingReadState,
                            showTimes, onToggleTimes = { showTimes = !showTimes },
                            setUnread = ::setUnread,
                            notifications = if (key.host in pairedHostIds) ({ model.alerts.options(key) }) else null,
                            important = important,
                            onToggleImportant =
                                if (thread.placement != Placement.Retired || important) ({ model.toggleImportant(key) })
                                else null,
                            onRename = { renaming = true }, onSettings = onSettings, onChooseModel = onChooseModel,
                        ) { dismiss ->
                            ConversationActions(
                                model, host, thread, connection, dismiss = dismiss, transientInput = transientInput.value,
                                onPlacementMove = onPlacementMove, onForceStop = { forceStopping = true },
                            )
                        }
                    }
        },
    ) {
            if (host?.snapshot != null && thread != null) {
                ThreadLinks(model, key, reportMessageLinks = true) {
                    Conversation(model, key, host, thread, sync, list, draft, transientInput, scroll, stop.feedback, changingReadState, showTimes, navigation, finding, findSession, onCloseFind = { finding = false }, readingWork = work != null, choosingModel = choosingModel, onWork = onWork, onChooseModel = onChooseModel, onStop = stopTurn@{
                        val begun = stop.begin() ?: return@stopTurn
                        val request = begun.request ?: return@stopTurn
                        stop = begun
                        scope.launch {
                            try {
                                store.performAction(key.host, Action.Stop(key.thread))
                            } catch (cancelled: CancellationException) {
                                throw cancelled
                            } catch (failure: Exception) {
                                stop = stop.fail(request, failure)
                                if (stop.feedback == ActionFeedback.Unknown) store.resync(key.host)
                            }
                        }
                    })
                }
            } else {
                Box(Modifier.weight(1f).fillMaxWidth()) {
                    when {
                        host?.error != null -> Unavailable(stringResource(R.string.conversation_unavailable))
                        unpairedHost -> {
                            val displayOwner =
                                ownerHostName?.let { BidiFormatter.getInstance().unicodeWrap(it) }
                                    ?: stringResource(R.string.conversation_another_computer)
                            Unavailable(
                                title = stringResource(R.string.conversation_host_not_paired_title),
                                modifier = Modifier.testTag("thread-host-not-paired"),
                                description = stringResource(R.string.conversation_host_not_paired, displayOwner),
                            ) {
                                Button(
                                    onClick = { onPairHost(key.host, ownerHostName) },
                                    modifier = Modifier.padding(top = 8.dp).testTag("add-thread-computer"),
                                ) {
                                    Text(stringResource(R.string.conversation_add_computer))
                                }
                            }
                        }
                        host == null -> Unavailable(stringResource(R.string.conversation_waiting_host))
                        host.snapshot == null -> Unavailable(stringResource(R.string.work_loading))
                        else -> Unavailable(stringResource(R.string.conversation_gone))
                    }
                }
                Column(Modifier.heightIn(max = 200.dp).verticalScroll(rememberScrollState()).padding(horizontal = 16.dp)) {
                    DraftRecovery(model, key)
                }
                if (!unpairedHost) ThreadSyncStrip(sync)
            }
    }
    if (navigation.documents) ThreadDocuments(model, key.host) { navigation.documents = false }
    work?.let { opened ->
        ThreadLinks(model, key, reportMessageLinks = true) { WorkSheet(model, key, opened, inspectedStep.value, onDismiss = { work = null; inspectedStep.value = null }) }
    }
    if (choosingModel && thread != null && host.hasRow(key.thread)) ModelSheet(model, key, thread, onDismiss = { choosingModel = false })
    if (forceStopping) {
        ForceStopDialog(onDismiss = { forceStopping = false }) { tools ->
            forceStopping = false
            scope.launch { store.act(key.host, if (tools) Action.KillThreadAndTools(key.thread) else Action.KillThread(key.thread)) }
        }
    }
}

// The visible controls sit inside adjacent 48 dp tap targets. Each joined edge
// contributes half the seam, so there is no dead space between the actions.
internal val headerControlSize = 44.dp
internal val headerInset = (RiverPilotMetrics.touchTarget - headerControlSize) / 2
internal val headerMargin = 16.dp - headerInset

internal enum class HeaderSlot(val shape: Shape) {
    Single(CircleShape),
    Start(RoundedCornerShape(headerControlSize / 2, 8.dp, 8.dp, headerControlSize / 2)),
    End(RoundedCornerShape(8.dp, headerControlSize / 2, headerControlSize / 2, 8.dp)),
}

@Composable
internal fun HeaderButton(
    tag: String,
    slot: HeaderSlot,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    content: @Composable () -> Unit,
) {
    Box(
        modifier.size(RiverPilotMetrics.touchTarget).headerButtonSurface(tag, slot, onClick, enabled),
        contentAlignment = Alignment.Center,
    ) { content() }
}

@Composable
internal fun Modifier.headerButtonSurface(tag: String, slot: HeaderSlot, onClick: () -> Unit, enabled: Boolean = true): Modifier {
    val interactions = remember { MutableInteractionSource() }
    val pressed by interactions.collectIsPressedAsState()
    val focused by interactions.collectIsFocusedAsState()
    val scale by animateFloatAsState(if (pressed && enabled) 1.08f else 1f, label = "headerPress")
    return clickable(interactionSource = interactions, indication = null, enabled = enabled, role = Role.Button, onClick = onClick)
        .testTag(tag)
        .padding(
            start = if (slot == HeaderSlot.End) 1.dp else headerInset,
            end = if (slot == HeaderSlot.Start) 1.dp else headerInset,
            top = headerInset,
            bottom = headerInset,
        )
        .graphicsLayer { scaleX = scale; scaleY = scale }
        .background(if (focused) RiverPilotPalette.colors.selected else RiverPilotPalette.headerControl, slot.shape)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun DetailScaffold(
    onBack: () -> Unit,
    title: @Composable () -> Unit,
    actions: @Composable () -> Unit,
    reconnecting: Boolean = false,
    syncOverlay: @Composable () -> Unit = {},
    backTag: String = "back",
    find: ThreadFindSession? = null,
    finding: Boolean = false,
    canFind: Boolean = true,
    onFindingChange: (Boolean) -> Unit = {},
    content: @Composable ColumnScope.() -> Unit,
) {
    Scaffold(
        modifier = Modifier.imePadding(),
        containerColor = RiverPilotPalette.tabHeader, contentColor = MaterialTheme.colorScheme.onSurface,
        topBar = {
            BoxWithConstraints(Modifier.fillMaxWidth().windowInsetsPadding(TopAppBarDefaults.windowInsets)) {
                val stack = reconnecting && maxWidth < 360.dp * LocalDensity.current.fontScale
                val controls: @Composable () -> Unit = {
                    Row(Modifier.fillMaxWidth().heightIn(min = 64.dp).padding(vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                        HeaderButton(backTag, HeaderSlot.Single, onBack) {
                            Icon(painterResource(R.drawable.ic_header_back), stringResource(R.string.inbox_back))
                        }
                        Box(Modifier.weight(1f).padding(horizontal = 8.dp), contentAlignment = Alignment.CenterStart) {
                            if (!stack) title()
                        }
                        actions()
                    }
                }
                Column(Modifier.fillMaxWidth().padding(horizontal = headerMargin)) {
                    Box(Modifier.fillMaxWidth().heightIn(min = 64.dp), contentAlignment = Alignment.Center) {
                        if (find == null) controls() else ThreadSearchHeader(find, finding, canFind, onFindingChange, controls)
                    }
                    if (stack) AnimatedVisibility(
                        visible = find == null || !finding,
                        enter = fadeIn() + expandVertically(expandFrom = Alignment.Top),
                        exit = fadeOut() + shrinkVertically(shrinkTowards = Alignment.Top),
                    ) {
                        Box(Modifier.padding(start = 8.dp, end = 8.dp, bottom = 8.dp)) { title() }
                    }
                }
            }
        },
    ) { padding ->
        Box(Modifier.padding(padding).consumeWindowInsets(padding).pilotBody()) {
            Column(Modifier.fillMaxSize(), content = content)
            syncOverlay()
        }
    }
}

@Composable
internal fun ConversationMenu(
    key: ThreadKey,
    host: HostState,
    thread: RiverPilotThread,
    navigation: ThreadHistory,
    connected: Boolean,
    changingReadState: Boolean,
    showTimes: Boolean,
    onToggleTimes: () -> Unit,
    setUnread: (Boolean) -> Unit,
    notifications: (() -> ThreadNotificationOptions?)?,
    important: Boolean = false,
    onToggleImportant: (() -> Unit)? = null,
    onRename: () -> Unit,
    onSettings: () -> Unit,
    onChooseModel: () -> Unit,
    initialMenu: ThreadMenuPage? = null,
    extraActions: @Composable (dismiss: () -> Unit) -> Unit,
) {
    // ThreadSearchHeader owns the magnifier in this slot, including during expansion.
    Spacer(Modifier.size(RiverPilotMetrics.touchTarget))
    var menu by rememberSaveable(key.host, key.thread) { mutableStateOf(initialMenu) }
    Box {
        ThreadPopup(menu, notifications, { menu = it }, source = MenuButton.Joined, button = {
            HeaderButton(
                "thread-menu", HeaderSlot.End,
                onClick = { menu = ThreadMenuPage.Actions }, enabled = !changingReadState,
            ) {
                if (changingReadState) {
                    val label = stringResource(R.string.conversation_updating_read_status)
                    CircularProgressIndicator(Modifier.size(20.dp).semantics { contentDescription = label }, strokeWidth = 2.dp)
                } else Icon(painterResource(R.drawable.ic_more_horiz), stringResource(R.string.conversation_options), Modifier.rotate(90f))
            }
        }) { choice ->
            HistoryMenu(navigation, host.snapshot?.capabilities?.documents == true) { menu = null }
            PilotMenuItem(if (thread.unread) ThreadGlyph.Read else ThreadGlyph.Unread,
                stringResource(if (thread.unread) R.string.conversation_mark_read else R.string.conversation_mark_unread), onClick = {
                menu = null
                setUnread(!thread.unread)
            }, enabled = host.online && connected && !changingReadState)
            PilotMenuItem(ThreadGlyph.Clock, stringResource(if (showTimes) R.string.conversation_hide_times else R.string.conversation_show_times)) {
                menu = null
                onToggleTimes()
            }
            val canRename = host.id == key.host && host.canRenameThread(key.thread) && connected
            if (onToggleImportant != null || choice != null || canRename) {
                PilotMenuDivider()
                if (onToggleImportant != null) {
                    PilotMenuItem(
                        if (important) ThreadGlyph.StarOff else ThreadGlyph.Star,
                        stringResource(
                            if (important) R.string.thread_unmark_important
                            else R.string.thread_mark_important
                        ),
                        modifier = Modifier.testTag("menu-thread-important"),
                    ) {
                        menu = null
                        onToggleImportant()
                    }
                }
                if (choice != null) ThreadNotificationMenuItem(choice, "menu-thread-alerts") { menu = ThreadMenuPage.Notifications }
                if (canRename) RenameThreadMenuItem { menu = null; onRename() }
                PilotMenuDivider()
            }
            PilotMenuItem(ThreadGlyph.Settings, stringResource(R.string.nav_settings)) { menu = null; onSettings() }
            // Only where the computer sent the thread's settings: the picker sends all three back.
            if (host.snapshot?.capabilities?.modelSettings == true && host.hasRow(key.thread)) PilotMenuItem(
                ThreadGlyph.Model, stringResource(R.string.conversation_model),
                onClick = { menu = null; onChooseModel() },
                enabled = host.online && connected, modifier = Modifier.testTag("thread-model"),
            )
            extraActions { menu = null }
        }
    }
}

@Composable
internal fun ThreadHeading(
    thread: RiverPilotThread, host: HostState, computer: String?,
    live: Boolean = host.online && !host.hubCopy,
    children: ChildWork? = null,
    silentSince: String? = null,
    reconnecting: ThreadSyncStatus.Reconnecting? = null,
    onConnection: (() -> Unit)? = null,
    important: Boolean = false,
) {
    val snapshot = host.snapshot
    val alerts = snapshot?.alerts?.get(thread.id) ?: 0
    val waiting = snapshot?.waitingByThread?.get(thread.id) ?: 0
    val mark = thread.mark(alerts, children, thread.ownerSilent(silentSince), live)
    val connection = when {
        host.hubCopy -> stringResource(R.string.connection_hub_copy)
        host.syncing -> stringResource(R.string.connection_syncing)
        else -> null
    }
    val status = thread.markLabel(mark, alerts, snapshot?.waitOf(thread), connection)
    val badges = listOfNotNull(
        thread.badgeLabels(important),
        if (waiting > 0) pluralStringResource(R.plurals.threads_waiting, waiting, waiting) else null,
    ).joinToString(", ")
    val warp = host.warps.firstOrNull { it.id == thread.warp }?.name?.takeIf { it.isNotBlank() }
    Column(Modifier.semantics(mergeDescendants = true) {
        heading()
        if (badges.isNotEmpty()) stateDescription = badges
    }.testTag("thread-heading"), horizontalAlignment = Alignment.Start) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            ThreadFlags(thread, important)
            Text(thread.title.ifEmpty { stringResource(R.string.search_untitled) }, Modifier.weight(1f, fill = false),
                style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            ThreadBadges(null, waiting)
        }
        if (reconnecting != null) {
            ReconnectingSubtitle(reconnecting, onConnection)
            return@Column
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            StateMark(mark, dimension = 12.sp, unread = thread.unread)
            if (!live && !host.syncing) ComputerMark(computer ?: host.name, live = false, syncing = false)
            Text(
                listOfNotNull(
                        status,
                        computer?.let { BidiFormatter.getInstance().unicodeWrap(it) },
                        warp,
                    )
                    .joinToString(stringResource(R.string.conversation_detail_separator)),
                style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.Normal,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun ReconnectingSubtitle(status: ThreadSyncStatus.Reconnecting, onConnection: (() -> Unit)?) {
    val action = if (onConnection == null) Modifier else Modifier.clickable(
        role = Role.Button, onClickLabel = stringResource(R.string.connection_settings), onClick = onConnection,
    )
    Row(
        Modifier.testTag("thread-connection").then(action).semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        val color = MaterialTheme.colorScheme.onSurfaceVariant
        if (status.reason == null) {
            CircularProgressIndicator(Modifier.size(12.dp), color = color, strokeWidth = 1.5.dp)
        } else {
            Icon(ThreadGlyph.Computer.image, null, Modifier.size(16.dp), tint = RiverPilotPalette.error)
        }
        Text(
            stringResource(if (status.reason == null) R.string.conversation_relay_connecting else R.string.conversation_relay_reconnecting),
            style = MaterialTheme.typography.labelMedium,
            color = color, maxLines = 2, overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun ThreadSyncStrip(status: ThreadSyncStatus) {
    val text =
        when (status) {
            is ThreadSyncStatus.Reconnecting -> return // The navigation subtitle already shows this.
            is ThreadSyncStatus.HostAway -> {
                val name = status.name ?: stringResource(R.string.conversation_default_desktop)
                val seen = status.lastSeenMillis
                if (status.hubCopy) "Showing a hub copy from $name. Messages may be out of date."
                else if (seen == null) stringResource(R.string.conversation_host_connect, name)
                else stringResource(R.string.conversation_host_connect_last_seen, name, timeAgo(seen, LocalDisplayTime.current ?: System.currentTimeMillis()))
            }
            ThreadSyncStatus.Checking -> return // Activity is drawn above the transcript.
            ThreadSyncStatus.UpToDate, ThreadSyncStatus.Gone -> return
            is ThreadSyncStatus.Failed -> stringResource(R.string.conversation_sync_failed)
        }
    val stale = status is ThreadSyncStatus.Failed
    Column(Modifier.fillMaxWidth().testTag("sync-status")) {
        Spacer(Modifier.height(2.dp))
        Text(
            text,
            // Announced when it changes, after what is being read, so a screen reader hears the connection drop.
            Modifier.padding(horizontal = 12.dp, vertical = 2.dp).semantics { liveRegion = LiveRegionMode.Polite },
            style = MaterialTheme.typography.labelSmall,
            color = if (stale) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/** How far a finger drags up past the newest message before the thread is refreshed. */
private val PULL_UP_DISTANCE = 72.dp

/**
 * Caches [TurnReading.WorkActivity] per [TranscriptEntry.Work] so streaming deltas on later
 * messages never rebuild a full item map or re-parse timestamps/JSON tool arguments for unchanged
 * work groups.
 */
internal class WorkActivityCache {
    private data class CachedWork(
        val itemIds: List<String>,
        val items: List<Item>,
        val indices: IntArray,
        val activity: TurnReading.WorkActivity,
    )

    private val cached = HashMap<String, CachedWork>()
    private var lastResult: Map<String, TurnReading.WorkActivity> = emptyMap()

    fun resolve(
        entries: List<TranscriptEntry>,
        allItems: List<Item>,
    ): Map<String, TurnReading.WorkActivity> {
        val workEntries = entries.filterIsInstance<TranscriptEntry.Work>()
        if (workEntries.isEmpty()) {
            cached.clear()
            lastResult = emptyMap()
            return lastResult
        }
        var allFastHits = workEntries.size == cached.size
        if (allFastHits) {
            for (work in workEntries) {
                val prev = cached[work.id]
                if (prev == null || !matchesAtIndices(prev, work.itemIds, allItems)) {
                    allFastHits = false
                    break
                }
            }
        }
        if (allFastHits) return lastResult

        var indexById: HashMap<String, Int>? = null
        val activeIds = HashSet<String>(workEntries.size)
        val result = HashMap<String, TurnReading.WorkActivity>(workEntries.size)
        for (work in workEntries) {
            activeIds.add(work.id)
            val prev = cached[work.id]
            if (prev != null && matchesAtIndices(prev, work.itemIds, allItems)) {
                result[work.id] = prev.activity
                continue
            }
            val lookup =
                indexById
                    ?: HashMap<String, Int>(allItems.size).also { map ->
                        allItems.forEachIndexed { idx, item -> map[item.id] = idx }
                        indexById = map
                    }
            val resolvedItems = ArrayList<Item>(work.itemIds.size)
            val resolvedIndices = IntArray(work.itemIds.size)
            var count = 0
            for (itemId in work.itemIds) {
                val idx = lookup[itemId] ?: continue
                resolvedItems.add(allItems[idx])
                resolvedIndices[count++] = idx
            }
            val trimmedIndices =
                if (count == resolvedIndices.size) resolvedIndices else resolvedIndices.copyOf(count)
            val activity =
                if (prev != null && prev.items == resolvedItems) {
                    prev.activity
                } else {
                    TurnReading.WorkActivity(resolvedItems)
                }
            cached[work.id] = CachedWork(work.itemIds, resolvedItems, trimmedIndices, activity)
            result[work.id] = activity
        }
        cached.keys.retainAll(activeIds)
        lastResult = result
        return result
    }

    private fun matchesAtIndices(
        prev: CachedWork,
        itemIds: List<String>,
        allItems: List<Item>,
    ): Boolean {
        if (prev.itemIds != itemIds || prev.items.size != itemIds.size) return false
        for (i in prev.items.indices) {
            val idx = prev.indices[i]
            if (idx >= allItems.size || allItems[idx] !== prev.items[i]) return false
        }
        return true
    }
}

private fun isTailAssistantTextOnlyUpdate(prev: List<Item>, next: List<Item>): Boolean {
    if (prev.size != next.size || prev.isEmpty()) return false
    val last = next.lastIndex
    val prevTail = prev[last]
    val nextTail = next[last]
    if (prevTail === nextTail) return false
    // Restrict strictly to visible conversation assistant messages so background assistant items
    // folded into TranscriptEntry.Work never bypass work duration/activity recomputation.
    if (prevTail.id != nextTail.id ||
        !prevTail.isUpdate ||
        !nextTail.isUpdate ||
        !prevTail.showsInConversation ||
        !nextTail.showsInConversation ||
        prevTail.state != nextTail.state ||
        prevTail.display != nextTail.display ||
        prevTail.answers != nextTail.answers ||
        prevTail.work != nextTail.work ||
        prevTail.notice != nextTail.notice ||
        prevTail.from != nextTail.from
    ) {
        return false
    }
    for (i in 0 until last) {
        if (prev[i] !== next[i]) return false
    }
    return true
}

/**
 * Retains structurally invariant transcript derivations across in-place streaming text deltas of
 * the tail assistant message.
 */
internal class TranscriptDerivedCache {
    private var initialized = false
    private var lastItems: List<Item> = emptyList()
    private var lastSnapshotItems: List<Item> = emptyList()
    private var lastEntries: List<TranscriptEntry> = emptyList()
    private var lastDockedIds: Set<String> = emptySet()
    private var lastQueuedIds: Set<String> = emptySet()
    private var lastTurnUnfinished: Boolean = false

    private var requests: List<Item> = emptyList()
    var conclusions: Set<String> = emptySet()
        private set
    var links: AnswerLinks = AnswerLinks(emptyMap(), emptyMap())
        private set
    var navigationRevision = 0
        private set
    var latestError: Item? = null
        private set
    var workActivities: Map<String, TurnReading.WorkActivity> = emptyMap()
        private set
    var turnTotals: Map<String, ai.river.pilot.kit.TurnTotals> = emptyMap()
        private set

    private val workCache = WorkActivityCache()

    fun updateDocked(
        threadId: String,
        snapshotItems: List<Item>,
        transcriptItems: List<Item>,
    ): List<Item> {
        val sameItems = initialized && transcriptItems === lastItems
        val tailOnly = initialized && isTailAssistantTextOnlyUpdate(lastItems, transcriptItems)
        if (!initialized || snapshotItems !== lastSnapshotItems || (!sameItems && !tailOnly)) {
            requests = ThreadTriage.docked(threadId, snapshotItems, transcriptItems)
        }
        lastSnapshotItems = snapshotItems
        return requests
    }

    fun updateDerived(
        transcriptItems: List<Item>,
        entries: List<TranscriptEntry>,
        dockedIds: Set<String>,
        queuedIds: Set<String>,
        turnUnfinished: Boolean,
    ) {
        val sameItems = initialized && transcriptItems === lastItems
        val tailOnly = initialized && isTailAssistantTextOnlyUpdate(lastItems, transcriptItems)
        val sameWindow =
            initialized &&
                entries.size == lastEntries.size &&
                dockedIds == lastDockedIds &&
                queuedIds == lastQueuedIds &&
                (entries.isEmpty() || entries[0].id == lastEntries[0].id)
        if (!initialized || (!sameItems && !tailOnly) || turnUnfinished != lastTurnUnfinished) {
            conclusions = TurnReading.conclusions(transcriptItems, turnUnfinished)
        }
        if (!initialized || (!sameItems && !tailOnly)) {
            navigationRevision++
            latestError = transcriptItems.lastOrNull { it.kind == ItemKind.Error }
        }
        val tailAnswersQuestion = tailOnly && transcriptItems.last().answers != null
        val linksInvariant = tailOnly && sameWindow && !tailAnswersQuestion
        if (!initialized || (!linksInvariant && entries !== lastEntries)) {
            links = TurnReading.answerLinks(entries)
        }
        val workInvariant = (sameItems || tailOnly) && sameWindow
        if (!initialized || (!workInvariant && (entries !== lastEntries || !sameItems))) {
            workActivities = workCache.resolve(entries, transcriptItems)
        }
        if (!initialized || !workInvariant || turnUnfinished != lastTurnUnfinished) {
            turnTotals = TurnReading.turnTotals(entries, workActivities, running = turnUnfinished)
        }
        lastItems = transcriptItems
        lastEntries = entries
        lastDockedIds = dockedIds
        lastQueuedIds = queuedIds
        lastTurnUnfinished = turnUnfinished
        initialized = true
    }
}

@Composable
private fun ColumnScope.Conversation(
    model: AppModel,
    key: ThreadKey,
    host: HostState,
    thread: RiverPilotThread,
    sync: ThreadSyncStatus,
    list: LazyListState,
    draftState: MessageDraft,
    transientInput: MutableState<Boolean>,
    scroll: ScrollFollow,
    stop: ActionFeedback,
    changingReadState: Boolean,
    showTimes: Boolean,
    navigation: ThreadHistory,
    finding: Boolean,
    findSession: ThreadFindSession,
    onCloseFind: () -> Unit,
    readingWork: Boolean,
    choosingModel: Boolean,
    onWork: (TranscriptEntry.Work, String?) -> Unit,
    onChooseModel: () -> Unit,
    onStop: () -> Unit,
) {
    val store = model.store
    val transcript by remember(store, key) { store.observeTranscript(key) }.collectAsStateWithLifecycle(store.transcript(key))
    val pending by remember(store, key) { store.observePending(key) }.collectAsStateWithLifecycle(remember(store, key) { store.pending.value[key].orEmpty() })
    val queuedChanges by store.queuedChanges.collectAsStateWithLifecycle()
    val snapshot = host.snapshot ?: return
    val queued = remember(snapshot.queued, key.thread) { snapshot.queued.filter { it.threadId == key.thread && it.isOwnPrompt } }
    val steering = remember(queued) { queued.filter { it.isSteering } }
    val afterTurn = remember(queued) { queued.filterNot { it.isSteering } }
    val pendingSteers = remember(pending) { pending.filter { it.delivery == Delivery.Steer && it.commandId == null } }
    val pendingQueued = remember(pending) { pending.filterNot { it.delivery == Delivery.Steer && it.commandId == null } }
    val titles = remember(snapshot.threads, snapshot.retiredTitles) { snapshot.titles }
    val queuedIds = remember(queued) { queued.mapTo(HashSet()) { it.id } }
    val derived = remember(key) { TranscriptDerivedCache() }
    val transcriptItems = transcript.items
    val requests = derived.updateDocked(key.thread, snapshot.items, transcriptItems)
    val snoozedState by model.snoozes.state.collectAsStateWithLifecycle()
    val snoozeNow = remember(snoozedState) { model.snoozeNowMillis() }
    val activeRequests = remember(requests, snoozedState, snoozeNow, key) {
        requests.filterNot { snoozedState.isSnoozed(key.host, key.thread, it.id, snoozeNow) }
    }
    val snoozedRequests = remember(requests, snoozedState, snoozeNow, key) {
        requests.mapNotNull { item ->
            snoozedState.untilMillis(key.host, key.thread, item.id, snoozeNow)?.let { item to it }
        }.sortedBy { it.second }
    }
    val dockedIds = remember(requests) { requests.mapTo(linkedSetOf()) { it.id } }
    var selectedId by rememberSaveable(key.host, key.thread) { mutableStateOf<String?>(null) }
    var minimized by rememberSaveable(key.host, key.thread) { mutableStateOf(false) }
    var showSnoozedSheet by rememberSaveable(key.host, key.thread) { mutableStateOf(false) }
    val activeIds = remember(activeRequests) { activeRequests.map { it.id } }
    var previousActiveIds by remember(key) { mutableStateOf(activeIds) }
    fun selectedIndex() = ThreadTriage.advanceRequest(selectedId, previousActiveIds, activeIds)
    val selected = selectedIndex()
    val request = activeRequests.getOrNull(selected)
    // Recheck on input: a toggle or swipe may already have changed the destination this frame.
    fun answerTarget(index: Int = selectedIndex()) =
        activeRequests.getOrNull(index)?.takeIf { !minimized && it.singleQuestion != null }
    val answering = answerTarget(selected)
    var answerFocused by remember(key, answering?.id, answering?.singleQuestion?.id) { mutableStateOf(false) }
    fun stillTargeted(): Boolean {
        if (answerTarget()?.id != answering?.id) return false
        if (answering == null) return true
        if (model.snoozes.state.value.isSnoozed(key.host, key.thread, answering.id, model.snoozeNowMillis())) return false
        // A resolution can prune the draft before Compose disposes the old IME or speech listener.
        // Either source can change first. Don't rescan unchanged lists on each keystroke.
        fun matches(current: List<Item>, shown: List<Item>): Boolean {
            if (current === shown) return true
            fun sameItem(item: Item) = item.threadId == key.thread && item.id == answering.id
            val live = current.lastOrNull(::sameItem) ?: return shown.none(::sameItem)
            return live.singleQuestion?.id == answering.singleQuestion?.id
        }
        val liveSnapshot = store.host(key.host)?.snapshot ?: return false
        return matches(liveSnapshot.items, snapshot.items) && matches(store.transcript(key).items, transcriptItems)
    }
    SideEffect { previousActiveIds = activeIds }
    LaunchedEffect(request?.id) {
        selectedId = request?.id
        if (request == null) minimized = false
    }
    LaunchedEffect(snoozedRequests.isEmpty()) {
        if (snoozedRequests.isEmpty()) showSnoozedSheet = false
    }
    val source = NavigationSource(transcript.entries, dockedIds, queuedIds)
    val entries = remember(transcript.shown, dockedIds, queuedIds) { transcript.shown.filter(source::visible) }
    // The model can be thinking between calls after the last tool has completed.
    val liveTail = if (thread.status == ThreadStatus.Running && requests.isEmpty() && steering.isEmpty() && pending.isEmpty())
        (entries.lastOrNull() as? TranscriptEntry.Work)?.id else null
    derived.updateDerived(transcript.items, entries, dockedIds, queuedIds, thread.status.turnUnfinished)
    val matchedPeerIds =
        if (finding && findSession.mode == FindViewMode.List) findSession.find.matches.matchedPeerIds
        else emptySet()
    val remoteFromIds = remember(entries, titles, matchedPeerIds) {
        val ids = HashSet<String>()
        entries.forEach { entry ->
            val from = (entry as? TranscriptEntry.Message)?.item?.from ?: return@forEach
            if (from !in titles) ids.add(from)
        }
        matchedPeerIds.forEach { from -> if (from !in titles) ids.add(from) }
        ids
    }
    val remoteFromTitles by remember(store, remoteFromIds) { store.observeThreadTitles(remoteFromIds) }
        .collectAsStateWithLifecycle(emptyMap())
    val connection by store.connection.collectAsStateWithLifecycle()
    val online = host.online && connection == ConnectionState.Open && !host.syncing && host.error == null
    val recovery = when (thread.status) {
        ThreadStatus.Failed -> stringResource(R.string.conversation_turn_stopped)
        ThreadStatus.Disconnected -> stringResource(R.string.conversation_turn_disconnected)
        else -> null
    }
    val latestNotification = entries.lastOrNull { it is TranscriptEntry.Message && it.item.isDelivery }?.id
    // What the host raised on this thread and nobody has dismissed yet.
    val alerts = remember(snapshot.items, key) { snapshot.items.filter { it.threadId == key.thread && it.isOpenAlert } }
    // Dismissing a failure names the error it clears, and the host takes only the newest.
    val latestError = derived.latestError

    // Follow the newest message unless the user scrolled away from it. A drag toward earlier
    // messages stops following at once (`pullUp` below): a reply being written moves the list to
    // its end on every piece of text, and would take it back from the fling that follows the drag.
    // The end of a scroll decides whether to follow again, so a row that arrives below the last one
    // does not look like scrolling up. The first value is skipped: on return from the work details
    // the list is not measured yet.
    var follow by scroll.follow
    LaunchedEffect(key) {
        snapshotFlow { list.isScrollInProgress }.drop(1).collect { scrolling ->
            if (!scrolling) follow = !list.canScrollForward
        }
    }
    // Resume dynamic newest-WINDOW sliding whenever the reader is actively following the bottom
    // (scrolling down, tapping Jump, sending from older history, or closing work details while following).
    LaunchedEffect(key, follow, readingWork, transcript.floor != null) {
        if (follow && !readingWork && transcript.floor != null) store.pinTranscriptToNewest(key)
    }
    val tail = transcript.items.lastOrNull()?.let { it.id to it.text.length }
    LaunchedEffect(tail, entries.size, queued.size, pending.size, transcript.loaded, recovery, showTimes) {
        // A new local send shows its bubble. An acknowledgement can arrive after the reader scrolled away.
        if (pending.size > scroll.pendingCount.intValue) follow = true
        scroll.pendingCount.intValue = pending.size
        if (follow) list.scrollToEnd()
    }
    LaunchedEffect(key) { snapshotFlow { list.layoutInfo.viewportSize.height }.collect { if (follow) list.scrollToEnd() } }
    var pendingRow by remember(key) { mutableStateOf<LoadedRow?>(null) }
    // The row the user reads is the anchor a refresh keeps in view; at the bottom there is none.
    // Ignore non-entry header keys like "load-earlier" so scrolling to the top anchors the first real row.
    LaunchedEffect(key, readingWork) {
        if (readingWork) return@LaunchedEffect
        snapshotFlow {
            pendingRow?.id ?: if (follow) {
                null
            } else {
                list.layoutInfo.visibleItemsInfo.firstOrNull { item ->
                    val id = item.key as? String ?: return@firstOrNull false
                    id != BOTTOM && id != "load-earlier" && id != "earlier-work-only" && id != "loading" && id != "retry"
                }?.key as? String
            }
        }.collect { visible -> store.setTranscriptAnchor(key, visible) }
    }
    val canMarkRead = online && !host.hubCopy && !transcript.hubCopy
    LaunchedEffect(transcript.loaded, thread.unread, latestNotification, changingReadState, canMarkRead) {
        // The host can echo an explicit unread mark before it confirms the action and we close the thread.
        if (canMarkRead && transcript.loaded && thread.unread && !changingReadState) store.act(key.host, Action.SetUnread(key.thread, unread = false))
    }

    // Dragging up with nothing below to show is a request to look again.
    val threshold = with(LocalDensity.current) { PULL_UP_DISTANCE.toPx() }
    val pullUp =
        remember(key, threshold) {
            val pull = PullUpRefresh(threshold)
            object : NestedScrollConnection {
                override fun onPostScroll(
                    consumed: Offset,
                    available: Offset,
                    source: NestedScrollSource,
                ): Offset {
                    if (source != NestedScrollSource.UserInput) return Offset.Zero
                    // The finger moved the list toward earlier messages: the reader left the newest one.
                    if (consumed.y > 0f) scroll.follow.value = false
                    if (consumed.y != 0f) pull.scrolled()
                    if (pull.dragged(-available.y)) store.refresh(key)
                    return Offset.Zero
                }

                override suspend fun onPreFling(available: Velocity): Velocity {
                    pull.released()
                    return Velocity.Zero
                }
            }
        }

    // How each message stands in its turn: the reply that concludes it, and what answers what.
    val conclusions = derived.conclusions
    val links = derived.links
    val workActivities = derived.workActivities
    val scope = rememberCoroutineScope()
    // The rows the list shows before the conversation's own, in the order it adds them below.
    val hasEarlier = transcript.hidesEarlier || transcript.before != null
    val lead =
        listOf(
            hasEarlier,
            transcript.before != null && !transcript.hidesEarlier && transcript.earlierWorkOnly && !transcript.loading,
            !transcript.loaded && transcript.items.isEmpty() && transcript.loading,
            transcript.error != null,
        ).count { it }
    // Keep the reading row stationary when "Load earlier" prepends entries above it,
    // and cancel restoration if the user scrolls elsewhere before the page arrives.
    val prependAnchorsState = remember(key) { mutableStateOf<List<Triple<String, Int, Int>>?>(null) }
    var prependAnchors by prependAnchorsState
    LaunchedEffect(list) {
        snapshotFlow { list.isScrollInProgress }.collect { scrolling ->
            if (scrolling) prependAnchors = null
        }
    }
    LaunchedEffect(entries, lead, transcript.loading) {
        val saved = prependAnchors ?: return@LaunchedEffect
        val shifted =
            saved.firstNotNullOfOrNull { (id, oldIndex, offset) ->
                val newIndex = entries.indexOfFirst { it.id == id }
                if (newIndex > oldIndex) newIndex to offset else null
            }
        if (shifted != null) {
            prependAnchors = null
            list.scrollToItem(lead + shifted.first, -shifted.second)
        } else if (!transcript.loading) {
            // Load finished without prepending new entries (failed or earlierWorkOnly); drop stale anchors.
            prependAnchors = null
        }
    }
    SideEffect {
        navigation.earlier = when {
            !hasEarlier -> EarlierHistory.None
            transcript.loading && !transcript.hidesEarlier -> EarlierHistory.Loading
            else -> EarlierHistory.Available
        }
        navigation.loadEarlier = {
            val visible = list.layoutInfo.visibleItemsInfo.mapNotNull { item ->
                val index = item.index - lead
                val entry = entries.getOrNull(index)?.takeIf { it.id == item.key } ?: return@mapNotNull null
                Triple(entry.id, index, item.offset)
            }
            if (transcript.hidesEarlier || store.loadEarlier(key)) {
                prependAnchors = visible.takeIf { it.isNotEmpty() }
                follow = false
                if (transcript.hidesEarlier) store.revealEarlier(key)
            }
        }
    }
    val latestEntries = rememberUpdatedState(entries)
    val latestLead = rememberUpdatedState(lead)
    val jump: (String) -> Unit =
        remember(list, scope, scroll) {
            { id ->
                val index = latestEntries.value.indexOfFirst { it.contains(id) }
                if (index >= 0) {
                    // The reader asked to be elsewhere than the newest message.
                    scroll.follow.value = false
                    scope.launch { list.animateScrollToItem(latestLead.value + index) }
                }
            }
        }
    // "Show question" on an answer whose question is not loaded: the store reads earlier messages
    // until the question is among them, and then it is shown. `shown` waits for the rows that hold it.
    val seekingState = remember(key) { mutableStateOf<String?>(null) }
    val seeking by seekingState
    val unfoundState = remember(key) { mutableStateOf(emptySet<String>()) }
    val unfound by unfoundState
    val shownState = remember(key) { mutableStateOf<String?>(null) }
    var shown by shownState
    LaunchedEffect(shown, entries) {
        val wanted = shown ?: return@LaunchedEffect
        if (entries.any { it.contains(wanted) }) {
            shown = null
            jump(wanted)
        }
    }
    val seek: (String) -> Unit =
        remember(key, store, scope, scroll, prependAnchorsState, seekingState, unfoundState, shownState) {
            { id ->
                // The reader asked for an earlier message: the newest one is no longer followed.
                scroll.follow.value = false
                prependAnchorsState.value = null
                seekingState.value = id
                scope.launch {
                    val ended = store.seekEarlier(key, id)
                    if (seekingState.value == id) seekingState.value = null
                    when (ended) {
                        Sought.Found -> shownState.value = id
                        Sought.Unfound -> unfoundState.value = unfoundState.value + id
                        // The card is "Show question" again: a tap searches again.
                        Sought.Stopped -> Unit
                    }
                }
            }
        }
    val onOpenThread: (String) -> Unit =
        remember(model, store, key.host) {
            { threadId -> model.open(ThreadKey(store.hosts.value.owner(threadId, key.host), threadId)) }
        }
    val dictationCallback = remember(key, answering?.id, answering?.singleQuestion?.id) { DictationCallbackHolder() }
    val dictation = rememberDictation(model.dictationSupport, onStarted = {
        model.usage?.track(UsageEvent.DictationStarted)
    }) { words -> dictationCallback.onWords(words) }
    val onFollow: () -> Unit = remember(scroll) { { scroll.follow.value = true } }

    val composerFocus = remember(key) { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current
    val onRestored: () -> Unit = {
        if (finding) onCloseFind()
        if (answering != null) minimized = true
    }
    var focusQuote by remember(key) { mutableStateOf(false) }
    val quote: ((String, String) -> Unit)? = if (!draftState.ready || dictation?.session != null) null else {
        { text, header ->
            if (draftState.ready && dictation?.session == null) {
                draftState.text = appendQuote(draftState.text, text, header)
                if (finding) onCloseFind()
                if (request != null) minimized = true
                focusQuote = true
            }
        }
    }
    LaunchedEffect(focusQuote, finding) {
        if (focusQuote && !finding) {
            focusQuote = false
            if (answerTarget() == null && dictation?.session == null) {
                composerFocus.requestFocus()
                keyboard?.show()
            }
        }
    }
    var highlight by remember(key, finding) { mutableStateOf<FindHighlight?>(null) }
    val navigate: (LoadedRow) -> Unit = { row ->
        follow = false
        prependAnchors = null
        pendingRow = row
    }
    // Both tools address loaded rows, never fetch more history. The store can widen its
    // window; wait for that window before translating to a LazyColumn index with headers.
    val start = transcript.entries.size - transcript.shown.size
    LaunchedEffect(key, start, entries.firstOrNull()?.id, entries.size, lead) {
        // Coalesce drag samples without recomposing the whole conversation for each one.
        snapshotFlow { pendingRow }.collectLatest { row ->
            if (row == null) return@collectLatest
            val current = store.transcript(key)
            if (row.index < start && current.entries.getOrNull(row.index)?.id == row.id) {
                store.seekEarlier(key, row.id)
                return@collectLatest
            }
            val visible = latestEntries.value
            val candidate = row.index - start
            val index = if (visible.getOrNull(candidate)?.id == row.id) candidate else withContext(Dispatchers.Default) {
                visible.indexOfFirst { it.id == row.id }
            }
            if (pendingRow == row) {
                if (index >= 0) list.scrollToItem(lead + index)
                pendingRow = null
            }
        }
    }
    val dismissOnScroll = rememberDismissKeyboardOnScroll()
    if (finding) {
        ThreadFindEffect(
            session = findSession,
            source = source,
            revision = derived.navigationRevision,
            onTarget = { target ->
                if (target == null && pendingRow == highlight?.target?.row) pendingRow = null
                highlight = target?.let { FindHighlight(it, list) }
                if (target != null) navigate(target.row)
            },
            onDone = onCloseFind,
        )
    }
    Column(Modifier.weight(1f).fillMaxWidth()) {
        if (!finding) ThreadPullRequest(model, key)
        if (finding && findSession.mode == FindViewMode.List) {
            ThreadFindList(
                session = findSession,
                titles = titles,
                remoteFromTitles = remoteFromTitles,
                onSelect = { row -> findSession.selectFromList(row.id) },
                modifier = Modifier.weight(1f).fillMaxWidth(),
                listModifier = Modifier.nestedScroll(dismissOnScroll),
            )
        } else {
            TranscriptViewport(
                Modifier.weight(1f).fillMaxWidth(),
                Modifier.nestedScroll(dismissOnScroll).nestedScroll(pullUp),
                list,
                showJump = !finding && !follow && list.canScrollForward,
                jump = { pendingRow = null; follow = true; prependAnchors = null; scope.launch { list.scrollToEnd() } },
                scrubber = { if (!finding) TurnScrubber(source, derived.navigationRevision, navigate) },
                overlay = {
                    if (finding) {
                        ThreadFindStepButtons(
                            session = findSession,
                            modifier = Modifier.align(Alignment.BottomEnd).padding(12.dp),
                        )
                    }
                },
            ) {
            if (hasEarlier) {
                val fetching = transcript.loading && !transcript.hidesEarlier
                item(key = "load-earlier") {
                    TextButton(
                        onClick = { navigation.loadEarlier() },
                        enabled = !fetching,
                        modifier = Modifier.fillMaxWidth().testTag("load-earlier"),
                    ) { Text(stringResource(if (fetching) R.string.work_loading else R.string.conversation_load_earlier)) }
                }
                if (transcript.before != null && !transcript.hidesEarlier && transcript.earlierWorkOnly && !transcript.loading) {
                    item(key = "earlier-work-only") {
                        Text(
                            stringResource(R.string.conversation_earlier_work_only),
                            Modifier.fillMaxWidth().padding(horizontal = 12.dp).testTag("earlier-work-only"),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            }
            if (!transcript.loaded && transcript.items.isEmpty() && transcript.loading) {
                item(key = "loading") { Unavailable(stringResource(R.string.conversation_loading_messages)) }
            }
            if (transcript.error != null) {
                item(key = "retry") {
                    TextButton(onClick = { store.resync(key.host) }, enabled = host.online, modifier = Modifier.testTag("retry-messages")) {
                        Text(stringResource(if (transcript.loaded) R.string.conversation_refresh_messages else R.string.conversation_retry_messages))
                    }
                }
            }
            items(entries, key = { it.id }) { entry ->
                when (entry) {
                    is TranscriptEntry.Message -> {
                        val place =
                            TurnPlace(
                                conclusion = entry.id in conclusions,
                                answer = links.answers[entry.id],
                                answered = links.questions[entry.id],
                                jump = jump,
                                seek = seek,
                                seeking = seeking != null && seeking == entry.item.answers,
                                unfound = entry.item.answers in unfound,
                                footer = derived.turnTotals[entry.id]?.label,
                            )
                        val fromTitle = entry.item.from?.let { id -> titles[id] ?: remoteFromTitles[id] }
                        val mark = highlight?.takeIf { it.target.row.id == entry.id && pendingRow == null }
                        FoundMessage(mark) {
                            TranscriptMessageRow(entry.item, key.host, store, model.drafts, fromTitle, place, showTimes = showTimes, onQuote = quote, onOpenThread = onOpenThread)
                        }
                    }
                    is TranscriptEntry.Work -> {
                        val activity = workActivities[entry.id] ?: remember(entry.id) { TurnReading.WorkActivity(emptyList()) }
                        val openWork =
                            remember(store, key, entry, onWork) {
                                { target: String? ->
                                    store.setTranscriptAnchor(key, entry.id)
                                    if (target != null) store.setWorkDetailAnchor(key, entry.id, target)
                                    onWork(entry, target)
                                }
                            }
                        TranscriptWorkRow(entry.id, activity, (entry.running && thread.isRunning) || entry.id == liveTail, store, key, scroll, list, openWork)
                    }
                }
            }
            items(steering, key = { "steering-${it.id}" }) { message ->
                Box(Modifier.fillMaxWidth().testTag("steering-${message.id}")) {
                    UserBubble(
                        message.prompt,
                        note = stringResource(if (message.isSending) R.string.request_sending else R.string.conversation_joining_turn),
                        attachments = message.attachments.orEmpty(),
                    )
                }
            }
            items(pendingSteers, key = { "pending-${it.id}" }) { send ->
                PendingSendRow(send, key, online, draftState, store, snapshot.capabilities, onRestored)
            }
            items(afterTurn, key = { "queued-${it.id}" }) { message ->
                QueuedBubble(
                    model, key, message,
                    enabled = host.online,
                    change = queuedChanges[message.id],
                    onChange = { change -> store.changeQueued(key.host, message, change) },
                    editor = QueuedEditor(
                        hold = { store.holdQueued(key.host, message) },
                        save = { text -> store.saveQueued(key.host, message, text) },
                        release = { store.releaseQueued(key.host, message) },
                    ),
                )
            }
            item(key = "recovered-queue") { DraftRecovery(model, key, queuedIds) }
            items(pendingQueued, key = { "pending-${it.id}" }) { send ->
                PendingSendRow(send, key, online, draftState, store, snapshot.capabilities, onRestored)
            }
            items(alerts, key = { "alert-${it.id}" }) { alert ->
                AlertCard(alert, enabled = online) { store.act(key.host, Action.DismissAlert(key.thread, alert.id)) }
            }
            if (recovery != null) {
                item(key = "thread-recovery") {
                    Surface(
                        modifier = Modifier.fillMaxWidth(),
                        shape = MaterialTheme.shapes.medium,
                        color = MaterialTheme.colorScheme.errorContainer,
                        contentColor = MaterialTheme.colorScheme.onErrorContainer,
                    ) {
                        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            // Read as one statement, and announced when it appears; the buttons under it are their own.
                            Row(
                                Modifier.testTag("thread-recovery").semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite },
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                            ) {
                                StateMark(ThreadMark.Failed)
                                Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
                                    Text(recovery, style = MaterialTheme.typography.titleSmall)
                                    Text(
                                        stringResource(if (thread.canResume) R.string.conversation_can_resume else R.string.conversation_resume_hint),
                                        style = MaterialTheme.typography.bodySmall,
                                    )
                                }
                            }
                            // Resume asks the host for the recovery turn its own Resume button starts; Dismiss clears the failure.
                            val failed = latestError?.takeIf { thread.status == ThreadStatus.Failed }
                            if (thread.canResume || failed != null) {
                                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                    if (thread.canResume) {
                                        HostActionButton(stringResource(R.string.conversation_resume), stringResource(R.string.conversation_resuming), "resume-thread", enabled = online) {
                                            store.act(key.host, Action.Resume(key.thread, UUID.randomUUID().toString()))
                                        }
                                    }
                                    if (failed != null) {
                                        HostActionButton(stringResource(R.string.conversation_dismiss), stringResource(R.string.conversation_dismissing), "dismiss-error", enabled = online) {
                                            store.act(key.host, Action.DismissError(key.thread, failed.id))
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            item(key = BOTTOM) {}
            }
        }
        if (!finding) {
            ThreadSyncStrip(sync)
            if (snoozedRequests.isNotEmpty()) {
                SnoozedRequestsBar(snoozedRequests.size) { showSnoozedSheet = true }
            }
            if (request != null) RequestDock(
                request, selected, activeRequests.size, minimized,
                hasHistory = entries.isNotEmpty() || pending.isNotEmpty() || queued.isNotEmpty(),
                onStep = { selectedId = activeRequests[it].id }, onToggle = { minimized = !minimized },
            ) { shown ->
                if (shown.kind == ItemKind.Question) QuestionCard(
                    shown, key.host, store, model.drafts, docked = true,
                    dictatingAnswer = answering != null && dictation?.session != null,
                    answerFocused = answerFocused,
                    stillTargeted = ::stillTargeted,
                    onSnooze = { preset -> model.snoozes.snooze(key.host, key.thread, shown.id, preset) },
                )
                else ApprovalCard(shown, key.host, store, docked = true)
            }
            if (showSnoozedSheet && snoozedRequests.isNotEmpty()) {
                SnoozedRequestsSheet(
                    items = snoozedRequests,
                    nowMillis = snoozeNow,
                    onUnsnooze = { item ->
                        model.snoozes.unsnooze(key.host, key.thread, item.id)
                        selectedId = item.id
                        minimized = false
                        if (snoozedRequests.size <= 1) showSnoozedSheet = false
                    },
                    onUnsnoozeAll = {
                        val first = snoozedRequests.firstOrNull()?.first?.id
                        model.snoozes.unsnoozeThread(key.host, key.thread)
                        if (first != null) selectedId = first
                        minimized = false
                        showSnoozedSheet = false
                    },
                    onDismiss = { showSnoozedSheet = false },
                )
            }
            stop.helpResource?.let { message ->
                Text(
                    stringResource(message),
                    Modifier.padding(horizontal = 12.dp),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
    }
    if (finding) {
        ThreadFindBottomBar(findSession)
    } else {
        ConversationComposerBar(
            model = model,
            key = key,
            host = host,
            thread = thread,
            snapshot = snapshot,
            draftState = draftState,
            transientInput = transientInput,
            online = online,
            stop = stop,
            readingWork = readingWork,
            choosingModel = choosingModel,
            dictation = dictation,
            dictationCallback = dictationCallback,
            answering = answering,
            stillTargeted = ::stillTargeted,
            composerFocus = composerFocus,
            onAnswerFocus = { answerFocused = it },
            onComposerFocused = { if (request != null && !minimized) minimized = true },
            onFollow = onFollow,
            onChooseModel = onChooseModel,
            onStop = onStop,
        )
    }
}

@Composable
internal fun RequestDock(
    request: Item,
    selected: Int,
    count: Int,
    minimized: Boolean,
    hasHistory: Boolean,
    onStep: (Int) -> Unit,
    onToggle: () -> Unit,
    content: @Composable (Item) -> Unit,
) {
    val focus = LocalFocusManager.current
    val question = request.kind == ItemKind.Question
    val swipeThresholdPx = with(LocalDensity.current) { 48.dp.toPx() }
    val currentOnStep by rememberUpdatedState(onStep)
    val currentSelected by rememberUpdatedState(selected)
    val currentCount by rememberUpdatedState(count)
    val swipeModifier =
        if (count > 1) {
            Modifier.pointerInput(swipeThresholdPx) {
                var dragX = 0f
                detectHorizontalDragGestures(
                    onDragStart = { dragX = 0f },
                    onHorizontalDrag = { _, dragAmount -> dragX += dragAmount },
                    onDragEnd = {
                        val total = currentCount
                        if (total <= 1) return@detectHorizontalDragGestures
                        when {
                            dragX < -swipeThresholdPx -> {
                                focus.clearFocus(force = true)
                                currentOnStep((currentSelected + 1) % total)
                            }
                            dragX > swipeThresholdPx -> {
                                focus.clearFocus(force = true)
                                currentOnStep((currentSelected - 1 + total) % total)
                            }
                        }
                    },
                )
            }
        } else Modifier
    Box(swipeModifier.fillMaxWidth()) {
        RequestPanel(!minimized && question) {
            RequestToggle(request, selected, count, minimized, onStep = { next ->
                focus.clearFocus(force = true)
                onStep(next)
            }) {
                focus.clearFocus(force = true)
                onToggle()
            }
            if (!minimized) key(request.id) {
                BoxWithConstraints(Modifier.fillMaxWidth()) {
                    val preferredHeight = if (question) 440.dp else 340.dp
                    val minCardHeight = with(LocalDensity.current) { 200.sp.toDp() }
                    // Allow the dock to borrow space from history before clipping a wrapped action row.
                    val limit = if (hasHistory) maxHeight * 0.7f else maxHeight
                    val available = if (question) maxOf(limit, minCardHeight.coerceAtMost(maxHeight)) else limit
                    val dockHeight = minOf(preferredHeight, available)
                    Column(Modifier.heightIn(max = dockHeight).verticalScroll(rememberScrollState())) {
                        if (question) {
                            // In a shorter window the whole card can scroll too.
                            Box(Modifier.heightIn(max = maxOf(dockHeight, minCardHeight))) { content(request) }
                        } else content(request)
                    }
                }
            }
        }
    }
}

@Stable
private class DictationCallbackHolder {
    var onWords: (String) -> Unit = {}
}

@Composable
private fun ConversationComposerBar(
    model: AppModel,
    key: ThreadKey,
    host: HostState,
    thread: RiverPilotThread,
    snapshot: Snapshot,
    draftState: MessageDraft,
    transientInput: MutableState<Boolean>,
    online: Boolean,
    stop: ActionFeedback,
    readingWork: Boolean,
    choosingModel: Boolean,
    dictation: Dictation?,
    dictationCallback: DictationCallbackHolder,
    answering: Item?,
    stillTargeted: () -> Boolean,
    composerFocus: FocusRequester,
    onAnswerFocus: (Boolean) -> Unit,
    onComposerFocused: () -> Unit,
    onFollow: () -> Unit,
    onChooseModel: () -> Unit,
    onStop: () -> Unit,
) {
    val store = model.store
    var queueFailed by remember(draftState) { mutableStateOf(false) }
    val focus = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    // Keep picker results and uploads bound to the message even while its controls are hidden.
    val canAttach = snapshot.capabilities?.attachments == true
    val attacher = rememberAttacher(store, key.host, draftState, enabled = canAttach && draftState.ready && online)
    // A move closes the composer. Uploads and unaccepted dictation aren't in the saved draft yet.
    if (attacher.busy || dictation?.session != null) {
        DisposableEffect(transientInput) {
            transientInput.value = true
            onDispose { transientInput.value = false }
        }
    }
    val editable = answering != null || draftState.ready
    val lifetime = key(dictationCallback) { rememberCoroutineScope() }
    fun active() = lifetime.isActive && stillTargeted()
    // End the gesture, not the support check, when the destination changes or is covered.
    DisposableEffect(dictation, dictationCallback, draftState, editable, readingWork, choosingModel) {
        onDispose {
            dictation?.session?.cancel()
            dictation?.problem = null
        }
    }
    fun String.appendWords(words: String) = this + (if (isEmpty() || last().isWhitespace()) "" else " ") + words

    if (answering != null) {
        val question = checkNotNull(answering.singleQuestion)
        // Recreate the IME connection, focus and send gesture for each distinct answer.
        key(key, answering.id, question.id) {
            val drafts = model.drafts
            val draftKey = drafts.key(key.host, answering)
            val answers by drafts.drafts.collectAsStateWithLifecycle()
            val answer = answers[draftKey] ?: QuestionDraft()
            fun change(edit: (String) -> String) {
                if (!active()) return
                drafts.editAnswer(key.host, answering, question.id) { it.copy(text = edit(it.text), skipped = null) }
            }
            dictationCallback.onWords = { words -> change { it.appendWords(words) } }
            AnswerComposer(
                question, answer, online && host.hasCurrentSnapshot,
                onFocusChange = onAnswerFocus,
                onChange = { text -> change { text } },
                onSend = send@{
                    if (!active() || dictation?.session != null) return@send
                    if (store.connection.value != ConnectionState.Open || store.host(key.host)?.hasCurrentSnapshot != true) return@send
                    if (drafts.drafts.value[draftKey]?.answers?.get(question.id)?.text.isNullOrBlank()) return@send
                    drafts.answer(key.host, answering)
                    focus.clearFocus()
                    keyboard?.hide()
                },
                dictation = dictation, stop = stop.takeIf { thread.isRunning }, onStop = onStop,
            )
        }
        return
    }
    val draft = draftState.text
    val attached = draftState.attachments
    fun change(text: String) {
        if (!active()) return
        draftState.text = text
        queueFailed = false
    }
    dictationCallback.onWords = { words -> change(draftState.text.appendWords(words)) }
    if (queueFailed) Text(stringResource(R.string.send_storage_failed), Modifier.padding(horizontal = 12.dp), style = MaterialTheme.typography.bodySmall)
    MessageDraftProblem(draftState)
    val sendable = draftState.canSubmit && (draft.isNotBlank() || attached.isNotEmpty()) && !attacher.busy && (online || store.queuesSends(key))

    fun sendMessage(delivery: Delivery) {
        if (!active() || dictation?.session != null) return
        if (!draftState.canSubmit || draft != draftState.text || attached != draftState.attachments) return
        val finish = draftState.submit()
        store.send(key.host, key.thread, draft.trim(), draftState.requestId, delivery = delivery, attachments = attached) { receipt ->
            val accepted = receipt != SendReceipt.StorageUnavailable
            val retained = finish(accepted)
            queueFailed = !accepted && retained
            retained
        }
        onFollow()
        // The message is on its way: the keyboard gives the screen back to the conversation.
        focus.clearFocus()
        keyboard?.hide()
    }
    val canShowModel = snapshot.capabilities?.modelSettings == true && host.hasRow(key.thread)
    val defaultModelLabel = stringResource(R.string.conversation_model_default)
    val modelLabel = remember(thread.model, thread.effort, thread.chosenWindow, defaultModelLabel) {
        composerModelLabel(thread.model, thread.effort, thread.chosenWindow, defaultModelLabel)
    }
    ConversationComposer(
        text = draft, writtenAnswer = false, editable = editable, dictation = dictation,
        onChange = ::change,
        stop = stop.takeIf { thread.isRunning }, canStop = online, onStop = onStop,
        canSend = sendable,
        onSend = { sendMessage(thread.sendDelivery) },
        onQueueAfterTurn = if (thread.isRunning && snapshot.capabilities?.queueAfterTurn == true) {
            { sendMessage(Delivery.QueueAfterTurn) }
        } else null,
        // The file goes to the computer when it is picked, so there must be one to take it.
        attacher = attacher.takeIf { canAttach }, canAttach = draftState.ready && online,
        modelLabel = modelLabel.takeIf { canShowModel },
        canChooseModel = online,
        onChooseModel = {
            keyboard?.hide()
            onChooseModel()
        }.takeIf { canShowModel },
        modelPickerOpen = choosingModel,
        composerFocus = composerFocus,
        onFocusChange = { if (it) onComposerFocused() },
        attachments = {
            ComposerAttachments(attached, attacher) { draftState.attachments = draftState.attachments - it }
        },
    )
}

@Composable
internal fun ComposerAttachments(attached: List<Attachment>, attacher: Attacher, onRemove: (Attachment) -> Unit) {
    AttachmentsRow(attached, Modifier.padding(start = 2.dp, end = 2.dp, top = 4.dp), insideComposer = true, pending = attacher.pending, onRemove = onRemove)
    val attaching = attacher.error
    if (attaching != null) {
        Text(
            attaching,
            Modifier.padding(horizontal = 12.dp).testTag("attach-status").semantics { liveRegion = LiveRegionMode.Polite },
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.error,
        )
    }
}

@Composable
private fun TranscriptMessageRow(
    item: ai.river.pilot.kit.Item,
    hostId: String,
    store: ai.river.pilot.kit.ThreadStore,
    drafts: ai.river.pilot.kit.QuestionDrafts,
    fromTitle: String?,
    place: TurnPlace,
    showTimes: Boolean,
    onQuote: ((String, String) -> Unit)?,
    onOpenThread: (String) -> Unit,
) {
    LocalChatRecompositionObserver.current?.let { observer ->
        SideEffect { observer.onMessageComposed(item.id) }
    }
    MessageView(item, hostId, store, drafts, fromTitle, place, showTimes = showTimes, onQuote = onQuote, onOpenThread = onOpenThread)
}

@Composable
private fun TranscriptWorkRow(
    id: String,
    activity: TurnReading.WorkActivity,
    running: Boolean,
    store: ai.river.pilot.kit.ThreadStore,
    key: ThreadKey,
    scroll: ScrollFollow,
    list: LazyListState,
    open: (String?) -> Unit,
) {
    LocalChatRecompositionObserver.current?.let { observer ->
        SideEffect { observer.onWorkComposed(id) }
    }
    var expanded by rememberSaveable(key.host, key.thread, id) { mutableStateOf(false) }
    var collapsed by remember { mutableStateOf(false) }
    if (collapsed) LaunchedEffect(list) {
        // Check the viewport after the work details have left the layout, not at tap time.
        androidx.compose.runtime.withFrameNanos { }
        if (!expanded && !list.canScrollForward && !list.isScrollInProgress) scroll.follow.value = true
        collapsed = false
    }
    val toggle = foldClick(expanded) {
        collapsed = expanded
        expanded = !expanded
        if (expanded) scroll.follow.value = false
    }
    WorkGroup(id, activity, running, expanded, toggle, open) {
        InlineWork(it, store, key, activity.items) { open(null) }
    }
}

@Composable
private fun PendingSendRow(
    send: PendingSend,
    key: ThreadKey,
    online: Boolean,
    draftState: MessageDraft,
    store: ai.river.pilot.kit.ThreadStore,
    capabilities: ai.river.pilot.kit.Capabilities?,
    onRestored: () -> Unit,
) {
    val afterTurn = send.delivery == Delivery.QueueAfterTurn
    Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(4.dp)) {
        UserBubble(
            send.item.text,
            note = when {
                send.error != null -> null
                !online && send.commandId != null -> stringResource(R.string.conversation_waiting_to_send)
                afterTurn -> stringResource(R.string.conversation_queueing_after_turn)
                else -> stringResource(R.string.request_sending)
            },
            attachments = send.item.attachments.orEmpty(),
        )
        if (send.error != null) {
            val errorLabel =
                when {
                    send.commandId != null -> send.error.orEmpty()
                    send.delivery == Delivery.Steer -> stringResource(R.string.conversation_not_sent)
                    else -> stringResource(R.string.conversation_delivery_unconfirmed)
                }
            Text(errorLabel, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
            Row {
                if (send.commandId != null || send.delivery != Delivery.Queue) {
                    TextButton(
                        enabled = if (afterTurn) {
                            capabilities?.queueAfterTurn == true && (store.queuesSends(key) || send.commandId == null && online)
                        } else send.commandId != null || online || store.queuesSends(key),
                        onClick = { store.retryPending(key, send.id) },
                        modifier = Modifier.testTag("retry-send"),
                    ) { Text(stringResource(R.string.inbox_retry)) }
                }
                if (send.commandId == null) {
                    val canRestore by
                        remember(draftState) {
                            derivedStateOf {
                                draftState.ready && draftState.text.isEmpty() && draftState.attachments.isEmpty()
                            }
                        }
                    TextButton(
                        enabled = canRestore,
                        onClick = {
                            if (canRestore) {
                                draftState.replace(send.item.text, send.item.attachments.orEmpty())
                                store.discardPending(key, send.id)
                                onRestored()
                            }
                        },
                    ) { Text(stringResource(R.string.conversation_restore)) }
                }
                TextButton(onClick = { store.discardPending(key, send.id) }) { Text(stringResource(R.string.conversation_delete)) }
            }
        }
    }
}

@Composable
private fun ThreadPullRequest(model: AppModel, key: ThreadKey) {
    val computers = rememberThreadComputers(model)
    val rows = model.dashboardRows()
    val pages = remember(rows, key) {
        rows.filter { it.threadKey == key && it.pr.state.equals("open", ignoreCase = true) && ai.river.pilot.kit.githubPullRequest(it.pr.url, it.pr.number) }
            .sortedByDescending { it.pr.lastCheckedAt }
    }
    val host = computers.hosts.firstOrNull { it.id == key.host }
    val supported = host?.snapshot?.capabilities?.documents == true
    val ready = supported && host?.hasCurrentSnapshot == true
    LaunchedEffect(key, ready, host?.syncGeneration, host?.thread(key.thread)?.isRunning) {
        if (ready) model.docs.refresh(model.store, key.host)
    }
    val documents by model.docs.hosts.collectAsStateWithLifecycle()
    val plans = if (supported) documents[key.host]?.plans.orEmpty() else emptyList()
    val plan = remember(plans, key) { activePlan(key.thread, plans) }
    ThreadChips(plan, pages.map { it.pr }, openPlan = { model.openPlan(key.host, it) },
        openPr = { pages.firstOrNull()?.let { model.openPR(it, pages) } }, live = key.host in computers.liveHosts)
}

/** What an open editor of a queued message asks of the store, which owes the host a release however the editor ends. */
private class QueuedEditor(
    /** Has the host hold the message back; false while it is on its way out. */
    val hold: () -> Boolean,
    /** Saves the new text and releases the message; false when the host did not confirm it. */
    val save: suspend (String) -> Boolean,
    /** Releases the message as it was. */
    val release: () -> Unit,
)

/**
 * A message waiting for the turn to end, with what the user can do about it: change its text in
 * place, send it without waiting, or drop it.
 */
@Composable
private fun QueuedBubble(
    model: AppModel,
    key: ThreadKey,
    message: QueuedMessage,
    enabled: Boolean,
    change: QueuedChange?,
    onChange: (QueuedChange) -> Unit,
    editor: QueuedEditor,
) {
    val draft = if (message.isQuestionReply) null else rememberMessageDraft(model, key, recipient = null, queuedMessage = message.id)
    var holdRefused by remember(message.id) { mutableStateOf(false) }
    if (draft != null && draft.queuedEditOpen && !holdRefused) {
            val scope = rememberCoroutineScope()
            val text = if (draft.hasText) draft.text else message.prompt
            var saving by remember(message.id) { mutableStateOf(false) }
            var unsaved by remember(message.id) { mutableStateOf(false) }
            var saved by remember(message.id) { mutableStateOf(false) }
            // The computer holds the message back while this is on screen and no longer: leaving the
            // thread, or scrolling the editor away, releases it. The text stays for the return,
            // and a save then says whether the message was still there to change.
            DisposableEffect(message.id) {
                if (!editor.hold()) holdRefused = true
                onDispose { if (!saved) editor.release() }
            }
            val save: () -> Unit = {
                saving = true
                val revision = draft.requestId
                scope.launch {
                    saved = editor.save(text.trim())
                    unsaved = !saved
                    saving = false
                    if (saved) draft.discardIfCurrent(revision)
                }
            }
            QueuedEditorContent(
                message, text, enabled, draft.ready, saving, unsaved,
                onEdit = { draft.editQueuedText(it, message.prompt) }, onCancel = draft::discard,
                onSave = save, problem = { MessageDraftProblem(draft) },
            )
    } else {
        QueuedBubbleContent(message, enabled, change, onChange, onEdit = draft?.let {
            { holdRefused = false; it.openQueuedEdit() }
        })
    }
}

@Composable
internal fun QueuedEditorContent(
    message: QueuedMessage,
    text: String,
    enabled: Boolean,
    ready: Boolean,
    saving: Boolean,
    unsaved: Boolean,
    onEdit: (String) -> Unit,
    onCancel: () -> Unit,
    onSave: () -> Unit,
    problem: @Composable () -> Unit,
) {
    Column(Modifier.fillMaxWidth().testTag("queued-${message.id}"), horizontalAlignment = Alignment.End) {
            RiverPilotTextField(
                value = text,
                onValueChange = onEdit,
                placeholder = stringResource(R.string.conversation_edit_queued),
                enabled = ready && !saving,
                maxLines = 6,
                modifier = Modifier.fillMaxWidth().testTag("queued-editor"),
            )
            problem()
            if (unsaved) {
                Text(
                    stringResource(R.string.conversation_edit_refused),
                    Modifier.testTag("queued-unsaved").semantics { liveRegion = LiveRegionMode.Polite },
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }
            Row {
                TextButton(enabled = !saving, onClick = onCancel, modifier = Modifier.testTag("cancel-queued")) { Text(stringResource(R.string.common_cancel)) }
                TextButton(
                    enabled = enabled && ready && !saving && text.isNotBlank(),
                    onClick = onSave,
                    modifier = Modifier.testTag("save-queued"),
                ) { Text(stringResource(if (saving) R.string.conversation_saving else R.string.conversation_save)) }
            }
    }
}

@Composable
internal fun QueuedBubbleContent(
    message: QueuedMessage,
    enabled: Boolean,
    change: QueuedChange?,
    onChange: (QueuedChange) -> Unit,
    onEdit: (() -> Unit)?,
) {
    val actionable = enabled && change == null && !message.isSending
    Column(Modifier.fillMaxWidth().testTag("queued-${message.id}"), horizontalAlignment = Alignment.End) {
        val status = stringResource(when (change) {
            QueuedChange.Sending -> R.string.request_sending
            QueuedChange.Deleting -> R.string.conversation_deleting
            QueuedChange.Editing -> R.string.conversation_opening
            QueuedChange.Saving -> R.string.conversation_saving
            null -> when {
                message.isSending -> R.string.request_sending
                message.isEditing -> R.string.conversation_being_edited
                else -> R.string.conversation_queued
            }
        })
        if (message.isQuestionReply) {
            RecordedReply(message.id, message.message?.questions.orEmpty())
            Text(status, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        } else {
            UserBubble(message.prompt, note = status, attachments = message.attachments.orEmpty())
        }
        Row {
            if (onEdit != null) {
                TextButton(
                    enabled = actionable,
                    modifier = Modifier.testTag("edit-queued-${message.id}"),
                    onClick = onEdit,
                ) { Text(stringResource(R.string.conversation_edit)) }
            }
            TextButton(
                enabled = actionable,
                modifier = Modifier.testTag("send-queued-${message.id}"),
                onClick = { onChange(QueuedChange.Sending) },
            ) { Text(stringResource(R.string.conversation_send_now)) }
            TextButton(
                enabled = actionable,
                modifier = Modifier.testTag("delete-queued-${message.id}"),
                onClick = { onChange(QueuedChange.Deleting) },
            ) { Text(stringResource(R.string.conversation_delete)) }
        }
    }
}
