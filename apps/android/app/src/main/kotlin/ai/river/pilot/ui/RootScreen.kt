package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.AppRoute
import ai.river.pilot.AppTab
import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionNotice
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.DashboardSearch
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.NeedsInbox
import ai.river.pilot.kit.PairingConnectionStatus
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.StopAllReport
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.Attention
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.UsageEvent
import ai.river.pilot.kit.UsageEvent.Screen
import ai.river.pilot.kit.WarpSection
import ai.river.pilot.kit.cleanHostDisplayName
import ai.river.pilot.kit.isUnpairedHost
import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.layer.GraphicsLayer
import androidx.compose.ui.graphics.layer.drawLayer
import androidx.compose.ui.graphics.rememberGraphicsLayer
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.animation.core.tween
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.draw.clip
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import androidx.lifecycle.withStarted
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.filterNotNull

private val rootControlSize = 38.dp
private val rootControlInset = (headerControlSize - rootControlSize) / 2
private val bodyRadius = 28.dp

@Composable
internal fun Modifier.pilotBody() = fillMaxSize()
    .clip(RoundedCornerShape(topStart = bodyRadius, topEnd = bodyRadius))
    .background(RiverPilotPalette.tabBody)

private class ScreenFrame<T : Any>(val tab: AppTab?, val route: T?, val layer: GraphicsLayer) {
    var origin = Offset.Zero
}

/** Animate the last drawing, not a second live chat with its own draft and Back handler. */
@Composable
internal fun <T : Any> Modifier.screenMotion(tab: AppTab?, route: T?, retains: (T) -> Boolean): Modifier {
    return frameMotion(tab, route) { previous ->
        when {
            // pageBrief copies the route but keeps the reader's original page list.
            previous is AppRoute.Brief && route is AppRoute.Brief && previous.pages === route.pages -> Motion.Still
            previous != null && (route == null || !retains(previous)) -> Motion.Pop
            else -> Motion.Push
        }
    }
}

// Keep the outgoing page's drawing outside the per-document state and draft owners.
@Composable
internal fun Modifier.readerPageMotion(index: Int): Modifier = frameMotion(null, index) { previous ->
    if (previous != null && index < previous) Motion.Previous else Motion.Next
}

private enum class Motion { Still, Push, Pop, Previous, Next }

@Composable
private fun <T : Any> Modifier.frameMotion(tab: AppTab?, route: T?, transition: (T?) -> Motion): Modifier {
    val first = rememberGraphicsLayer()
    val second = rememberGraphicsLayer()
    var previous by remember { mutableStateOf<ScreenFrame<T>?>(null) }
    val outgoing = remember(tab, route) { previous }
    val frame = remember(tab, route) {
        ScreenFrame(tab, route, if (outgoing?.layer === first) second else first)
    }
    SideEffect { previous = frame }
    val motion = remember(frame) {
        when {
            outgoing == null -> Motion.Still
            outgoing.tab != tab -> Motion.Push
            else -> transition(outgoing.route)
        }
    }
    val popping = motion == Motion.Pop
    val sliding = motion == Motion.Previous || motion == Motion.Next
    val fromStart = motion == Motion.Previous || (tab != null && outgoing?.tab != null && tab.ordinal < outgoing.tab.ordinal)
    val progress = remember(frame) { Animatable(if (motion == Motion.Still) 1f else 0f) }
    val density = LocalDensity.current
    val layout = LocalLayoutDirection.current
    LaunchedEffect(frame) {
        if (outgoing == null) return@LaunchedEffect
        if (motion != Motion.Still) progress.animateTo(1f, tween(if (sliding) 230 else 270, easing = FastOutSlowInEasing))
        // Release references to the old screen's draw commands, including picture data.
        outgoing.layer.record(density, layout, androidx.compose.ui.unit.IntSize(1, 1)) {}
    }
    val direction = if (fromStart != (layout == LayoutDirection.Rtl)) -1f else 1f
    val travel = with(density) { 56.dp.toPx() } * direction
    return onPlaced { frame.origin = it.positionInRoot() }
        .pointerInput(frame) {
            // A press on the outgoing drawing must not act on the new thread, even if released later.
            awaitEachGesture {
                val down = awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
                if (progress.value >= 1f) return@awaitEachGesture
                down.consume()
                do {
                    val event = awaitPointerEvent(PointerEventPass.Initial)
                    event.changes.forEach { it.consume() }
                } while (event.changes.any { it.pressed })
            }
        }
        .drawWithContent {
            // A page turn moves both bodies; Back uncovers the stationary screen below.
            if (popping) drawContent()
            val fraction = progress.value
            if (outgoing != null && fraction < 1f && outgoing.layer.size.width == size.width.toInt()) {
                val delta = outgoing.origin - frame.origin
                outgoing.layer.translationX = delta.x + when {
                    sliding -> -direction * size.width * fraction
                    popping -> travel * fraction
                    else -> 0f
                }
                outgoing.layer.translationY = delta.y
                outgoing.layer.alpha = if (popping) 1f - fraction else 1f
                drawLayer(outgoing.layer)
            }
            if (!popping) drawContent()
        }
        .graphicsLayer {
            val remaining = if (popping) 0f else 1f - progress.value
            translationX = (if (sliding) direction * size.width else travel) * remaining
            alpha = if (sliding) 1f else 1f - remaining * remaining
        }
        .drawWithContent {
            frame.layer.apply { alpha = 1f; translationX = 0f; translationY = 0f }
            frame.layer.record { this@drawWithContent.drawContent() }
            drawLayer(frame.layer)
        }
}

/** At the visible call site, outside saved page state and the outgoing animation layer. */
@Composable
internal fun ReportScreen(model: AppModel, screen: Screen) {
    val usage = model.usage ?: return
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(usage, screen, lifecycle) {
        lifecycle.withStarted { usage.track(UsageEvent.ViewOpened(screen)) }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun RootScreen(model: AppModel) {
    val picturePicker = rememberPicturePicker()
    if (!model.connects) {
        ReportScreen(model, Screen.Pairing)
        PairingScreen(model)
    } else {
        val sheets = remember { mutableIntStateOf(0) }
        CompositionLocalProvider(LocalSheetCount provides sheets, LocalPicturePicker provides picturePicker) {
            Column(Modifier.fillMaxSize()) {
                // The Add computer wizard has its own progress UI.
                val pairing = !model.showAddComputer && model.pairingState !is AppModel.PairingState.Idle
                val overSheet = pairing && sheets.intValue > 0
                if (pairing && !overSheet) PairingBanner(model)
                PairedShell(model)
                if (overSheet) PairingBanner(model, overSheet = true)
            }
        }
    }
    // A new link must be confirmed above the current destination, never behind it.
    model.offeredLink?.let { link -> OfferedLinkDialog(model, link) }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ColumnScope.PairedShell(model: AppModel) {
    var placement by rememberSaveable { mutableStateOf(Placement.Active) }
    val screens = rememberSaveableStateHolder()
    val search = rememberTabSearch()
    val listWidth = rememberSaveable { mutableFloatStateOf(0f) }
    val currentRoute = model.currentRoute
    val motion = Modifier.screenMotion(null, currentRoute, model::retains)

    var composing by rememberSaveable { mutableStateOf(false) }
    var questions by rememberSaveable { mutableStateOf(false) }
    var selectedRequest by rememberSaveable { mutableStateOf<String?>(null) }
    // Search checks the effective computer and current sources before reusing this index.
    var cachedSearchIndex by remember { mutableStateOf<DashboardSearch?>(null) }

    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(model, lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) { model.dashboard.follow(model.store) }
    }

    fun closeInbox() {
        selectedRequest = null
        questions = false
    }
    // Keep the tab composed, but release covered draft owners so edits flush to disk.
    val utility = model.showSettings || model.showAddComputer
    val visibleRoute = currentRoute.takeUnless { utility }
    val covered = utility || (questions && currentRoute == null) || model.selectedPR != null
    Box(Modifier.weight(1f).fillMaxWidth().then(if (covered) Modifier.clearAndSetSemantics {} else Modifier)) {
        ThreadPanes(
            allowSplit = model.selectedTab == AppTab.Threads && (!questions || visibleRoute == null),
            detailOpen = visibleRoute != null,
            preferredWidth = listWidth,
            list = {
                if (!covered && !composing) ReportScreen(model, when (model.selectedTab) {
                    AppTab.Threads -> Screen.Threads
                    AppTab.Docs -> Screen.Docs
                    AppTab.PullRequests -> Screen.PullRequests
                    AppTab.Search -> Screen.Search
                })
                RootTabsShell(
                    model = model,
                    placement = placement,
                    search = search,
                    modifier = if (currentRoute == null) motion else Modifier,
                    onPlacement = { placement = it },
                    screens = screens,
                    composing = composing && !utility,
                    onComposing = { composing = it },
                    onQuestions = { model.select(model.selectedTab); questions = true },
                    cachedSearchIndex = cachedSearchIndex,
                    onCachedSearchIndex = { cachedSearchIndex = it },
                )
            },
            detail = {
                if (visibleRoute == null) Text(stringResource(R.string.wide_select_thread), color = RiverPilotPalette.muted)
                else {
                    val pageMotion = if (visibleRoute is AppRoute.Brief && visibleRoute.pages.size > 1) {
                        key(visibleRoute.pages) { Modifier.readerPageMotion(visibleRoute.pages.indexOf(visibleRoute.ref)) }
                    } else Modifier
                    // Paging changes the saved body, not the reader controls or their keyboard focus.
                    key((visibleRoute as? AppRoute.Brief)?.pages ?: visibleRoute) {
                        Box(Modifier.fillMaxSize().clipToBounds().then(motion)) {
                            RouteDetail(model, visibleRoute, screens, pageMotion, visible = !covered && !composing) {
                                closeInbox()
                                model.showThreadListAfterMove()
                            }
                        }
                    }
                }
            },
        )
    }
    if (questions && currentRoute == null) {
        if (!utility && model.selectedPR == null) ReportScreen(model, Screen.Needs)
        fun back() {
            if (selectedRequest != null) selectedRequest = null else closeInbox()
        }
        InboxScaffold(selectedRequest != null, ::back, ::closeInbox) {
            screens.SaveableStateProvider("questions") {
                QuestionsScreen(model, selectedRequest) { selectedRequest = it }
            }
        }
    }
    model.selectedPR?.let {
        if (!utility) ReportScreen(model, Screen.PullRequest)
        PullRequestDetail(model, it) { model.selectedPR = null }
    }
    if (model.showSettings) {
        val done = {
            model.closeAddComputer()
            model.showSettings = false
        }
        PilotSheet(
            done, dismissOnBack = false, edgeToEdge = model.showAddComputer,
            containerColor = if (model.showAddComputer) LaunchTheme.ground.first() else RiverPilotPalette.page,
        ) {
            SettingsScreen(model, onDone = done)
        }
    } else if (model.showAddComputer) {
        ReportScreen(model, Screen.Pairing)
        PilotSheet(model::closeAddComputer, dismissOnBack = false, edgeToEdge = true, containerColor = LaunchTheme.ground.first()) {
            BackHandler(onBack = model::closeAddComputer)
            AddComputerScreen(model, onBack = model::closeAddComputer)
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun InboxScaffold(
    selectedRequest: Boolean,
    onBack: () -> Unit,
    onClose: () -> Unit,
    content: @Composable () -> Unit,
) {
    PilotSheet(onClose, dismissOnBack = !selectedRequest, containerColor = RiverPilotPalette.page) {
        BackHandler(enabled = selectedRequest, onBack = onBack)
        InboxHeader(selectedRequest, onBack, onClose)
        Box(Modifier.fillMaxSize().imePadding()) { content() }
    }
}

@Composable
private fun RouteDetail(
    model: AppModel,
    currentRoute: AppRoute,
    screens: androidx.compose.runtime.saveable.SaveableStateHolder,
    modifier: Modifier,
    visible: Boolean,
    onPlacementMove: () -> Unit,
) {
    BackHandler(onBack = model::back)
    val page = when (currentRoute) {
        is AppRoute.Thread -> "thread/${currentRoute.key.host}/${currentRoute.key.thread}"
        is AppRoute.Plan -> "plan/${currentRoute.host}/${currentRoute.id}"
        is AppRoute.Brief -> "brief/${currentRoute.host}/${currentRoute.id}"
    }
    DisposableEffect(currentRoute) {
        onDispose { if (!model.retains(currentRoute)) screens.removeState(page) }
    }
    val save: @Composable (@Composable () -> Unit) -> Unit = { screens.SaveableStateProvider(page, it) }
    when (currentRoute) {
        is AppRoute.Thread -> save {
            ThreadScreen(model, currentRoute.key, onBack = model::back, onSettings = { model.showSettings = true }, onPlacementMove = onPlacementMove, visible = visible)
        }
        is AppRoute.Plan -> save {
            if (visible) ReportScreen(model, Screen.Plan)
            PlanDetailScreen(model = model, hostId = currentRoute.host, planId = currentRoute.id, onBack = model::back)
        }
        is AppRoute.Brief -> {
            if (visible) ReportScreen(model, Screen.Brief)
            BriefDetailScreen(model, currentRoute.host, currentRoute.id, model::back, modifier, saveBody = save)
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun RootTabsShell(
    model: AppModel,
    search: TabSearch,
    placement: Placement,
    modifier: Modifier,
    onPlacement: (Placement) -> Unit,
    screens: androidx.compose.runtime.saveable.SaveableStateHolder,
    composing: Boolean,
    onComposing: (Boolean) -> Unit,
    onQuestions: () -> Unit,
    cachedSearchIndex: DashboardSearch?,
    onCachedSearchIndex: (DashboardSearch?) -> Unit,
) {
    val computers = rememberThreadComputers(model)
    val hosts = computers.hosts
    val tab = model.selectedTab
    val preferred = model.unifiedOrderingHost(hosts)
    val observer = LocalChatRecompositionObserver.current
    val fleet = remember(hosts, model.orderingHost, preferred, computers.liveHosts) {
        observer?.onRootFleetComputed()
        ThreadTriage.fleet(hosts, includeBacklog = true, orderingHost = model.orderingHost, preferredOrderingHost = preferred, liveHosts = computers.liveHosts)
    }
    val waitingCount = remember(fleet) { fleet.count { it.attention == Attention.Waiting } }
    val needs = model.store.needs.collectAsStateWithLifecycle()
    val snoozed = model.snoozes.state.collectAsStateWithLifecycle()
    // A refresh that only changes request details need not invalidate the shell.
    val requests by remember(hosts, needs, snoozed) {
        derivedStateOf {
            NeedsInbox.openCount(hosts, needs.value, snoozed.value, model.snoozeNowMillis())
        }
    }
    val chiefHost = if (ThreadGrouping.isAllHosts(model.orderingHost)) model.preferredComputer(hosts) else model.orderingHost
    val chief = remember(fleet, chiefHost) {
        ThreadTriage.chief(fleet, chiefHost)
    }
    observer?.let { SideEffect { it.onRootTabsShellComposed() } }
    val threads = tab == AppTab.Threads
    val selected = computers.selected
    val owner = selected.takeUnless { computers.unified }
    val page = if (tab == AppTab.Threads) "tab/Threads/$placement/${model.orderingHost}" else "tab/${tab.name}"
    val history = model.store.placementUndo
    val moves by history.moves.collectAsStateWithLifecycle()
    val batch = remember(moves) { moves.filter { it.visible } }
    val showBar = threads && batch.isNotEmpty()
    val showPill = threads && !showBar && model.showRequestPill && requests > 0
    if (threads) PlacementErrors(history)
    var expanded by rememberSaveable { mutableStateOf(false) }
    LaunchedEffect(showBar) { if (!showBar) expanded = false }
    val notices = remember { SnackbarHostState() }
    LaunchedEffect(model) {
        model.stopAllNotice.filterNotNull().collectLatest { message ->
            notices.currentSnackbarData?.dismiss()
            notices.showSnackbar(message)
            model.clearStopAllNotice(message)
        }
    }
    val rootHostId = resolveRootHostId(selected, hosts, model.pairings)
    val hasPicker = computers.entries.size > 1 || (owner != null && owner != rootHostId)
    RootTabsFrame(
        tab = tab,
        modifier = modifier,
        search = search.takeIf { tab == AppTab.Search },
        searchesDocuments = hosts.any { it.snapshot?.capabilities?.documents == true },
        notices = notices,
        pillCount = if (showPill) requests else 0,
        onQuestions = onQuestions,
        controls = {
            Row(Modifier.weight(1f).padding(end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                ConnectionStatus(model, rootHostId, onSettings = { model.showSettings = true }, showHost = true, compact = hasPicker,
                    activity = computers.activity?.let { syncLabel(it) })
                if (hasPicker) {
                    Spacer(Modifier.width(4.dp))
                    Box(Modifier.weight(1f)) {
                        ComputerPickerContent(computers.entries, selected, rootHostId,
                            pairedName = { model.pairingFor(it)?.hostName },
                            onSelect = model::chooseOrderingHost,
                            onSettings = { model.showSettings = true },
                        ) {
                            { id -> effectiveHostConnection(id, computers.connection, computers.hostConnections, computers.pairingStatuses) }
                        }
                    }
                }
            }
            if (threads) {
                val shortcut = chief?.takeIf { placement == Placement.Active }
                if (shortcut != null) {
                    ChiefButton(shortcut.thread.unread, joined = true) { model.selectThread(shortcut.key) }
                }
                Box {
                    SidebarOptions(model, shortcut != null, placement, onPlacement, onQuestions) {
                        history.review()
                        expanded = true
                    }
                }
            }
        },
        banner = { UpdateBanner(model.updates) },
        bar = if (!showBar) null else { clearance ->
            PlacementUndoBar(history, batch, expanded, { expanded = !expanded }, Modifier.padding(bottom = clearance))
        },
        dock = {
            // A host can signal waiting threads without exposing their individual requests.
            FloatingDock(tab, maxOf(waitingCount, requests), model::select, { onComposing(true) }, unreadBriefs = unreadBriefCount(model, hosts, owner))
        },
    ) { bottomClearance ->
        screens.SaveableStateProvider(page) {
            when (tab) {
                AppTab.Threads -> ThreadListScreen(model, placement, bottomClearance, notices) { onPlacement(Placement.Active) }
                AppTab.Docs -> DocsScreen(model, bottomClearance, ownerFilter = owner)
                AppTab.PullRequests -> PullRequestsScreen(model, bottomClearance, owner)
                AppTab.Search -> SearchScreen(model, fleet, bottomClearance, cachedSearchIndex, onCachedSearchIndex, owner, search.activeQuery)
            }
        }
    }
    if (composing) NewMessageSheet(model) { onComposing(false) }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun RootTabsFrame(
    tab: AppTab,
    notices: SnackbarHostState,
    pillCount: Int,
    onQuestions: () -> Unit,
    controls: @Composable RowScope.() -> Unit,
    modifier: Modifier = Modifier,
    search: TabSearch? = null,
    searchesDocuments: Boolean = false,
    banner: @Composable () -> Unit = {},
    bar: (@Composable (Dp) -> Unit)? = null,
    dock: @Composable () -> Unit,
    content: @Composable (Dp) -> Unit,
) {
    val observer = LocalChatRecompositionObserver.current
    val density = LocalDensity.current
    val ime = WindowInsets.ime
    val keyboard by remember(ime, density) { derivedStateOf { ime.getBottom(density) > 0 } }
    val pageColor = RiverPilotPalette.tabHeader
    val showBar = bar != null
    val dockClearance = if (pillCount > 0) floatingDockClearance + RiverPilotMetrics.touchTarget else floatingDockClearance
    Scaffold(modifier = Modifier.clipToBounds().then(modifier), containerColor = RiverPilotPalette.tabBody, contentColor = MaterialTheme.colorScheme.onSurface,
        // Above the floating dock, which the page draws over its own content.
        snackbarHost = { if (!showBar) SnackbarHost(notices, Modifier.padding(bottom = if (keyboard) 0.dp else dockClearance)) },
        topBar = {
            Box(
                Modifier.fillMaxWidth().background(pageColor).windowInsetsPadding(TopAppBarDefaults.windowInsets)
                    .heightIn(min = 64.dp)
                    .padding(horizontal = headerMargin),
                contentAlignment = Alignment.Center,
            ) {
                if (search == null) {
                    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, content = controls)
                } else {
                    SearchHeader(search, searchesDocuments, controls)
                }
            }
        },
    ) { padding ->
        Box(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding()) {
            Box(Modifier.fillMaxWidth().height(bodyRadius).background(pageColor))
            val bottomClearance = if (keyboard) 8.dp else dockClearance
            observer?.let { SideEffect { it.onRootTabsContentComposed() } }
            Column(Modifier.pilotBody()) {
                banner()
                val tabMotion = Modifier.screenMotion<AppRoute>(tab, null) { false }
                key(tab) {
                    Box(Modifier.weight(1f).fillMaxWidth().then(tabMotion).background(RiverPilotPalette.tabBody)) {
                        content(if (showBar) 8.dp else bottomClearance)
                    }
                }
                if (bar != null) {
                    SnackbarHost(notices)
                    bar(bottomClearance)
                }
            }
            if (!keyboard) Column(
                Modifier.align(Alignment.BottomCenter),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (pillCount > 0) RequestPill(pillCount, onQuestions)
                dock()
            }
        }
    }
}

@Composable
internal fun ComputerPickerContent(
    entries: List<HostState>,
    saved: String,
    connectedHost: String?,
    pairedName: (String) -> String?,
    onSelect: (String) -> Unit,
    onSettings: () -> Unit,
    initiallyOpen: Boolean = false,
    connections: @Composable () -> (String) -> ConnectionState,
) {
    val unified = ThreadGrouping.isAllHosts(saved)
    // Keep the name beside the connection dot in sync with it. An unavailable sidebar stays
    // selected in the menu; never silently retarget its list or actions to the connected computer.
    val current = entries.firstOrNull { it.id == connectedHost }
    val missing = !unified && saved != connectedHost
    val all = stringResource(R.string.sidebar_all_computers)
    val fallback = stringResource(R.string.sidebar_mac)
    val label = when {
        current != null -> cleanHostDisplayName(current.name) ?: cleanHostDisplayName(pairedName(current.id)) ?: fallback
        missing -> stringResource(R.string.sidebar_saved)
        else -> all
    }
    if (entries.size <= 1 && !missing) {
        Text(label, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
        return
    }
    var open by remember { mutableStateOf(initiallyOpen) }
    PilotMenu(open, { open = false }, button = {
        TextButton(onClick = { open = true }, modifier = Modifier.testTag("sidebar-host"), contentPadding = PaddingValues(horizontal = 4.dp)) {
            Column(Modifier.weight(1f, fill = false)) {
                Text(label, style = MaterialTheme.typography.titleSmall, color = RiverPilotPalette.ink, maxLines = 1, overflow = TextOverflow.Ellipsis)
                if (missing && current != null) Caption(stringResource(R.string.sidebar_saved))
            }
            Icon(Icons.Filled.KeyboardArrowDown, null, Modifier.size(18.dp), tint = RiverPilotPalette.muted)
        }
    }) {
        PilotMenuItem(ThreadGlyph.Settings, stringResource(R.string.nav_settings), Modifier.testTag("sidebar-host-settings")) {
            open = false
            onSettings()
        }
        PilotMenuDivider()
        ComputerChoices(entries, saved, pairedName, connections(), onSelect) { open = false }
    }
}

@Composable
private fun ComputerChoices(
    entries: List<HostState>,
    saved: String,
    pairedName: (String) -> String?,
    connectionFor: (String) -> ConnectionState,
    onSelect: (String) -> Unit,
    dismiss: () -> Unit,
) {
    val unified = ThreadGrouping.isAllHosts(saved)
    Choice(stringResource(R.string.sidebar_all_computers), unified, Modifier.testTag("sidebar-host-all")) {
        onSelect(ThreadGrouping.ALL_HOSTS)
        dismiss()
    }
    if (!unified && entries.none { it.id == saved }) {
        Choice(stringResource(R.string.sidebar_saved), selected = true, onClick = dismiss)
    }
    for (host in entries) {
        val conn = connectionFor(host.id)
        val dot = when {
            host.online && conn == ConnectionState.Open -> StatusColors.online
            conn == ConnectionState.Connecting -> RiverPilotPalette.subtle
            else -> MaterialTheme.colorScheme.outline
        }
        val label = cleanHostDisplayName(host.name) ?: cleanHostDisplayName(pairedName(host.id)) ?: stringResource(R.string.sidebar_mac)
        Choice(label, host.id == saved, Modifier.testTag("sidebar-host-${host.id}"), dot) {
            onSelect(host.id)
            dismiss()
        }
    }
}

/** Placement, cross-computer inbox and controls for running threads. */
@Composable
private fun SidebarOptions(
    model: AppModel,
    joined: Boolean,
    placement: Placement,
    onPlacement: (Placement) -> Unit,
    onQuestions: () -> Unit,
    onReviewMoves: () -> Unit,
) {
    val computers = rememberThreadComputers(model)
    val pairedStatuses = computers.pairingStatuses
    val stopAllBusy by model.stopAllBusy.collectAsStateWithLifecycle()
    val directHostIds: Set<String>? =
        remember(model.pairings, pairedStatuses) {
            when {
                pairedStatuses.isNotEmpty() -> pairedStatuses.filterValues { it.state == ConnectionState.Open }.keys
                model.pairings.isNotEmpty() -> model.pairings.mapTo(HashSet()) { it.hostId }
                else -> null
            }
        }
    SidebarOptionsContent(
        computers, directHostIds, stopAllBusy, placement, onPlacement, onQuestions,
        model.showRequestPill, model::chooseRequestPill,
        onComputer = model::chooseOrderingHost,
        joined = joined,
        preferredHost = { model.unifiedOrderingHost(computers.hosts) },
        runScope = { stop, targets -> model.runStopOrResumeAll(stop, targets) },
        moveOptions = { close ->
            val history = model.store.placementUndo
            val moves by history.moves.collectAsStateWithLifecycle()
            MoveOptions(moves.map(::MoveSummary), { history.undo(it) }, onReviewMoves, close)
        },
        arrange = { id, sections, close -> ArrangeWarpsSheet(model, id, placement, sections, onClose = close) },
    )
}

@Composable
internal fun SidebarOptionsContent(
    computers: ThreadComputers,
    directHostIds: Set<String>?,
    stopAllBusy: Boolean,
    placement: Placement,
    onPlacement: (Placement) -> Unit,
    onQuestions: () -> Unit,
    showRequestPill: Boolean,
    onRequestPill: (Boolean) -> Unit,
    onComputer: (String) -> Unit,
    preferredHost: () -> String?,
    runScope: (Boolean, List<HostState>) -> Unit,
    moveOptions: @Composable (close: () -> Unit) -> Unit,
    arrange: @Composable (String, List<WarpSection>, () -> Unit) -> Unit,
    initiallyOpen: Boolean = false,
    joined: Boolean,
    initialStopHost: String? = null,
    initialScopeStop: Boolean? = null,
) {
    var open by remember { mutableStateOf(initiallyOpen) }
    var choosingComputer by remember(open) { mutableStateOf(false) }
    var stopHost by rememberSaveable { mutableStateOf(initialStopHost) }
    var scopeDialogStop by rememberSaveable { mutableStateOf(initialScopeStop) }
    val (hosts, computerEntries, saved, pairedNames, connection, hostConnections, pairedStatuses) = computers
    val unified = computers.unified
    var arranging by rememberSaveable(saved, placement) { mutableStateOf<String?>(null) }
    val multiComputer = computerEntries.size > 1
    val onlineHosts = remember(hosts, connection, hostConnections, pairedStatuses) {
        hosts.filter { it.online && effectiveHostConnection(it.id, connection, hostConnections, pairedStatuses) == ConnectionState.Open }.sortedBy { it.id }
    }
    val explicitTarget = when { !unified -> hosts.firstOrNull { it.id == saved }; !multiComputer -> hosts.singleOrNull(); else -> null }
    val reachable = (if (unified && multiComputer) onlineHosts.isNotEmpty() else explicitTarget != null && onlineHosts.any { it.id == explicitTarget.id }) && !stopAllBusy
    PilotMenu(open, { open = false }, width = 336.dp, page = choosingComputer,
        source = if (joined) MenuButton.Joined else MenuButton.Header,
        button = {
            HeaderButton("sidebar-options", if (joined) HeaderSlot.End else HeaderSlot.Single, onClick = { open = true }) {
                Icon(
                    painterResource(R.drawable.ic_more_horiz),
                    contentDescription = stringResource(R.string.sidebar_options),
                    modifier = Modifier.size(24.dp),
                    tint = RiverPilotPalette.ink,
                )
            }
        },
    ) {
        if (choosingComputer) {
            PilotMenuItem(ThreadGlyph.Back, stringResource(R.string.settings_computers)) { choosingComputer = false }
            PilotMenuDivider()
            ComputerChoices(computerEntries, saved, pairedNames::get,
                { effectiveHostConnection(it, connection, hostConnections, pairedStatuses) }, onComputer,
            ) { open = false }
            return@PilotMenu
        }
        if (placement != Placement.Retired) {
            // The unified list can contain warps ordered by different computers. Name the
            // target before opening the editor and never redirect an edit to another host.
            val editors = remember(hosts, saved, placement, pairedNames) {
                ThreadGrouping.byWarp(hosts, saved, placement, preferredHost())
                    .filter { it.warpId != null }.mapTo(mutableSetOf()) { it.hostId }
            }
            for (host in computerEntries) {
                if (host.id !in editors || host.snapshot?.capabilities?.warpEdits != true ||
                    !host.hasCurrentSnapshot || !isHostConnected(host, connection, hostConnections, pairedStatuses)) continue
                val label = if (multiComputer && unified) {
                    val name = cleanHostDisplayName(host.name) ?: cleanHostDisplayName(pairedNames[host.id]) ?: stringResource(R.string.sidebar_mac)
                    stringResource(R.string.sidebar_arrange_on, name)
                } else stringResource(R.string.sidebar_arrange)
                PilotMenuItem(
                    ThreadGlyph.Arrange, label,
                    onClick = { open = false; arranging = host.id },
                    modifier = Modifier.testTag("sidebar-arrange-${host.id}"),
                )
            }
        }
        PilotMenuItem(ThreadGlyph.Inbox, stringResource(R.string.inbox_title), Modifier.testTag("needs-inbox")) {
            open = false
            onQuestions()
        }
        PilotMenuItem(ThreadGlyph.Count, stringResource(R.string.sidebar_show_requests),
            checked = showRequestPill,
            modifier = Modifier.testTag("show-request-pill"),
            onClick = { onRequestPill(!showRequestPill); open = false },
        )
        moveOptions { open = false }
        PilotMenuDivider()
        PilotMenuItem(ThreadGlyph.Stop, stringResource(R.string.sidebar_stop_threads), enabled = reachable, onClick = {
            open = false
            when { explicitTarget != null -> stopHost = explicitTarget.id; onlineHosts.size == 1 -> stopHost = onlineHosts[0].id; onlineHosts.size > 1 -> scopeDialogStop = true }
        }, modifier = Modifier.testTag("stop-all"))
        PilotMenuItem(
            ThreadGlyph.Resume, stringResource(R.string.sidebar_resume_threads),
            enabled = reachable,
            modifier = Modifier.testTag("resume-all"),
            onClick = {
                open = false
                when { explicitTarget != null -> runScope(false, listOf(explicitTarget)); onlineHosts.size == 1 -> runScope(false, onlineHosts); onlineHosts.size > 1 -> scopeDialogStop = false }
            },
        )
        PilotMenuDivider()
        if (multiComputer || (!unified && explicitTarget == null)) {
            val currentName = if (unified) stringResource(R.string.sidebar_all_computers)
                else computerEntries.firstOrNull { it.id == saved }?.name ?: stringResource(R.string.sidebar_saved)
            PilotMenuItem(ThreadGlyph.Computer, stringResource(R.string.settings_computers),
                Modifier.testTag("sidebar-computers"), current = currentName,
            ) { choosingComputer = true }
            PilotMenuDivider()
        }
        for ((option, label) in listOf(Placement.Active to R.string.sidebar_active, Placement.Backlog to R.string.sidebar_backlog, Placement.Retired to R.string.sidebar_retired)) {
            PilotMenuItem(option.menuGlyph, stringResource(label), selected = placement == option) {
                onPlacement(option)
                open = false
            }
        }
    }
    arranging?.let { id ->
        val sections = remember(hosts, id, placement) {
            ThreadTriage.arrangeSections(ThreadGrouping.byWarp(hosts, id, placement))
        }
        if (hosts.firstOrNull { it.id == id }?.snapshot?.capabilities?.warpEdits == true && sections.any { it.warpId != null }) {
            arrange(id, sections) { arranging = null }
        } else LaunchedEffect(id) { arranging = null }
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
internal fun MoveOptions(moves: List<MoveSummary>, undo: (String) -> Unit, onReviewMoves: () -> Unit, close: () -> Unit) {
    moves.firstOrNull { !it.undoing }?.let { latest ->
        PilotMenuItem(
            ThreadGlyph.Undo, "Undo move of “${latest.title}”", maxLines = 2,
            onClick = { close(); undo(latest.token) },
        )
    }
    if (moves.isNotEmpty()) {
        PilotMenuItem(ThreadGlyph.History, "Review thread moves") { close(); onReviewMoves() }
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
    CompactDialog(
        onDismissRequest = onDismiss,
        title = stringResource(if (isStop) R.string.sidebar_stop_confirm else R.string.sidebar_resume_threads),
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
    ) {
        DialogAction(stringResource(R.string.common_cancel), onDismiss)
        DialogAction(
            stringResource(if (isStop) R.string.sidebar_stop else R.string.sidebar_resume),
            onClick = { if (targets.isNotEmpty()) onConfirm(targets) },
            enabled = targets.isNotEmpty(),
            modifier = Modifier.testTag("$prefix-confirm"),
            primary = true,
            destructive = isStop,
        )
    }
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
    CompactDialog(
        onDismissRequest = onDismiss,
        title = stringResource(R.string.sidebar_stop_confirm),
        text = { Text(StopAllReport.confirmation(listOf(host), allHosts, pairedNames, directHostIds)) },
    ) {
        DialogAction(stringResource(R.string.common_cancel), onDismiss)
        DialogAction(stringResource(R.string.sidebar_stop), onConfirm, Modifier.testTag("stop-all-confirm"), primary = true, destructive = true)
    }
}

@Composable
private fun Choice(
    label: String,
    selected: Boolean,
    modifier: Modifier = Modifier,
    statusColor: androidx.compose.ui.graphics.Color? = null,
    onClick: () -> Unit,
) {
    PilotMenuItem(if (statusColor == null) ThreadGlyph.Computer else null, label, modifier,
        selected = selected, dot = statusColor, onClick = onClick)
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
        host.online && host.error == null && (host.syncing || (!host.hubCopy && !host.hasCurrentSnapshot))

/** The settings button; after a sustained outage it says so instead. */
@Composable
fun ConnectionStatus(
    model: AppModel,
    hostId: String?,
    onSettings: () -> Unit,
    showHost: Boolean = false,
    compact: Boolean = false,
    nowMillis: () -> Long = System::currentTimeMillis,
    activity: String? = null,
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
    ConnectionStatusButton(hostName, connected, offline, syncing, showHost, compact, onSettings, activity) { showingOffline = true }
    if (showingOffline) OfflineSheet(model, hostId, onDismiss = { showingOffline = false }, onSettings = {
        showingOffline = false
        onSettings()
    })
}

@Composable
internal fun ConnectionStatusButton(
    hostName: String,
    connected: Boolean,
    offline: Boolean,
    syncing: Boolean,
    showHost: Boolean,
    compact: Boolean,
    onSettings: () -> Unit,
    activity: String? = null,
    onOffline: () -> Unit,
) {
    if (showHost || compact) {
        val state = when {
            offline -> stringResource(R.string.connection_offline)
            activity != null -> activity
            connected -> stringResource(R.string.connection_connected)
            syncing -> stringResource(R.string.connection_syncing)
            else -> stringResource(R.string.connection_connecting)
        }
        val settingsLabel = stringResource(if (offline) R.string.connection_settings else R.string.nav_settings)
        val dot = when {
            offline -> RiverPilotPalette.error
            connected -> RiverPilotPalette.success
            else -> RiverPilotPalette.subtle
        }
        val target = Modifier.testTag("settings").semantics {
            contentDescription = hostName
            stateDescription = state
            onClick(label = settingsLabel, action = null)
        }
        if (!showHost) {
            IconButton(onClick = if (offline) onOffline else onSettings, modifier = target.size(RiverPilotMetrics.touchTarget)) {
                Icon(ThreadGlyph.Computer.image, null, tint = dot)
            }
            return
        }
        Row(
            modifier = target.height(RiverPilotMetrics.touchTarget)
                .clip(CircleShape)
                .clickable(role = Role.Button, onClick = if (offline) onOffline else onSettings),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                Modifier.size(RiverPilotMetrics.touchTarget).padding(headerInset)
                    .background(RiverPilotPalette.headerControl, CircleShape).padding(rootControlInset)
                    .background(RiverPilotPalette.ink, CircleShape),
                contentAlignment = Alignment.Center,
            ) {
                if (activity != null) ComputerSyncRing(Modifier.matchParentSize())
                Icon(painterResource(R.drawable.ic_river_pilot_mark), null, Modifier.size(22.dp), tint = RiverPilotPalette.page)
                Spacer(Modifier.align(Alignment.BottomEnd).offset(x = (-2).dp, y = (-2).dp)
                    .size(13.dp).background(RiverPilotPalette.headerControl, CircleShape).padding(2.dp).background(dot, CircleShape))
            }
            if (!compact) {
                Spacer(Modifier.width(8.dp))
                Text(hostName, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.titleSmall,
                    color = RiverPilotPalette.ink, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Spacer(Modifier.width(6.dp))
                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, Modifier.size(16.dp), tint = RiverPilotPalette.muted)
                Spacer(Modifier.width(4.dp))
            }
        }
    } else if (offline) {
        TextButton(onClick = onOffline, modifier = Modifier.testTag("settings")) {
            Text(stringResource(R.string.connection_host_offline, hostName), maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
    } else {
        IconButton(onClick = onSettings, modifier = Modifier.testTag("settings")) {
            Icon(Icons.Filled.Settings, contentDescription = stringResource(R.string.nav_settings))
        }
    }
}
