package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.Action
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.WarpSection
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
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
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.compose.ui.zIndex
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.launch

@Composable
internal fun ArrangeWarpsSheet(
    model: AppModel,
    hostId: String,
    placement: Placement,
    sections: List<WarpSection>,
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
        act = { model.store.act(hostId, it) },
        refresh = { model.store.resync(hostId) },
        onClose = onClose,
        snapshotGeneration = host?.syncGeneration ?: 0,
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ArrangeWarpsForm(
    placement: Placement,
    sections: List<WarpSection>,
    online: Boolean,
    act: suspend (Action) -> Boolean,
    refresh: () -> Unit,
    onClose: () -> Unit,
    snapshotGeneration: Int = 0,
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
    var names by rememberSaveable { mutableStateOf<Map<String, String>>(emptyMap()) }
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
    fun move(id: String, target: Int) {
        if (busy || !online) return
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

    ModalBottomSheet(
        onDismissRequest = { if (!busy) onClose() },
        sheetState =
            rememberBottomSheetState(
                SheetValue.Hidden,
                setOf(SheetValue.Hidden, SheetValue.Expanded),
            ),
        sheetGesturesEnabled = !busy,
        properties =
            ModalBottomSheetProperties(
                shouldDismissOnBackPress = !busy,
                shouldDismissOnClickOutside = !busy,
            ),
    ) {
        Column(Modifier.fillMaxWidth().imePadding().padding(horizontal = 16.dp)) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                Text(
                    stringResource(
                        if (placement == Placement.Backlog) R.string.arrange_backlog
                        else R.string.arrange_active
                    ),
                    Modifier.weight(1f).semantics { heading() },
                    style = MaterialTheme.typography.titleLarge,
                )
                TextButton(
                    onClick = ::done,
                    enabled = !busy && !blank && (online || changed.isEmpty()),
                ) {
                    Text(
                        stringResource(
                            if (busy) R.string.arrange_saving else R.string.settings_done
                        )
                    )
                }
            }
            val list = rememberLazyListState()
            LazyColumn(
                Modifier.fillMaxWidth().weight(1f, fill = false),
                state = list,
                contentPadding = PaddingValues(vertical = 6.dp),
            ) {
                itemsIndexed(warps, key = { _, warp -> requireNotNull(warp.warpId) }) { index, warp
                    ->
                    val id = requireNotNull(warp.warpId)
                    WarpEditor(
                        warp,
                        names[id] ?: title(id),
                        update = { value ->
                            names = names + (id to value)
                            failed = false
                        },
                        index = index,
                        count = warps.size,
                        list = list,
                        editable = !busy,
                        movable = online && !busy && warps.size > 1,
                        done = ::done,
                        move = { target -> move(id, target) },
                    )
                }
                item {
                    val note =
                        when {
                            failed -> R.string.arrange_refused
                            blank -> R.string.arrange_blank
                            !online -> R.string.arrange_offline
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
        }
    }
}

@Composable
private fun WarpEditor(
    warp: WarpSection,
    name: String,
    update: (String) -> Unit,
    index: Int,
    count: Int,
    list: LazyListState,
    editable: Boolean,
    movable: Boolean,
    done: () -> Unit,
    move: (Int) -> Unit,
) {
    var menu by remember { mutableStateOf(false) }
    var offset by remember(index, movable) { mutableFloatStateOf(0f) }
    var focused by remember { mutableStateOf(false) }
    val drop by rememberUpdatedState(move)
    val colors = MaterialTheme.colorScheme
    val description = stringResource(R.string.arrange_move, warp.title)
    val up = stringResource(R.string.arrange_up)
    val down = stringResource(R.string.arrange_down)
    val fieldLabel = stringResource(R.string.arrange_name)
    val top = if (index == 0) 16.dp else 0.dp
    val bottom = if (index == count - 1) 16.dp else 0.dp
    Row(
        Modifier.fillMaxWidth()
            .zIndex(if (offset != 0f) 1f else 0f)
            .graphicsLayer { translationY = offset }
            .background(colors.surfaceContainer, RoundedCornerShape(top, top, bottom, bottom))
            .padding(start = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Spacer(Modifier.size(10.dp).background(StatusColors.warp(warp.color ?: 0), CircleShape))
        BasicTextField(
            value = name,
            onValueChange = update,
            modifier =
                Modifier.weight(1f)
                    .onFocusChanged { focused = it.isFocused }
                    .testTag("warp-name-${warp.warpId}")
                    .semantics { contentDescription = fieldLabel },
            readOnly = !editable,
            singleLine = focused,
            textStyle = MaterialTheme.typography.bodyLarge.copy(color = colors.onSurface),
            cursorBrush = SolidColor(colors.onSurface),
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { done() }),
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
        Box {
            val drag =
                if (!movable) Modifier
                else
                    Modifier.pointerInput(list, index, count) {
                        // Wrapped labels make row heights unequal. Drop on the row under the grip.
                        var centers = emptyList<Pair<Int, Float>>()
                        var origin = 0f
                        detectVerticalDragGestures(
                            onDragStart = {
                                centers =
                                    list.layoutInfo.visibleItemsInfo
                                        .filter { it.index < count }
                                        .map { it.index to (it.offset + it.size / 2f) }
                                origin = centers.firstOrNull { it.first == index }?.second ?: 0f
                            },
                            onDragCancel = { offset = 0f },
                            onDragEnd = {
                                if (centers.isEmpty()) {
                                    offset = 0f
                                    return@detectVerticalDragGestures
                                }
                                val point = origin + offset
                                val target =
                                    list.layoutInfo.visibleItemsInfo
                                        .firstOrNull {
                                            it.index < count &&
                                                point >= it.offset &&
                                                point < it.offset + it.size
                                        }
                                        ?.index ?: index
                                offset = 0f
                                if (target != index) drop(target)
                            },
                        ) { change, delta ->
                            if (centers.isEmpty()) return@detectVerticalDragGestures
                            change.consume()
                            offset =
                                (offset + delta).coerceIn(
                                    centers.first().second - origin,
                                    centers.last().second - origin,
                                )
                        }
                    }
            IconButton(
                onClick = { menu = true },
                enabled = movable,
                modifier =
                    Modifier.size(48.dp).then(drag).semantics {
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
            DropdownMenu(expanded = menu && movable, onDismissRequest = { menu = false }) {
                if (index > 0)
                    DropdownMenuItem(
                        text = { Text(up) },
                        onClick = {
                            menu = false
                            move(index - 1)
                        },
                    )
                if (index + 1 < count)
                    DropdownMenuItem(
                        text = { Text(down) },
                        onClick = {
                            menu = false
                            move(index + 1)
                        },
                    )
            }
        }
    }
}
