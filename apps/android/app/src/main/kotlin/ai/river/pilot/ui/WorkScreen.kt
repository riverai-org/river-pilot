package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.Action
import ai.river.pilot.kit.BodyPart
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.PartText
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStore
import ai.river.pilot.kit.ToolKind
import ai.river.pilot.kit.TranscriptEntry
import ai.river.pilot.kit.TurnReading
import ai.river.pilot.kit.fields
import ai.river.pilot.kit.owner
import ai.river.pilot.kit.threadTitle
import ai.river.pilot.kit.title
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.automirrored.filled.List
import androidx.compose.material.icons.filled.Build
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

@Composable
internal fun WorkLine(
    id: String,
    activity: TurnReading.WorkActivity,
    running: Boolean,
    open: () -> Unit,
) {
    // Scope the 1s elapsed timer here so running work does not recompose the surrounding
    // conversation.
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val now by
        produceState(System.currentTimeMillis(), running, lifecycle) {
            if (!running) return@produceState
            lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
                while (true) {
                    value = System.currentTimeMillis()
                    delay(1_000)
                }
            }
        }
    val shape = RoundedCornerShape(16.dp)
    val muted = RiverPilotPalette.muted
    Row(
        Modifier.fillMaxWidth()
            .then(
                if (running) Modifier.clip(shape).border(1.dp, RiverPilotPalette.border, shape)
                else Modifier
            )
            .clickable(role = Role.Button, onClick = open)
            .heightIn(min = RiverPilotMetrics.touchTarget)
            .testTag(id)
            .padding(
                horizontal = if (running) 13.dp else 0.dp,
                vertical = if (running) 11.dp else 6.dp,
            ),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (running) {
            CircularProgressIndicator(Modifier.size(14.dp), strokeWidth = 2.dp)
        } else Icon(Icons.Filled.Check, null, Modifier.size(14.dp), tint = muted)
        Column(
            Modifier.weight(1f, fill = false),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            if (running)
                Text(
                    activity.current,
                    style = MaterialTheme.typography.titleSmall,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            Text(
                activity.label(running, now),
                Modifier.testTag("work-summary-$id"),
                style = MaterialTheme.typography.bodySmall,
                color = muted,
            )
        }
        Icon(
            Icons.AutoMirrored.Filled.KeyboardArrowRight,
            stringResource(R.string.conversation_open_work),
            Modifier.size(14.dp),
            tint = muted,
        )
    }
}

/** What the work details show for one run of work a `turns` row summed up. */
private sealed interface RunDetails {
    data object Loading : RunDetails

    data class Loaded(val items: List<Item>) : RunDetails

    data object Failed : RunDetails
}

private sealed interface WorkRow {
    val id: String

    data class Step(val item: Item) : WorkRow {
        override val id: String
            get() = item.id
    }

    data class Loading(val run: Item) : WorkRow {
        override val id: String
            get() = "loading-${run.id}"
    }

    data class Failed(val run: Item) : WorkRow {
        override val id: String
            get() = "failed-${run.id}"
    }
}

/**
 * The tool calls and reasoning one "Working" row stands for. A run the host summed up is read here,
 * as headers: each call with its arguments, and its output only when the reader asks.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun WorkSheet(
    model: AppModel,
    key: ThreadKey,
    work: TranscriptEntry.Work,
    onDismiss: () -> Unit,
) {
    val store = model.store
    val transcript by
        remember(store, key) { store.observeTranscript(key) }
            .collectAsStateWithLifecycle(store.transcript(key))
    val hosts by store.hosts.collectAsStateWithLifecycle()
    // The group grows and regroups while the agent works: follow it by the items it started with.
    val current =
        transcript.entries.firstOrNull { it.id == work.id } as? TranscriptEntry.Work
            ?: transcript.entries.filterIsInstance<TranscriptEntry.Work>().firstOrNull { entry ->
                work.itemIds.any(entry::contains)
            }
    val ids = (current ?: work).itemIds.toSet()
    val members = transcript.items.filter { it.id in ids }
    val snapshot = hosts.firstOrNull { it.id == key.host }?.snapshot
    val inFlight =
        remember(snapshot?.items, key) {
            snapshot
                ?.items
                .orEmpty()
                .filter { it.threadId == key.thread && it.isToolInFlight }
                .mapTo(HashSet()) { it.id }
        }
    val details = remember(key) { mutableStateMapOf<String, RunDetails>() }
    var attempt by remember(key) { mutableIntStateOf(0) }
    for (run in members) {
        val through = run.work?.through ?: continue
        // A run that grew is another range, and is read again.
        val tag = "${run.id}/$through"
        key(tag) {
            LaunchedEffect(tag, attempt) {
                if (details[tag] is RunDetails.Loaded) return@LaunchedEffect
                details[tag] = RunDetails.Loading
                details[tag] =
                    try {
                        RunDetails.Loaded(store.workItems(key, run))
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (failure: Exception) {
                        store.error.value = failure.message
                        RunDetails.Failed
                    }
            }
        }
    }
    // An item the transcript holds whole, as a live event delivered it, is shown once and from
    // there.
    val held = members.filter { it.work == null }.mapTo(HashSet()) { it.id }
    val rows =
        buildList {
                for (member in members) {
                    val through = member.work?.through
                    if (through == null) {
                        add(WorkRow.Step(member))
                        continue
                    }
                    when (val read = details["${member.id}/$through"]) {
                        is RunDetails.Loaded ->
                            read.items.filter { it.id !in held }.forEach { add(WorkRow.Step(it)) }
                        RunDetails.Failed -> add(WorkRow.Failed(member))
                        RunDetails.Loading,
                        null -> add(WorkRow.Loading(member))
                    }
                }
            }
            .distinctBy { it.id }

    val running =
        (current ?: work).running && store.host(key.host)?.thread(key.thread)?.isRunning == true
    val duration = remember(members) { TurnReading.WorkActivity(members).duration }
    val title =
        when {
            running -> stringResource(R.string.work_title)
            duration == null -> stringResource(R.string.work_done)
            else -> stringResource(R.string.work_done_in, duration)
        }
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState =
            rememberBottomSheetState(
                SheetValue.Hidden,
                setOf(SheetValue.Hidden, SheetValue.PartiallyExpanded, SheetValue.Expanded),
            ),
        containerColor = RiverPilotPalette.card,
    ) {
        Box(
            Modifier.fillMaxWidth()
                .heightIn(min = RiverPilotMetrics.touchTarget)
                .padding(horizontal = 8.dp)
        ) {
            Text(
                title,
                Modifier.align(Alignment.Center)
                    .padding(horizontal = RiverPilotMetrics.touchTarget)
                    .semantics { heading() },
                style = MaterialTheme.typography.titleMedium,
            )
            IconButton(onClick = onDismiss, modifier = Modifier.align(Alignment.CenterEnd)) {
                Icon(Icons.Filled.Close, stringResource(R.string.work_close))
            }
        }
        val workListState = rememberLazyListState()
        val entry = current ?: work
        val entryId = entry.id
        val currentRows by rememberUpdatedState(rows)
        val currentEntry by rememberUpdatedState(entry)
        val rowIds = remember(rows) { rows.map { it.id } }
        val isReloading = remember(rows) { rows.any { it is WorkRow.Loading } }
        val currentReloading by rememberUpdatedState(isReloading)
        var needsRestore by remember(entryId) { mutableStateOf(true) }
        val currentNeedsRestore by rememberUpdatedState(needsRestore)
        val savedAnchor = store.workDetailAnchor(key, entryId) ?: transcript.scrollAnchor?.takeIf { it.entryId == entryId }?.itemId
        val currentSavedAnchor by rememberUpdatedState(savedAnchor)
        LaunchedEffect(entryId, isReloading) {
            // Re-arm restoration whenever a run's range grows and its steps temporarily reload.
            if (isReloading) needsRestore = true
        }
        LaunchedEffect(entryId, rowIds, savedAnchor, needsRestore, isReloading) {
            if (!needsRestore) return@LaunchedEffect
            if (savedAnchor == null) {
                needsRestore = false
                return@LaunchedEffect
            }
            val targetIndex = currentRows.indexOfFirst { it.id == savedAnchor }
            if (targetIndex >= 0) {
                workListState.scrollToItem(targetIndex)
                needsRestore = false
            } else if (!isReloading) {
                // Reload finished and the previously saved step is gone; resume normal tracking.
                needsRestore = false
            }
        }
        LaunchedEffect(entryId, workListState) {
            snapshotFlow {
                val index = workListState.firstVisibleItemIndex
                val offset = workListState.firstVisibleItemScrollOffset
                index to offset
            }.collect { (index, _) ->
                // Never overwrite the saved anchor while any run is reloading (clamping onto a
                // surviving step would replace the restore target) or before a pending restore finishes.
                if (currentReloading || (currentNeedsRestore && currentSavedAnchor != null)) return@collect
                val row = currentRows.getOrNull(index) as? WorkRow.Step ?: return@collect
                val visibleId = row.id
                store.setWorkDetailAnchor(key, entryId, visibleId)
                if (visibleId in currentEntry.itemIds) {
                    store.setTranscriptAnchor(key, entryId, visibleId)
                }
            }
        }
        LazyColumn(
            Modifier.fillMaxSize().testTag("work-details"),
            state = workListState,
            contentPadding = PaddingValues(16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            items(rows, key = { it.id }) { row ->
                when (row) {
                    is WorkRow.Loading ->
                        Row(
                            Modifier.fillMaxWidth().testTag("work-loading-${row.run.id}"),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            CircularProgressIndicator(Modifier.size(12.dp), strokeWidth = 2.dp)
                            Text(
                                pluralStringResource(
                                    R.plurals.work_loading_steps,
                                    row.run.work?.events ?: 0,
                                    row.run.work?.events ?: 0,
                                ),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    is WorkRow.Failed ->
                        Column(Modifier.fillMaxWidth().testTag("work-failed-${row.run.id}")) {
                            Text(
                                stringResource(R.string.work_steps_failed),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.error,
                            )
                            TextButton(onClick = { attempt += 1 }) {
                                Text(stringResource(R.string.work_retry))
                            }
                        }
                    is WorkRow.Step -> {
                        val item = row.item
                        Column(
                            Modifier.fillMaxWidth().testTag("work-detail-${item.id}"),
                            verticalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            val tool = item.tool
                            if (item.kind == ItemKind.Tool && tool != null) {
                                ToolDetail(store, key, item)
                                if (item.id in inFlight) {
                                    HostActionButton(
                                        stringResource(R.string.conversation_cancel_tool),
                                        stringResource(R.string.conversation_cancelling),
                                        "cancel-tool-${item.id}",
                                    ) {
                                        store.act(key.host, Action.CancelTool(key.thread, item.id))
                                    }
                                }
                            } else {
                                Text(
                                    item.kind.name,
                                    style = MaterialTheme.typography.labelMedium,
                                    fontWeight = FontWeight.SemiBold,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                                val bytes = item.textBytes.takeUnless { item.isQuestionReply }
                                // Another length is another text: what was read of the old one goes
                                // with its read.
                                var whole by
                                    remember(item.id, bytes) { mutableStateOf<String?>(null) }
                                val shown =
                                    whole?.let { item.copy(text = it, textBytes = null) } ?: item
                                MessageView(
                                    shown,
                                    key.host,
                                    store,
                                    model.drafts,
                                    item.from?.let { hosts.threadTitle(it) },
                                ) {
                                    onDismiss()
                                    model.open(ThreadKey(store.hosts.value.owner(it, key.host), it))
                                }
                                if (bytes != null)
                                    key(item.id, bytes) {
                                        RestOfPart(
                                            store,
                                            key,
                                            item.id,
                                            BodyPart.Text,
                                            bytes,
                                            stringResource(R.string.work_show_all),
                                        ) {
                                            whole = it
                                        }
                                    }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ToolDetail(store: ThreadStore, key: ThreadKey, step: Item) {
    val item = step.id
    val tool = checkNotNull(step.tool)
    var expanded by rememberSaveable(key.host, key.thread, item) { mutableStateOf(false) }
    val title = remember(tool.name, tool.arguments, step.state) { tool.title(step.isToolInFlight) }
    val state = stringResource(if (expanded) R.string.work_expanded else R.string.work_collapsed)
    Row(
        Modifier.fillMaxWidth()
            .heightIn(min = RiverPilotMetrics.touchTarget)
            .testTag("tool-disclosure-$item")
            .clickable(role = Role.Button) { expanded = !expanded }
            .semantics { stateDescription = state },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        val kind = ToolKind.from(tool.name)
        val tint = MaterialTheme.colorScheme.onSurfaceVariant
        val drawable =
            when (kind) {
                ToolKind.PullRequest -> R.drawable.ic_pull_request
                ToolKind.Command -> R.drawable.ic_tool_terminal
                ToolKind.Read -> R.drawable.ic_tool_document
                ToolKind.Web -> R.drawable.ic_tool_web
                else -> null
            }
        if (drawable != null) {
            Icon(painterResource(drawable), null, Modifier.size(20.dp), tint = tint)
        } else {
            val symbol =
                when (kind) {
                    ToolKind.Edit -> Icons.Filled.Edit
                    ToolKind.Search -> Icons.Filled.Search
                    ToolKind.Delegate -> Icons.Filled.Share
                    ToolKind.Plan -> Icons.AutoMirrored.Filled.List
                    else -> Icons.Filled.Build
                }
            Icon(symbol, null, Modifier.size(20.dp), tint = tint)
        }
        Text(
            title,
            Modifier.weight(1f),
            style = MaterialTheme.typography.bodyMedium,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        Icon(
            Icons.Filled.KeyboardArrowDown,
            null,
            Modifier.size(20.dp).rotate(if (expanded) 180f else 0f),
            tint = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    val bytes = tool.outputBytes ?: 0
    var read by remember(item, bytes) { mutableStateOf<String?>(null) }
    val output = tool.output ?: read
    if (expanded) {
        for ((name, value) in remember(tool.arguments) { tool.fields() }) {
            key(name) { ToolField(name, value) }
        }
        output?.let { ToolField(stringResource(R.string.work_output), it) }
    }
    // A call read without its output is a header, and a header cuts each string of the arguments at
    // 1 KiB.
    if (
        expanded &&
            tool.output == null &&
            tool.outputBytes != null &&
            remember(tool.arguments) { tool.arguments.hasCutString() }
    ) {
        Text(
            stringResource(R.string.work_arguments_preview),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
    // A header carries the call without its output, which is read when the reader asks for it.
    if (tool.output == null && bytes > 0)
        key(item, bytes) {
            RestOfPart(
                store,
                key,
                item,
                BodyPart.Output,
                bytes,
                stringResource(R.string.work_show_output),
                visible = expanded,
            ) {
                read = it
            }
        }
}

/**
 * A button that reads `part` of `item` a chunk at a time and hands `onText` everything read so far.
 * It stays, as "Show more", while a chunk follows the ones read. The caller wraps it in `key(item,
 * bytes)`, so a text of another length starts over and ends the read in flight.
 */
@Composable
private fun RestOfPart(
    store: ThreadStore,
    key: ThreadKey,
    item: String,
    part: BodyPart,
    bytes: Long,
    label: String,
    visible: Boolean = true,
    onText: (String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    var read by remember { mutableStateOf(PartText()) }
    var loading by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<Int?>(null) }
    // Keep a requested read and its cursor alive if the reader collapses this row.
    if (!visible) return
    val offset = read.next
    error?.let {
        Text(
            stringResource(it),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.error,
        )
    }
    if (offset == null) return
    TextButton(
        enabled = !loading,
        onClick = {
            loading = true
            error = null
            scope.launch {
                try {
                    read = read.add(store.body(key, item, part, offset))
                    onText(read.text)
                    if (read.restarted) error = R.string.work_content_changed
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (failure: Exception) {
                    store.error.value = failure.message
                    error = R.string.work_body_failed
                } finally {
                    loading = false
                }
            }
        },
        modifier = Modifier.testTag("rest-${part.wire}-$item"),
    ) {
        val size = byteSize(bytes)
        Text(
            when {
                loading -> stringResource(R.string.work_loading)
                offset == 0L -> stringResource(R.string.work_load_size, label, size)
                else -> stringResource(R.string.work_show_more, byteSize(offset), size)
            },
            style = MaterialTheme.typography.bodySmall,
        )
    }
}

@Composable
private fun ToolField(label: String, value: String) {
    var showAll by rememberSaveable(label) { mutableStateOf(false) }
    val preview =
        remember(value) {
            if (value.length <= 1200) null
            else value.take(1200).let { it.substringBeforeLast('\n', it).ifBlank { it } }
        }
    Column(
        Modifier.fillMaxWidth()
            .background(MaterialTheme.colorScheme.surfaceContainer, RoundedCornerShape(10.dp))
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(
            label,
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        SelectionContainer {
            Text(
                if (showAll || preview == null) value else preview,
                style = MaterialTheme.typography.bodySmall,
                fontFamily = FontFamily.Monospace,
            )
        }
        if (preview != null && !showAll) {
            TextButton(onClick = { showAll = true }) {
                Text(stringResource(R.string.work_show_all))
            }
        }
    }
}

/**
 * Whether a string in `this` is as long as a header's cut leaves one: 1 KiB, less the bytes of a
 * character it would have split.
 */
private fun JsonElement.hasCutString(): Boolean =
    when (this) {
        is JsonPrimitive -> isString && content.toByteArray(Charsets.UTF_8).size in 1021..1024
        is JsonArray -> any { it.hasCutString() }
        is JsonObject -> values.any { it.hasCutString() }
    }

@Composable
private fun byteSize(bytes: Long): String =
    when {
        bytes < 1024 -> stringResource(R.string.work_bytes, bytes)
        bytes < 1024 * 1024 -> stringResource(R.string.work_kilobytes, bytes / 1024)
        else -> stringResource(R.string.work_megabytes, bytes / (1024 * 1024))
    }
