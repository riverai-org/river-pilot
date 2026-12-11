package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.AppModel
import ai.river.pilot.MessageDraft
import ai.river.pilot.kit.Action
import ai.river.pilot.kit.Answer
import ai.river.pilot.kit.Delivery
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.ActionFeedback
import ai.river.pilot.kit.ActionSubmission
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.PendingSend
import ai.river.pilot.kit.PullUpRefresh
import ai.river.pilot.kit.QueuedChange
import ai.river.pilot.kit.QueuedMessage
import ai.river.pilot.kit.SendReceipt
import ai.river.pilot.kit.Sought
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.isUnpairedHost
import ai.river.pilot.kit.mark
import ai.river.pilot.kit.owner
import ai.river.pilot.kit.ownerHostName
import ai.river.pilot.kit.threadTitle
import androidx.core.text.BidiFormatter
import ai.river.pilot.kit.ThreadSyncStatus
import ai.river.pilot.kit.TranscriptEntry
import ai.river.pilot.kit.TurnReading
import androidx.compose.foundation.clickable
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
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.ui.draw.rotate
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowLeft
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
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
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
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
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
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
    val unpairedHost = fallbackInfo?.unpaired == true
    val ownerHostName = fallbackInfo?.ownerHostName
    val fallbackTitle = fallbackInfo?.fallbackTitle
    val thread = host?.thread(key.thread)
    var stop by remember(key) { mutableStateOf(ActionSubmission()) }
    var work by rememberSaveable(key.host, key.thread, stateSaver = workSelection) { mutableStateOf<TranscriptEntry.Work?>(null) }
    var changingReadState by remember(key) { mutableStateOf(false) }
    var showTimes by rememberSaveable(key.host, key.thread) { mutableStateOf(false) }
    val list = rememberLazyListState()
    val draft = rememberMessageDraft(model, key, key)
    var choosingModel by rememberSaveable(key.host, key.thread) { mutableStateOf(false) }
    var forceStopping by remember(key) { mutableStateOf(false) }
    val followState = rememberSaveable(key.host, key.thread) { mutableStateOf(true) }
    val pendingCountState = rememberSaveable(key.host, key.thread) { mutableIntStateOf(0) }
    val scroll = remember(key, followState, pendingCountState) { ScrollFollow(followState, pendingCountState) }
    val uris = LocalUriHandler.current
    val snapshots by model.dashboard.snapshots.collectAsStateWithLifecycle()
    val openPrUrl =
        remember(host, snapshots, key) {
            model.dashboard
                .pullRequests(model.store)
                .filter { it.threadKey == key }
                .maxByOrNull { it.pr.lastCheckedAt.orEmpty() }
                ?.pr
                ?.url
                ?.takeIf { it.startsWith("https://github.com/") }
        }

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

    Scaffold(
        modifier = Modifier.imePadding(),
        containerColor = ConversationColors.page, contentColor = MaterialTheme.colorScheme.onSurface,
        topBar = {
            CenterAlignedTopAppBar(
                colors = TopAppBarDefaults.topAppBarColors(containerColor = ConversationColors.page),
                expandedHeight = RiverPilotMetrics.topBarHeight,
                title = {
                    if (thread == null) {
                        Text(
                            fallbackTitle ?: stringResource(R.string.conversation_title),
                            style = MaterialTheme.typography.titleMedium,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    } else {
                        ThreadHeading(thread, host)
                    }
                },
                navigationIcon = {
                    IconButton(onClick = onBack, modifier = Modifier.testTag("back")) {
                        Icon(Icons.AutoMirrored.Filled.KeyboardArrowLeft, contentDescription = stringResource(R.string.inbox_back), modifier = Modifier.size(28.dp))
                    }
                },
                actions = {
                    if (host?.error != null) {
                        IconButton(onClick = { store.resync(key.host) }, enabled = host.online, modifier = Modifier.testTag("retry-thread")) {
                            Icon(Icons.Filled.Refresh, contentDescription = stringResource(R.string.inbox_retry))
                        }
                    }
                    if (thread != null) {
                        var menu by remember(key) { mutableStateOf(false) }
                        Box {
                            IconButton(onClick = { menu = true }, enabled = !changingReadState) {
                                if (changingReadState) {
                                    val label = stringResource(R.string.conversation_updating_read_status)
                                    CircularProgressIndicator(Modifier.size(20.dp).semantics { contentDescription = label }, strokeWidth = 2.dp)
                                } else Icon(Icons.Filled.MoreVert, stringResource(R.string.conversation_options), Modifier.rotate(90f))
                            }
                            DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                                DropdownMenuItem(text = { Text(stringResource(if (thread.unread) R.string.conversation_mark_read else R.string.conversation_mark_unread)) }, onClick = {
                                    menu = false
                                    setUnread(!thread.unread)
                                }, enabled = host.online && connection == ConnectionState.Open && !changingReadState)
                                DropdownMenuItem(text = { Text(stringResource(if (showTimes) R.string.conversation_hide_times else R.string.conversation_show_times)) }, onClick = { menu = false; showTimes = !showTimes })
                                if (openPrUrl != null) {
                                    DropdownMenuItem(
                                        text = { Text(stringResource(R.string.conversation_open_pr)) },
                                        onClick = {
                                            menu = false
                                            runCatching { uris.openUri(openPrUrl) }
                                        },
                                        modifier = Modifier.testTag("menu-open-pr"),
                                    )
                                }
                                DropdownMenuItem(text = { Text(stringResource(R.string.nav_settings)) }, onClick = { menu = false; onSettings() })
                                // Only where the computer sent the thread's settings: the picker sends all three back.
                                if (host.snapshot?.capabilities?.modelSettings == true && host.hasRow(key.thread)) DropdownMenuItem(text = { Text(stringResource(R.string.conversation_model)) }, onClick = {
                                    menu = false
                                    choosingModel = true
                                }, enabled = host.online && connection == ConnectionState.Open, modifier = Modifier.testTag("thread-model"))
                                if (thread.isRunning) DropdownMenuItem(text = { Text(stringResource(R.string.conversation_force_stop)) }, onClick = {
                                    menu = false
                                    forceStopping = true
                                }, enabled = host.online && connection == ConnectionState.Open, modifier = Modifier.testTag("force-stop"))
                            }
                        }
                    }
                    if (thread == null || changingReadState || !host.online || host.error != null || connection != ConnectionState.Open) {
                        ConnectionStatus(model, hostId = key.host, onSettings = onSettings)
                    }
                },
            )
        },
    ) { padding ->
        Column(Modifier.padding(padding).fillMaxSize()) {
            if (host?.snapshot != null && thread != null) {
                ThreadLinks(model, key) {
                    Conversation(model, key, host, thread, list, draft, scroll, stop.feedback, changingReadState, showTimes, readingWork = work != null, choosingModel = choosingModel, onWork = { work = it }, onChooseModel = { choosingModel = true }, onStop = stopTurn@{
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
                if (!unpairedHost) SyncStrip(model, key)
            }
        }
    }
    work?.let { opened ->
        ThreadLinks(model, key) { WorkSheet(model, key, opened, onDismiss = { work = null }) }
    }
    if (choosingModel && thread != null && host.hasRow(key.thread)) ModelSheet(model, key, thread, onDismiss = { choosingModel = false })
    if (forceStopping) {
        ForceStopDialog(onDismiss = { forceStopping = false }) { tools ->
            forceStopping = false
            scope.launch { store.act(key.host, if (tools) Action.KillThreadAndTools(key.thread) else Action.KillThread(key.thread)) }
        }
    }
}

@Composable
private fun ThreadHeading(thread: RiverPilotThread, host: HostState) {
    val items = host.snapshot?.items
    val hasRequest = remember(thread.id, items) { items.orEmpty().any { it.threadId == thread.id && it.isPendingRequest } }
    val needsYou = thread.status == ThreadStatus.Waiting || hasRequest || (host.snapshot?.alerts?.get(thread.id) ?: 0) > 0
    val mark = thread.mark(needsYou)
    val status = when (thread.status) {
        ThreadStatus.Failed, ThreadStatus.Killed -> ThreadMark.Stopped.localizedLabel()
        ThreadStatus.Disconnected -> ThreadMark.Disconnected.localizedLabel()
        else -> when (mark) {
            ThreadMark.Unread -> stringResource(R.string.conversation_finished)
            ThreadMark.Delegating -> stringResource(R.string.work_title)
            else -> mark.localizedLabel()
        }
    }
    val warp = host.warps.firstOrNull { it.id == thread.warp }?.name?.takeIf { it.isNotBlank() }
    Column(Modifier.semantics(mergeDescendants = true) { heading() }.testTag("thread-heading"), horizontalAlignment = Alignment.CenterHorizontally) {
        Text(thread.title.ifEmpty { stringResource(R.string.search_untitled) }, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            StateMark(mark, dimension = 12.sp)
            Text(listOfNotNull(status, warp).joinToString(stringResource(R.string.conversation_detail_separator)), style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.Normal, color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 2, overflow = TextOverflow.Ellipsis)
        }
    }
}

/** How long "Up to date" stays after a check, so the reader sees that it finished. */
private const val UP_TO_DATE_MILLIS = 2_000L

/**
 * One line above the message field, where new messages arrive: whether this thread shows the
 * host's newest messages, and what the app is doing when it does not. It appears at once, so a
 * reader back from another app sees that messages are still on their way. "Up to date" follows
 * a check and then goes; a thread that is current when it opens shows no line.
 */
@Composable
private fun SyncStrip(
    model: AppModel,
    key: ThreadKey,
) {
    val store = model.store
    val current by remember(key) { store.syncStatus(key) }.collectAsStateWithLifecycle(remember(key) { store.currentSyncStatus(key) })
    val status = current
    var settled by remember(key) { mutableStateOf(true) }
    LaunchedEffect(key, status) {
        if (status == ThreadSyncStatus.UpToDate) {
            delay(UP_TO_DATE_MILLIS)
            settled = true
        } else {
            settled = false
        }
    }
    if (status == ThreadSyncStatus.Gone || (status == ThreadSyncStatus.UpToDate && settled)) return
    val text =
        when (status) {
            is ThreadSyncStatus.Reconnecting -> stringResource(if (status.reason == null) R.string.conversation_relay_connecting else R.string.conversation_relay_reconnecting)
            is ThreadSyncStatus.HostAway -> {
                val name = status.name ?: stringResource(R.string.conversation_default_desktop)
                val seen = status.lastSeenMillis
                if (seen == null) stringResource(R.string.conversation_host_connect, name)
                else stringResource(R.string.conversation_host_connect_last_seen, name, timeAgo(seen, System.currentTimeMillis()))
            }
            ThreadSyncStatus.Checking -> stringResource(R.string.conversation_sync_checking)
            ThreadSyncStatus.UpToDate, ThreadSyncStatus.Gone -> stringResource(R.string.conversation_sync_current)
            is ThreadSyncStatus.Failed -> stringResource(R.string.conversation_sync_failed)
        }
    val stale = status is ThreadSyncStatus.Failed || (status is ThreadSyncStatus.Reconnecting && status.reason != null)
    Column(Modifier.fillMaxWidth().testTag("sync-status")) {
        if (status.isBusy) LinearProgressIndicator(Modifier.fillMaxWidth().height(2.dp)) else Spacer(Modifier.height(2.dp))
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

@Composable
private fun ColumnScope.Conversation(
    model: AppModel,
    key: ThreadKey,
    host: HostState,
    thread: RiverPilotThread,
    list: LazyListState,
    draftState: MessageDraft,
    scroll: ScrollFollow,
    stop: ActionFeedback,
    changingReadState: Boolean,
    showTimes: Boolean,
    readingWork: Boolean,
    choosingModel: Boolean,
    onWork: (TranscriptEntry.Work) -> Unit,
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
    // Reconcile docked requests against full loaded entries so older resolutions still suppress stale snapshot copies.
    val docked = remember(snapshot.items, transcript.entries, key) { ThreadTriage.docked(key.thread, snapshot.items, transcript.entries) }
    val entries = remember(transcript.shown, docked?.id, queuedIds) {
        transcript.shown.filter { it.id != docked?.id && (it !is TranscriptEntry.Message || it.item.kind != ItemKind.User || it.item.id !in queuedIds) }
    }
    val entryIds = remember(entries) { entries.mapTo(HashSet()) { it.id } }
    val remoteFromIds = remember(entries, titles) {
        entries.mapNotNullTo(HashSet()) { entry ->
            val from = (entry as? TranscriptEntry.Message)?.item?.from ?: return@mapNotNullTo null
            from.takeIf { it !in titles }
        }
    }
    val remoteFromTitles by remember(store, remoteFromIds) { store.observeThreadTitles(remoteFromIds) }
        .collectAsStateWithLifecycle(emptyMap())
    val connection by store.connection.collectAsStateWithLifecycle()
    val online = host.online && connection == ConnectionState.Open && !host.syncing && host.error == null
    val single = docked?.takeIf { it.kind == ItemKind.Question }?.request?.questions?.singleOrNull()
    val working =
        thread.isRunning && docked == null &&
            entries.none { (it is TranscriptEntry.Work && it.running) || (it is TranscriptEntry.Message && it.item.isPendingRequest) }
    val recovery = when (thread.status) {
        ThreadStatus.Failed -> stringResource(R.string.conversation_turn_stopped)
        ThreadStatus.Disconnected -> stringResource(R.string.conversation_turn_disconnected)
        else -> null
    }
    val latestNotification = entries.lastOrNull { it is TranscriptEntry.Message && it.item.isDelivery }?.id
    // What the host raised on this thread and nobody has dismissed yet.
    val alerts = remember(snapshot.items, key) { snapshot.items.filter { it.threadId == key.thread && it.isOpenAlert } }
    // Dismissing a failure names the error it clears, and the host takes only the newest.
    val latestError = remember(transcript.items) { transcript.items.lastOrNull { it.kind == ItemKind.Error } }
    val draft = draftState.text
    val attached = draftState.attachments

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
    LaunchedEffect(tail, entries.size, queued.size, pending.size, transcript.loaded, working, recovery, showTimes) {
        // A new local send shows its bubble. An acknowledgement can arrive after the reader scrolled away.
        if (pending.size > scroll.pendingCount.intValue) follow = true
        scroll.pendingCount.intValue = pending.size
        if (follow) list.scrollToEnd()
    }
    LaunchedEffect(key) { snapshotFlow { list.layoutInfo.viewportSize.height }.collect { if (follow) list.scrollToEnd() } }
    // The row the user reads is the anchor a refresh keeps in view; at the bottom there is none.
    // Ignore non-entry header keys like "load-earlier" so scrolling to the top anchors the first real row.
    LaunchedEffect(key, readingWork) {
        if (readingWork) return@LaunchedEffect
        snapshotFlow {
            if (follow) {
                null
            } else {
                list.layoutInfo.visibleItemsInfo.firstOrNull { item ->
                    val id = item.key as? String ?: return@firstOrNull false
                    id != BOTTOM && id != "load-earlier" && id != "earlier-work-only" && id != "loading" && id != "retry"
                }?.key as? String
            }
        }.collect { visible -> store.setTranscriptAnchor(key, visible) }
    }
    LaunchedEffect(transcript.loaded, thread.unread, latestNotification, changingReadState) {
        // The host can echo an explicit unread mark before it confirms the action and we close the thread.
        if (transcript.loaded && thread.unread && !changingReadState) store.act(key.host, Action.SetUnread(key.thread, unread = false))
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
    val conclusions = remember(transcript.items, thread.status) { TurnReading.conclusions(transcript.items, thread.status.turnUnfinished) }
    val links = remember(entries) { TurnReading.answerLinks(entries) }
    val byId = remember(transcript.items) { transcript.items.associateBy { it.id } }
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
    var prependAnchors by remember(key) { mutableStateOf<List<Triple<String, Int, Int>>?>(null) }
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
    val jump: (String) -> Unit = { id ->
        val index = entries.indexOfFirst { it.contains(id) }
        if (index >= 0) {
            // The reader asked to be elsewhere than the newest message.
            follow = false
            scope.launch { list.animateScrollToItem(lead + index) }
        }
    }
    // "Show question" on an answer whose question is not loaded: the store reads earlier messages
    // until the question is among them, and then it is shown. `shown` waits for the rows that hold it.
    var seeking by remember(key) { mutableStateOf<String?>(null) }
    var unfound by remember(key) { mutableStateOf(emptySet<String>()) }
    var shown by remember(key) { mutableStateOf<String?>(null) }
    LaunchedEffect(shown, entries) {
        val wanted = shown ?: return@LaunchedEffect
        if (entries.any { it.contains(wanted) }) {
            shown = null
            jump(wanted)
        }
    }
    val seek: (String) -> Unit = { id ->
        // The reader asked for an earlier message: the newest one is no longer followed.
        follow = false
        prependAnchors = null
        seeking = id
        scope.launch {
            val ended = store.seekEarlier(key, id)
            if (seeking == id) seeking = null
            when (ended) {
                Sought.Found -> shown = id
                Sought.Unfound -> unfound = unfound + id
                // The card is "Show question" again: a tap searches again.
                Sought.Stopped -> Unit
            }
        }
    }
    val dismissOnScroll = rememberDismissKeyboardOnScroll()
    Column(Modifier.weight(1f).fillMaxWidth()) {
        ThreadPullRequest(model, key)
        TranscriptViewport(Modifier.weight(1f).fillMaxWidth(), Modifier.nestedScroll(dismissOnScroll).nestedScroll(pullUp), list,
            showJump = !follow && list.canScrollForward, jump = { follow = true; prependAnchors = null; scope.launch { list.scrollToEnd() } }) {
            if (hasEarlier) {
                val fetching = transcript.loading && !transcript.hidesEarlier
                item(key = "load-earlier") {
                    TextButton(
                        onClick = {
                            val visible =
                                list.layoutInfo.visibleItemsInfo.mapNotNull { item ->
                                    val id = item.key as? String ?: return@mapNotNull null
                                    if (id !in entryIds) return@mapNotNull null
                                    val index = entries.indexOfFirst { it.id == id }
                                    if (index < 0) null else Triple(id, index, item.offset)
                                }
                            if (transcript.hidesEarlier) {
                                prependAnchors = visible.takeIf { it.isNotEmpty() }
                                follow = false
                                store.revealEarlier(key)
                            } else if (store.loadEarlier(key)) {
                                prependAnchors = visible.takeIf { it.isNotEmpty() }
                                follow = false
                            }
                        },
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
                            )
                        val fromTitle = entry.item.from?.let { id -> titles[id] ?: remoteFromTitles[id] }
                        MessageView(entry.item, key.host, store, model.drafts, fromTitle, place, showTimes = showTimes) {
                            model.open(ThreadKey(store.hosts.value.owner(it, key.host), it))
                        }
                    }
                    is TranscriptEntry.Work -> {
                        val activity = remember(byId, entry.itemIds) {
                            TurnReading.WorkActivity(entry.itemIds.mapNotNull(byId::get))
                        }
                        WorkLine(entry.id, activity, entry.running && thread.isRunning) {
                            store.setTranscriptAnchor(key, entry.id)
                            onWork(entry)
                        }
                    }
                }
            }
            if (working) {
                item(key = "working") {
                    Text(
                        stringResource(R.string.conversation_working),
                        Modifier.testTag("working"),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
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
                PendingSendRow(send, key, online, draftState, draft, attached, store)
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
                PendingSendRow(send, key, online, draftState, draft, attached, store)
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
        SyncStrip(model, key)
        if (docked != null) {
            key(docked.id) {
                BoxWithConstraints(Modifier.fillMaxWidth()) {
                    val hasHistory = entries.isNotEmpty() || pending.isNotEmpty() || queued.isNotEmpty()
                    val preferredHeight = if (docked.kind == ItemKind.Question) 440.dp else 340.dp
                    val dockHeight = minOf(preferredHeight, if (hasHistory) maxHeight * 0.7f else maxHeight)
                    Column(Modifier.padding(horizontal = 12.dp).heightIn(max = dockHeight).verticalScroll(rememberScrollState())) {
                        if (docked.kind == ItemKind.Question) {
                            // Keep the actions below the scrolling options. In a shorter window the whole card can scroll too.
                            val minCardHeight = with(LocalDensity.current) { 200.sp.toDp() }
                            Box(Modifier.heightIn(max = maxOf(dockHeight, minCardHeight))) {
                                QuestionCard(docked, key.host, store, model.drafts, docked = true)
                            }
                        } else ApprovalCard(docked, key.host, store, docked = true)
                    }
                }
            }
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
    val focus = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    val drafts by model.drafts.drafts.collectAsStateWithLifecycle()
    val questionDraft = docked?.let { drafts[model.drafts.key(key.host, it)] }
    val answer = questionDraft?.answers?.get(single?.id) ?: Answer()
    // An answer belongs to its request. A message draft is still there after the request is over.
    val composing = if (single != null) answer.text else draft
    var queueFailed by remember(draftState) { mutableStateOf(false) }
    if (single == null && queueFailed) Text(stringResource(R.string.send_storage_failed), Modifier.padding(horizontal = 12.dp), style = MaterialTheme.typography.bodySmall)
    if (single == null) MessageDraftProblem(draftState)
    val attacher = rememberAttacher(store, key.host) { draftState.attachments = draftState.attachments + it }
    val canAttach = single == null && snapshot.capabilities?.attachments == true
    val sendable = draftState.canSubmit && (draft.isNotBlank() || attached.isNotEmpty()) && !attacher.busy && (online || store.queuesSends(key))

    fun sendMessage(delivery: Delivery) {
        val finish = draftState.submit()
        store.send(key.host, key.thread, draft.trim(), draftState.requestId, delivery = delivery, attachments = attached) { receipt ->
            val accepted = receipt != SendReceipt.StorageUnavailable
            val retained = finish(accepted)
            queueFailed = !accepted && retained
            retained
        }
        follow = true
        // The message is on its way: the keyboard gives the screen back to the conversation.
        focus.clearFocus()
        keyboard?.hide()
    }
    if (single == null) {
        AttachmentsRow(attached, Modifier.padding(horizontal = 12.dp).padding(top = 6.dp), onRemove = { draftState.attachments = draftState.attachments - it })
        val attaching = attacher.error ?: stringResource(R.string.conversation_attaching).takeIf { attacher.busy }
        if (attaching != null) {
            Text(
                attaching,
                Modifier.padding(horizontal = 12.dp).testTag("attach-status").semantics { liveRegion = LiveRegionMode.Polite },
                style = MaterialTheme.typography.bodySmall,
                color = if (attacher.error != null) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
    val canSteerRunning = single == null && thread.isRunning && sendable && online && snapshot.capabilities?.steers == true && pending.none { it.commandId != null }
    val canShowModel = single == null && snapshot.capabilities?.modelSettings == true && host.hasRow(key.thread)
    val defaultModelLabel = stringResource(R.string.conversation_model_default)
    val modelLabel = remember(thread.model, thread.effort, thread.chosenWindow, defaultModelLabel) {
        composerModelLabel(thread.model, thread.effort, thread.chosenWindow, defaultModelLabel)
    }
    ConversationComposer(
        text = composing, writtenAnswer = single != null, editable = if (single == null) draftState.ready else questionDraft?.sending != true,
        onChange = {
            if (single != null) model.drafts.set(key.host, docked, single.id, answer.copy(text = it, skipped = null)) else {
                draftState.text = it
                queueFailed = false
            }
        },
        stop = stop.takeIf { thread.isRunning }, canStop = online, onStop = onStop,
        canSend = if (single != null) online && questionDraft?.sending != true && answer.text.isNotBlank() else sendable,
        onSend = {
            if (single != null) {
                model.drafts.answer(key.host, docked)
                follow = true
                focus.clearFocus()
                keyboard?.hide()
            } else {
                sendMessage(thread.sendDelivery)
            }
        },
        // The file goes to the computer when it is picked, so there must be one to take it.
        onAttach = attacher.attach.takeIf { canAttach }, canAttach = draftState.ready && online && !attacher.busy,
        onSendAfterTurn = { sendMessage(Delivery.Queue) }.takeIf { canSteerRunning },
        modelLabel = modelLabel.takeIf { canShowModel },
        canChooseModel = online,
        onChooseModel = {
            keyboard?.hide()
            onChooseModel()
        }.takeIf { canShowModel },
        keepExpanded = choosingModel,
    )
    // Send joins a running turn, as Enter does on the desktop. The other choice is offered while it
    // applies: a message for a computer out of reach or one that takes no steer from a phone, or behind
    // a message still waiting to be confirmed, waits for the turn whichever is tapped.
    if (canSteerRunning) {
        Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(
                stringResource(R.string.conversation_steer_hint),
                Modifier.weight(1f),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            TextButton(modifier = Modifier.testTag("send-after-turn"), onClick = { sendMessage(Delivery.Queue) }) { Text(stringResource(R.string.conversation_queue_for_turn)) }
        }
    }
}

@Composable
private fun PendingSendRow(
    send: PendingSend,
    key: ThreadKey,
    online: Boolean,
    draftState: MessageDraft,
    draft: String,
    attached: List<ai.river.pilot.kit.Attachment>,
    store: ai.river.pilot.kit.ThreadStore,
) {
    Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(4.dp)) {
        UserBubble(
            send.item.text,
            note = if (send.error != null) null else stringResource(if (!online && send.commandId != null) R.string.conversation_waiting_to_send else R.string.request_sending),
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
                if (send.commandId != null || send.delivery == Delivery.Steer) {
                    TextButton(
                        enabled = send.commandId != null || online || store.queuesSends(key),
                        onClick = { store.retryPending(key, send.id) },
                        modifier = Modifier.testTag("retry-send"),
                    ) { Text(stringResource(R.string.inbox_retry)) }
                }
                if (send.commandId == null) {
                    TextButton(
                        enabled = draftState.ready && draft.isEmpty() && attached.isEmpty(),
                        onClick = {
                            draftState.replace(send.item.text, send.item.attachments.orEmpty())
                            store.discardPending(key, send.id)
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
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val snapshots by model.dashboard.snapshots.collectAsStateWithLifecycle()
    val pr = remember(hosts, snapshots, key) {
        model.dashboard.pullRequests(model.store).filter { it.threadKey == key }.maxByOrNull { it.pr.lastCheckedAt.orEmpty() }?.pr
    } ?: return
    val uris = LocalUriHandler.current
    var linkFailed by remember(pr.url) { mutableStateOf(false) }
    val open = if (pr.url.startsWith("https://github.com/")) {
        {
            try {
                uris.openUri(pr.url)
                linkFailed = false
            } catch (failure: IllegalArgumentException) {
                linkFailed = true
            }
        }
    } else null
    ThreadPullRequestStrip(pr, open)
    if (linkFailed) Text(
        stringResource(R.string.conversation_pr_browser_failed),
        Modifier.padding(horizontal = 16.dp), style = MaterialTheme.typography.bodySmall,
    )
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
    val actionable = enabled && change == null && !message.isSending
    val draft = if (message.isQuestionReply) null else rememberMessageDraft(model, key, recipient = null, queuedMessage = message.id)
    var holdRefused by remember(message.id) { mutableStateOf(false) }
    Column(Modifier.fillMaxWidth().testTag("queued-${message.id}"), horizontalAlignment = Alignment.End) {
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
            val save = {
                saving = true
                val revision = draft.requestId
                scope.launch {
                    saved = editor.save(text.trim())
                    unsaved = !saved
                    saving = false
                    if (saved) draft.discardIfCurrent(revision)
                }
            }
            RiverPilotTextField(
                value = text,
                onValueChange = { draft.editQueuedText(it, message.prompt) },
                placeholder = stringResource(R.string.conversation_edit_queued),
                enabled = draft.ready && !saving,
                maxLines = 6,
                modifier = Modifier.fillMaxWidth().testTag("queued-editor"),
            )
            MessageDraftProblem(draft)
            if (unsaved) {
                Text(
                    stringResource(R.string.conversation_edit_refused),
                    Modifier.testTag("queued-unsaved").semantics { liveRegion = LiveRegionMode.Polite },
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }
            Row {
                TextButton(enabled = !saving, onClick = draft::discard, modifier = Modifier.testTag("cancel-queued")) { Text(stringResource(R.string.common_cancel)) }
                TextButton(
                    enabled = enabled && draft.ready && !saving && text.isNotBlank(),
                    onClick = { save() },
                    modifier = Modifier.testTag("save-queued"),
                ) { Text(stringResource(if (saving) R.string.conversation_saving else R.string.conversation_save)) }
            }
            return@Column
        }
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
            if (draft != null) {
                TextButton(
                    enabled = actionable,
                    modifier = Modifier.testTag("edit-queued-${message.id}"),
                    onClick = { holdRefused = false; draft.openQueuedEdit() },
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
