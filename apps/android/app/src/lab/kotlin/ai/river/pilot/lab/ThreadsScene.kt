package ai.river.pilot.lab

import ai.river.pilot.AppTab
import ai.river.pilot.R
import ai.river.pilot.ThreadAlertChoice
import ai.river.pilot.kit.Action
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.WarpSection
import ai.river.pilot.lab.fixtures.ThreadSamples
import ai.river.pilot.lab.fixtures.threadPeek
import ai.river.pilot.lab.fixtures.threadPullRequests
import ai.river.pilot.lab.fixtures.threadTime
import ai.river.pilot.ui.ArrangeWarpsForm
import ai.river.pilot.ui.ChiefButton
import ai.river.pilot.ui.ComputerPickerContent
import ai.river.pilot.ui.ConnectionStatusButton
import ai.river.pilot.ui.FloatingDock
import ai.river.pilot.ui.InboxPeekContent
import ai.river.pilot.ui.MoveOptions
import ai.river.pilot.ui.OfflineSheetContent
import ai.river.pilot.ui.PlacementBarContent
import ai.river.pilot.ui.PlacementCountdown
import ai.river.pilot.ui.RenameThreadForm
import ai.river.pilot.ui.RetiredThreadList
import ai.river.pilot.ui.RiverPilotPalette
import ai.river.pilot.ui.RootTabsFrame
import ai.river.pilot.ui.SidebarOptionsContent
import ai.river.pilot.ui.TabSearch
import ai.river.pilot.ui.ThreadListContent
import ai.river.pilot.ui.ThreadNotificationOptions
import ai.river.pilot.ui.ThreadPanes
import ai.river.pilot.ui.ThreadRowActions
import ai.river.pilot.ui.retiredIndex
import ai.river.pilot.ui.retiredMatches
import ai.river.pilot.ui.syncLabel
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

internal fun threadsReady(id: String): String =
    when (id) {
        "threads",
        "sakura-threads",
        "disconnect-grace",
        "offline-threads" -> "thread-chief"
        "host-picker" -> "sidebar-host-all"
        "multi-host" -> "sidebar-host"
        "sidebar" -> "sidebar-arrange-studio"
        "sidebar-limited" -> "needs-inbox"
        "stop-all" -> "stop-all-confirm"
        "stop-all-scope" -> "stop-all-host-studio"
        "thread-menu" -> "row-thread-alerts"
        "thread-peek" -> "peek-transcript"
        "rename-thread" -> "rename-field"
        "move-backlog",
        "retire" -> "placement-bar"
        "placement-review" -> "placement-moves"
        "threads-empty",
        "backlog" -> "threads-empty"
        "threads-offline" -> "threads-retry"
        "retired" -> "restore-sweep"
        "retired-match" -> "restore-tokenizer"
        "retired-none",
        "retired-empty" -> "archive-empty"
        "warp" -> "collapse-training"
        "warp-menu" -> "warp-rename-training"
        "warp-limited" -> "new-in-staff"
        "arrange" -> "warp-name-staff"
        "rename-warp",
        "warp-edit" -> "warp-name-training"
        "offline" -> "offline-title"
        "threads-loading" -> "threads-loading"
        "threads-error" -> "threads-retry"
        else -> error("Unknown thread scene: $id")
    }

@Composable
internal fun ThreadsScene(id: String) {
    ThreadPanes(
        allowSplit = true,
        detailOpen = false,
        preferredWidth = remember { mutableFloatStateOf(0f) },
        features = emptyList(),
        list = { ThreadHome(id) },
        detail = {
            Text(stringResource(R.string.wide_select_thread), color = RiverPilotPalette.muted)
        },
    )
}

@Composable internal fun ThreadsPane() = ThreadHome("threads")

@Composable
private fun LabDock(
    tab: AppTab,
    newScene: String = "new",
    waiting: Int = 4,
    unreadBriefs: Int = 3,
) {
    val open = LocalOpenScene.current
    FloatingDock(
        tab,
        waiting,
        onTab = { next ->
            open(
                when (next) {
                    AppTab.Threads -> "threads"
                    AppTab.Docs -> "docs"
                    AppTab.PullRequests -> "prs"
                    AppTab.Search -> "search-recent"
                }
            )
        },
        onNewMessage = { open(newScene) },
        unreadBriefs = unreadBriefs,
    )
}

@Composable
internal fun LabTab(
    tab: AppTab,
    hosts: List<HostState> = emptyList(),
    owner: String? = null,
    onSelect: (String?) -> Unit = {},
    search: TabSearch? = null,
    offline: Boolean = false,
    unreadBriefs: Int = 3,
    content: @Composable (Dp) -> Unit,
) {
    val open = LocalOpenScene.current
    RootTabsFrame(
        tab,
        remember { SnackbarHostState() },
        search = search,
        searchesDocuments = true,
        pillCount = 0,
        onQuestions = { open("inbox") },
        controls = {
            Row(
                Modifier.weight(1f).padding(end = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                val multiple = hosts.size > 1
                ConnectionStatusButton(
                    hosts.firstOrNull { it.id == owner }?.name
                        ?: if (multiple) stringResource(R.string.sidebar_all_computers)
                        else "Studio Mac",
                    connected = !offline,
                    offline = offline,
                    syncing = false,
                    showHost = true,
                    compact = multiple,
                    onSettings = { open("settings") },
                    onOffline = { open("offline") },
                )
                if (multiple) {
                    Spacer(Modifier.width(4.dp))
                    Box(Modifier.weight(1f)) {
                        ComputerPickerContent(
                            hosts,
                            owner ?: ThreadGrouping.ALL_HOSTS,
                            owner,
                            pairedName = { null },
                            onSelect = {
                                onSelect(it.takeUnless { id -> ThreadGrouping.isAllHosts(id) })
                            },
                            onSettings = { open("settings") },
                            connections = { { ConnectionState.Open } },
                        )
                    }
                }
            }
        },
        dock = { LabDock(tab, unreadBriefs = unreadBriefs) },
        content = content,
    )
}

@Composable
private fun ThreadHome(id: String) {
    val open = LocalOpenScene.current
    val longText = LocalLongText.current
    val samples = remember(id, longText) { ThreadSamples(id, longText) }
    val studio = samples.hosts.first()
    val waiting = if (studio.snapshot?.items.isNullOrEmpty()) 0 else 4
    var showPill by remember { mutableStateOf(true) }
    val batch = samples.moves.takeIf { samples.movesVisible }.orEmpty()
    val newScene =
        when {
            !studio.online -> "offline-new"
            samples.limited -> "new-limited"
            else -> "new"
        }
    RootTabsFrame(
        AppTab.Threads,
        notices = remember { SnackbarHostState() },
        pillCount = if (showPill && batch.isEmpty()) waiting else 0,
        onQuestions = { open("inbox") },
        controls = { ThreadControls(id, samples, showPill) { showPill = it } },
        bar =
            if (batch.isEmpty()) null
            else
                { clearance ->
                    PlacementBarContent(
                        batch,
                        samples.expanded,
                        toggle = { samples.expanded = !samples.expanded },
                        undo = samples::undo,
                        dismiss = {
                            samples.movesVisible = false
                            samples.expanded = false
                        },
                        modifier = Modifier.padding(bottom = clearance),
                    ) {
                        PlacementCountdown { .8f }
                    }
                },
        dock = { LabDock(AppTab.Threads, newScene, waiting) },
    ) { clearance ->
        key(samples.selected, samples.placement) { ThreadPage(id, samples, clearance) }
    }
}

@Composable
private fun RowScope.ThreadControls(
    id: String,
    samples: ThreadSamples,
    showPill: Boolean,
    setPill: (Boolean) -> Unit,
) {
    val open = LocalOpenScene.current
    val computers = samples.computers
    val host = computers.shown.singleOrNull()
    val online = computers.shown.any { it.online }
    val name = host?.name ?: stringResource(R.string.sidebar_all_computers)
    var help by remember { mutableStateOf(id == "offline") }
    val hasPicker =
        computers.entries.size > 1 || (!computers.unified && computers.selected != host?.id)
    Row(Modifier.weight(1f).padding(end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
        ConnectionStatusButton(
            name,
            connected = online && host?.syncing != true && host?.error == null,
            offline = !online && id != "disconnect-grace",
            syncing = host?.syncing == true,
            activity = computers.activity?.let { syncLabel(it) },
            showHost = true,
            compact = hasPicker,
            onSettings = { open(if (online) "settings" else "settings-offline") },
            onOffline = { help = true },
        )
        if (help)
            OfflineSheetContent(
                name,
                host?.lastSeen,
                threadTime.toEpochMilli(),
                host?.snapshot?.capabilities?.commands == true,
                failure = null,
                onRetry = {
                    samples.refresh()
                    help = false
                },
                onDismiss = { help = false },
                onSettings = {
                    help = false
                    open("settings-offline")
                },
            )
        if (hasPicker) {
            Spacer(Modifier.width(4.dp))
            Box(Modifier.weight(1f)) {
                ComputerPickerContent(
                    computers.entries,
                    computers.selected,
                    host?.id,
                    computers.pairedNames::get,
                    onSelect = { samples.selected = it },
                    onSettings = { open("settings") },
                    initiallyOpen = id == "host-picker",
                    connections = { { computers.connection } },
                )
            }
        }
    }
    val chief =
        computers.hosts.first().thread("chief")?.takeIf { samples.placement == Placement.Active }
    if (chief != null) {
        ChiefButton(chief.unread, joined = true) { open("chief") }
    }
    Box {
        SidebarOptionsContent(
            computers,
            computers.pairedNames.keys,
            stopAllBusy = computers.shown.none { it.snapshot != null },
            placement = samples.placement,
            onPlacement = { samples.placement = it },
            onQuestions = { open("inbox") },
            showRequestPill = showPill,
            onRequestPill = setPill,
            onComputer = { samples.selected = it },
            preferredHost = { "studio" },
            runScope = samples::runScope,
            moveOptions = { close ->
                MoveOptions(
                    samples.moves,
                    samples::undo,
                    {
                        samples.movesVisible = true
                        samples.expanded = true
                    },
                    close,
                )
            },
            arrange = { owner, sections, close ->
                WarpForm(samples, owner, sections, onClose = close)
            },
            joined = chief != null,
            initiallyOpen = id == "sidebar" || id == "sidebar-limited",
            initialStopHost = "studio".takeIf { id == "stop-all" },
            initialScopeStop = true.takeIf { id == "stop-all-scope" },
        )
    }
}

@Composable
private fun ThreadPage(id: String, samples: ThreadSamples, clearance: Dp) {
    val open = LocalOpenScene.current
    val computers = samples.computers
    val spike = ThreadKey("studio", "spike")
    var rename by remember { mutableStateOf(spike.takeIf { id == "rename-thread" }) }
    var peek by remember { mutableStateOf(spike.takeIf { id == "thread-peek" }) }
    val choices = remember { mutableStateMapOf<ThreadKey, ThreadAlertChoice>() }
    fun openThread(key: ThreadKey) {
        val owner = samples.hosts.first { it.id == key.host }
        open(
            when {
                !owner.online -> "offline-chat"
                samples.limited -> "chat-limited"
                key.thread == "chief" -> "chief"
                key.thread == "restart" -> "question"
                key.thread == "report" -> "approval-chat"
                owner.thread(key.thread)?.isRunning == true -> "running"
                else -> "chat"
            }
        )
    }
    val rows =
        ThreadRowActions({ null }, ::openThread, { peek = it }, { rename = it }) { key ->
            ThreadNotificationOptions(choices[key] ?: ThreadAlertChoice.Default, false) {
                choices[key] = it
            }
        }
    rename?.let { key ->
        val host = samples.hosts.first { it.id == key.host }
        RenameThreadForm(
            key,
            host.thread(key.thread)?.title,
            host.canRenameThread(key.thread),
            { rename = null },
        ) {
            samples.act(key.host, Action.SetTitle(key.thread, it))
            true
        }
    }
    peek?.let { key ->
        val host = samples.hosts.first { it.id == key.host }
        InboxPeekContent(
            host,
            key,
            remember(host, key) { threadPeek(host, key) },
            onRetry = samples::refresh,
            onClose = { peek = null },
            onOpen = { openThread(key) },
        )
    }
    if (samples.placement == Placement.Retired) {
        var query by remember {
            mutableStateOf(
                when (id) {
                    "retired-match" -> "tokenizer"
                    "retired-empty" -> "cobalt"
                    else -> ""
                }
            )
        }
        val archive = remember(computers.shown) { retiredIndex(computers.shown) }
        RetiredThreadList(
            computers,
            clearance,
            { samples.placement = Placement.Active },
            rows,
            emptySet(),
            query,
            { query = it },
            retiredMatches(archive, query),
            archive.isNotEmpty(),
            emptyMap(),
            restore = { samples.move(it, Placement.Active) },
            onRefresh = samples::refresh,
            now = { threadTime },
        )
        return
    }
    var arranging by remember {
        mutableStateOf("studio".takeIf { id in setOf("arrange", "rename-warp", "warp-edit") })
    }
    var focused by remember {
        mutableStateOf("training".takeIf { id == "rename-warp" || id == "warp-edit" })
    }
    var edits by remember {
        mutableStateOf<Map<String, String>>(
            if (id == "warp-edit") mapOf("training" to "Run review") else emptyMap()
        )
    }
    var important by remember { mutableStateOf(emptySet<ThreadKey>()) }
    ThreadListContent(
        computers,
        samples.placement,
        clearance,
        rows,
        "studio",
        pullRequests =
            remember(samples.hosts) {
                threadPullRequests(samples.hosts.first()).mapValues { listOf(it.value) }
            },
        busy = emptySet(),
        collapsed = samples.collapsed,
        foldIdle = false,
        important = important,
        onToggleImportant = { key ->
            important = if (key in important) important - key else important + key
        },
        onShowActive = { samples.placement = Placement.Active },
        onRefresh = { samples.refresh() },
        onReconnect = { samples.refresh() },
        onToggle = { section ->
            samples.collapsed =
                if (section in samples.collapsed) samples.collapsed - section
                else samples.collapsed + section
        },
        onStart = { _, _ -> open("new-in-warp") },
        onArrange = { host, warp ->
            arranging = host
            focused = warp
        },
        onAction = samples::act,
        onSetPlacement = { row, target, _ -> samples.move(row.key, target) },
        initialRowMenu = spike.takeIf { id == "thread-menu" },
        initialWarpMenu = "training".takeIf { id == "warp-menu" },
    )
    arranging?.let { host ->
        val sections =
            ThreadTriage.arrangeSections(
                ThreadTriage.sections(samples.hosts, host, samples.placement)
            )
        WarpForm(samples, host, sections, focused, edits) {
            arranging = null
            edits = emptyMap()
        }
    }
}

@Composable
private fun WarpForm(
    samples: ThreadSamples,
    host: String,
    sections: List<WarpSection>,
    focused: String? = null,
    edits: Map<String, String> = emptyMap(),
    onClose: () -> Unit,
) {
    ArrangeWarpsForm(
        samples.placement,
        sections,
        online = true,
        act = { samples.arrange(host, it) },
        refresh = samples::refresh,
        onClose = onClose,
        renameWarpId = focused,
        initialNames = edits,
    )
}
