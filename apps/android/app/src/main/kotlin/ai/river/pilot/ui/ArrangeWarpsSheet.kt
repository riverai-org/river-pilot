package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.Action
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.WarpSection
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.compose.ui.zIndex
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlin.math.abs
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

@Composable
internal fun ArrangeWarpsSheet(
    model: AppModel,
    hostId: String,
    placement: Placement,
    sections: List<WarpSection>,
    renameWarpId: String? = null,
    onClose: () -> Unit,
) {
    val hosts by model.store.hosts.collectAsStateWithLifecycle()
    val connection by model.store.connection.collectAsStateWithLifecycle()
    val host = hosts.firstOrNull { it.id == hostId }
    val online = connection == ConnectionState.Open && host?.hasCurrentSnapshot == true
    ArrangeWarpsForm(
        placement,
        sections,
        online,
        act = { action ->
            // A linked sidebar can borrow a warp's title. Recheck ownership between batch saves.
            if (
                action is Action.UpdateWarp &&
                    model.store.host(hostId)?.warps?.any { it.id == action.warp } != true
            )
                false
            else model.store.act(hostId, action)
        },
        refresh = { model.store.resync(hostId) },
        onClose = onClose,
        snapshotGeneration = host?.syncGeneration ?: 0,
        canReorder = host?.canMoveWarps == true,
        renameWarpId = renameWarpId,
        ownedWarpIds = remember(host?.warps) { host?.warps.orEmpty().mapTo(hashSetOf()) { it.id } },
    )
}

@Composable
internal fun ArrangeWarpsForm(
    placement: Placement,
    sections: List<WarpSection>,
    online: Boolean,
    act: suspend (Action) -> Boolean,
    refresh: () -> Unit,
    onClose: () -> Unit,
    snapshotGeneration: Int = 0,
    canReorder: Boolean = true,
    renameWarpId: String? = null,
    ownedWarpIds: Set<String> = sections.mapNotNullTo(hashSetOf()) { it.warpId },
    initialNames: Map<String, String> = emptyMap(),
) {
    val sourceWarps = remember(sections) { sections.filter { it.warpId != null } }
    val sourceOrder = remember(sourceWarps) { sourceWarps.map { requireNotNull(it.warpId) } }
    var optimisticOrder by
        remember(sourceOrder, snapshotGeneration) { mutableStateOf<List<String>?>(null) }
    val displayedSections =
        remember(sections, optimisticOrder) {
            val order = optimisticOrder ?: return@remember sections
            val byId = sourceWarps.associateBy { requireNotNull(it.warpId) }
            val ordered = order.mapNotNull(byId::get)
            if (ordered.size != sourceWarps.size) return@remember sections
            var warpIndex = 0
            sections.map { section ->
                if (section.warpId != null) ordered[warpIndex++] else section
            }
        }
    val warps = remember(displayedSections) { displayedSections.filter { it.warpId != null } }
    val scope = rememberCoroutineScope()
    var names by rememberSaveable { mutableStateOf(initialNames) }
    // An acknowledgement can precede a snapshot. Overlay it only on the old title.
    var confirmed by
        rememberSaveable(snapshotGeneration) {
            mutableStateOf<Map<String, Pair<String, String>>>(emptyMap())
        }
    val titles = warps.associate { requireNotNull(it.warpId) to it.title }
    fun title(id: String): String =
        confirmed[id]?.takeIf { it.first == titles[id] }?.second ?: titles.getValue(id)
    LaunchedEffect(titles, confirmed) {
        confirmed = confirmed.filter { (id, change) -> titles[id] == change.first }
    }
    var busy by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    val changed =
        warps.mapNotNull { warp ->
            val id = requireNotNull(warp.warpId)
            if (id !in ownedWarpIds) return@mapNotNull null
            names[id]?.trim()?.takeIf { it != title(id) }?.let { id to it }
        }
    val blank = changed.any { it.second.isBlank() }

    fun submit(task: suspend () -> Boolean) {
        if (busy || !online) return
        busy = true
        failed = false
        scope.launch {
            try {
                failed = !task()
            } finally {
                busy = false
            }
        }
    }
    val movable = canReorder && online && !busy && warps.size > 1
    fun move(id: String, target: Int) {
        if (busy || !online || !canReorder) return
        val currentIds = warps.map { requireNotNull(it.warpId) }
        val from = currentIds.indexOf(id)
        if (from < 0 || from == target || target !in currentIds.indices) return
        val nextIds = currentIds.toMutableList().apply { add(target, removeAt(from)) }
        val previousOrder = optimisticOrder
        val before = ThreadTriage.moveBefore(displayedSections, id, target)
        optimisticOrder = nextIds
        submit {
            val ok = act(Action.MoveWarp(id, placement, before))
            if (ok) {
                refresh()
            } else {
                optimisticOrder = previousOrder
            }
            ok
        }
    }
    fun saveSingle(id: String) {
        if (busy || !online || id !in ownedWarpIds) return
        val typed = names[id]?.trim() ?: return
        if (typed.isBlank() || typed == title(id)) return
        submit {
            val ok = act(Action.UpdateWarp(id, typed))
            if (ok) {
                confirmed = confirmed + (id to (titles.getValue(id) to typed))
                names = names - id
                refresh()
            }
            ok
        }
    }
    fun done() {
        if (busy || blank) return
        if (changed.isEmpty()) return onClose()
        submit {
            // Refresh after the batch: starting a resync between two names makes the computer
            // unready for the next action.
            var accepted = false
            try {
                for ((id, name) in changed) {
                    if (!act(Action.UpdateWarp(id, name))) return@submit false
                    accepted = true
                    confirmed = confirmed + (id to (titles.getValue(id) to name))
                    names = names - id
                }
                onClose()
                true
            } finally {
                if (accepted) refresh()
            }
        }
    }

    PilotSheet(
        onDismiss = onClose,
        expandable = renameWarpId == null,
        locked = busy,
        fillViewport = true,
    ) {
        SheetHeader(
            stringResource(
                if (placement == Placement.Backlog) R.string.arrange_backlog
                else R.string.arrange_active
            ),
            onNavigate = onClose,
            enabled = !busy,
            navigationModifier = Modifier.testTag("arrange-close"),
        )
        Column(
            Modifier.fillMaxWidth().imePadding().padding(horizontal = RiverPilotMetrics.pageMargin)
        ) {
            val list =
                rememberLazyListState(
                    initialFirstVisibleItemIndex =
                        warps.indexOfFirst { it.warpId == renameWarpId }.coerceAtLeast(0)
                )
            var focusTarget by rememberSaveable(renameWarpId) { mutableStateOf(renameWarpId) }
            val handleCoords = remember { HashMap<String, LayoutCoordinates>() }
            var listCoords by remember { mutableStateOf<LayoutCoordinates?>(null) }
            var draggingId by remember { mutableStateOf<String?>(null) }
            var dragPointerY by remember { mutableFloatStateOf(0f) }
            val currentWarps by rememberUpdatedState(warps)
            val currentMovable by rememberUpdatedState(movable)
            val currentMove by rememberUpdatedState(::move)
            // Continuously auto-scroll while the pointer stays in the edge zone, and cancel
            // automatically as soon as draggingId clears on release or cancellation.
            LaunchedEffect(draggingId) {
                if (draggingId == null) return@LaunchedEffect
                while (isActive) {
                    val layout = list.layoutInfo
                    val viewportStart = layout.viewportStartOffset.toFloat()
                    val viewportEnd = layout.viewportEndOffset.toFloat()
                    // Leave a stable drop area in the middle, even at medium height.
                    val edge = minOf(72f, (viewportEnd - viewportStart) / 4f)
                    val step =
                        when {
                            dragPointerY < viewportStart + edge && list.canScrollBackward -> -18f
                            dragPointerY > viewportEnd - edge && list.canScrollForward -> 18f
                            else -> 0f
                        }
                    if (step != 0f) list.scrollBy(step)
                    delay(16L)
                }
            }
            // Keep active-drag state at list scope in viewport coordinates
            // (PointerEventPass.Initial) so handle drags win over LazyColumn's own vertical
            // scroll, taps still reach the handle menu button, and edge auto-scroll never
            // invalidates translation or drop-target hit-testing.
            val listDrag =
                Modifier.onGloballyPositioned { listCoords = it }
                    .pointerInput(list) {
                        awaitEachGesture {
                            val down =
                                awaitFirstDown(
                                    requireUnconsumed = false,
                                    pass = PointerEventPass.Initial,
                                )
                            if (!currentMovable) return@awaitEachGesture
                            val container =
                                listCoords?.takeIf { it.isAttached } ?: return@awaitEachGesture
                            val hitId =
                                handleCoords.entries
                                    .firstOrNull { (_, coords) ->
                                        coords.isAttached &&
                                            container
                                                .localBoundingBoxOf(coords, clipBounds = false)
                                                .contains(down.position)
                                    }
                                    ?.key ?: return@awaitEachGesture
                            val startIndex =
                                currentWarps.indexOfFirst { it.warpId == hitId }.takeIf { it >= 0 }
                                    ?: return@awaitEachGesture
                            val slop = viewConfiguration.touchSlop
                            var started = false
                            var finished = false
                            try {
                                while (true) {
                                    val event = awaitPointerEvent(PointerEventPass.Initial)
                                    val change =
                                        event.changes.firstOrNull { it.id == down.id }
                                            ?: event.changes.firstOrNull()
                                            ?: break
                                    if (!change.pressed) {
                                        if (started) {
                                            change.consume()
                                            finished = true
                                        }
                                        break
                                    }
                                    val dy = change.position.y - down.position.y
                                    if (!started) {
                                        if (abs(dy) <= slop) continue
                                        started = true
                                        draggingId = hitId
                                    }
                                    change.consume()
                                    val layout = list.layoutInfo
                                    val viewportStart = layout.viewportStartOffset.toFloat()
                                    val viewportEnd = layout.viewportEndOffset.toFloat()
                                    dragPointerY =
                                        change.position.y.coerceIn(viewportStart, viewportEnd)
                                }
                            } finally {
                                val count = currentWarps.size
                                val pointerY = dragPointerY
                                draggingId = null
                                if (started && finished) {
                                    val visible =
                                        list.layoutInfo.visibleItemsInfo.filter { it.index < count }
                                    val target =
                                        visible
                                            .firstOrNull {
                                                pointerY >= it.offset &&
                                                    pointerY < it.offset + it.size
                                            }
                                            ?.index
                                            ?: visible
                                                .minByOrNull {
                                                    abs(pointerY - (it.offset + it.size / 2f))
                                                }
                                                ?.index
                                            ?: startIndex
                                    if (target != startIndex) currentMove(hitId, target)
                                }
                            }
                        }
                    }
            LazyColumn(
                Modifier.fillMaxWidth()
                    .weight(1f, fill = false)
                    .then(listDrag)
                    .testTag("arrange-list"),
                state = list,
                contentPadding = PaddingValues(vertical = 6.dp),
            ) {
                itemsIndexed(warps, key = { _, warp -> requireNotNull(warp.warpId) }) { index, warp
                    ->
                    val id = requireNotNull(warp.warpId)
                    val isDragging = draggingId == id
                    DisposableEffect(id) { onDispose { handleCoords.remove(id) } }
                    val requester = remember { FocusRequester() }
                    val owned = id in ownedWarpIds
                    if (owned && focusTarget == id) {
                        LaunchedEffect(id) {
                            requester.requestFocus()
                            focusTarget = null
                        }
                    }
                    WarpEditor(
                        warp,
                        requester,
                        if (owned) names[id] ?: title(id) else warp.title,
                        update = { value ->
                            names = names + (id to value)
                            failed = false
                        },
                        index = index,
                        count = warps.size,
                        dragOffset = {
                            if (draggingId != id) 0f
                            else {
                                val itemInfo =
                                    list.layoutInfo.visibleItemsInfo.firstOrNull { it.key == id }
                                if (itemInfo != null)
                                    dragPointerY - (itemInfo.offset + itemInfo.size / 2f)
                                else 0f
                            }
                        },
                        isDragging = isDragging,
                        onHandlePositioned = { coords -> handleCoords[id] = coords },
                        owned = owned,
                        editable = !busy,
                        movable = movable,
                        canReorder = canReorder,
                        onSaveName = { saveSingle(id) },
                        move = { target -> move(id, target) },
                    )
                }
                item {
                    val note =
                        when {
                            failed -> R.string.arrange_refused
                            blank -> R.string.arrange_blank
                            !online -> R.string.arrange_offline
                            !canReorder -> R.string.arrange_rename_only
                            else -> R.string.arrange_help
                        }
                    Text(
                        stringResource(note),
                        Modifier.padding(horizontal = 10.dp, vertical = 12.dp).semantics {
                            liveRegion = LiveRegionMode.Polite
                        },
                        color =
                            if (failed || blank) MaterialTheme.colorScheme.error
                            else MaterialTheme.colorScheme.onSurfaceVariant,
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
            }
            Button(
                onClick = ::done,
                enabled = !busy && !blank && (online || changed.isEmpty()),
                modifier =
                    Modifier.padding(vertical = 8.dp)
                        .fillMaxWidth()
                        .heightIn(min = RiverPilotMetrics.touchTarget),
            ) {
                Text(stringResource(if (busy) R.string.arrange_saving else R.string.settings_done))
            }
        }
    }
}

@Composable
private fun WarpEditor(
    warp: WarpSection,
    requester: FocusRequester,
    name: String,
    update: (String) -> Unit,
    index: Int,
    count: Int,
    dragOffset: () -> Float,
    isDragging: Boolean,
    onHandlePositioned: (LayoutCoordinates) -> Unit,
    owned: Boolean,
    editable: Boolean,
    movable: Boolean,
    canReorder: Boolean,
    onSaveName: () -> Unit,
    move: (Int) -> Unit,
) {
    var menu by remember { mutableStateOf(false) }
    var focused by remember { mutableStateOf(false) }
    val saveName by rememberUpdatedState(onSaveName)
    val colors = MaterialTheme.colorScheme
    val description = stringResource(R.string.arrange_move, warp.title)
    val up = stringResource(R.string.arrange_up)
    val down = stringResource(R.string.arrange_down)
    val fieldLabel = stringResource(R.string.arrange_name)
    val top = if (index == 0) 16.dp else 0.dp
    val bottom = if (index == count - 1) 16.dp else 0.dp
    Column(
        Modifier.fillMaxWidth()
            .zIndex(if (isDragging) 1f else 0f)
            .graphicsLayer { translationY = dragOffset() }
            .background(RiverPilotPalette.card, RoundedCornerShape(top, top, bottom, bottom))
    ) {
        if (index > 0) SettingsDivider()
        Row(
            Modifier.fillMaxWidth().padding(start = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Spacer(Modifier.size(10.dp).background(StatusColors.warp(warp.color ?: 0), CircleShape))
            BasicTextField(
                value = name,
                onValueChange = update,
                modifier =
                    Modifier.weight(1f)
                        .focusRequester(requester)
                        .onFocusChanged { state ->
                            if (focused && !state.isFocused) saveName()
                            focused = state.isFocused
                        }
                        .testTag("warp-name-${warp.warpId}")
                        .semantics { contentDescription = fieldLabel },
                enabled = owned,
                readOnly = !editable,
                singleLine = focused,
                textStyle = MaterialTheme.typography.bodyLarge.copy(color = colors.onSurface),
                cursorBrush = SolidColor(colors.onSurface),
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                keyboardActions = KeyboardActions(onDone = { saveName() }),
                decorationBox = { input ->
                    Box(
                        Modifier.fillMaxWidth().heightIn(min = 48.dp),
                        contentAlignment = Alignment.CenterStart,
                    ) {
                        if (name.isEmpty()) Text(fieldLabel, color = colors.onSurfaceVariant)
                        input()
                    }
                },
            )
            if (!canReorder) return@Row
            PilotMenu(menu && movable, { menu = false }, source = MenuButton.Icon, button = {
                IconButton(
                    onClick = { menu = true },
                    enabled = movable,
                    modifier =
                        Modifier.size(48.dp).onGloballyPositioned(onHandlePositioned).semantics {
                            customActions = buildList {
                                if (movable && index > 0)
                                    add(
                                        CustomAccessibilityAction(up) {
                                            move(index - 1)
                                            true
                                        }
                                    )
                                if (movable && index + 1 < count)
                                    add(
                                        CustomAccessibilityAction(down) {
                                            move(index + 1)
                                            true
                                        }
                                    )
                            }
                        },
                ) {
                    Icon(Icons.Default.Menu, description, tint = colors.onSurfaceVariant)
                }
            }) {
                if (index > 0)
                    PilotMenuItem(
                        ThreadGlyph.Up,
                        up,
                        onClick = {
                            menu = false
                            move(index - 1)
                        },
                    )
                if (index + 1 < count)
                    PilotMenuItem(
                        ThreadGlyph.Down,
                        down,
                        onClick = {
                            menu = false
                            move(index + 1)
                        },
                    )
            }
        }
    }
}
