package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.SendReceipt
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.cleanHostDisplayName
import ai.river.pilot.kit.mark
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.res.painterResource
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.ModalBottomSheetProperties
import androidx.compose.material3.Surface
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/**
 * A new thread's start, named by the draft it sends. The draft's request ID is saved with the
 * draft, kept when the sheet closes without Cancel, and new after any edit; the thread's ID and
 * the request's are made from it. So sending the same draft again after a start whose answer was
 * lost, in the sheet or after closing and opening it, repeats that start, which the computer
 * recognises; and a sent or discarded draft takes its IDs with it.
 */
private class NewThreadAttempt(val host: String, val warp: String?, draftId: String) {
    val id: String = name(draftId, "thread")
    val request: String = name(draftId, "request")

    private fun name(draftId: String, part: String): String =
        UUID.nameUUIDFromBytes(listOf(draftId, host, warp.orEmpty(), part).joinToString("\n").toByteArray()).toString()
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun NewMessageSheet(model: AppModel, onDismiss: () -> Unit) {
    val store = model.store
    val hosts by store.hosts.collectAsStateWithLifecycle()
    val connection by store.connection.collectAsStateWithLifecycle()
    val preferredId = model.unifiedOrderingHost(hosts)
    val sortedHosts = remember(hosts, model.pairings) {
        val order = model.pairings.withIndex().associate { it.value.hostId to it.index }
        hosts.sortedWith(compareBy({ order[it.id] ?: Int.MAX_VALUE }, { it.id }))
    }
    val host =
        sortedHosts.firstOrNull { !ThreadGrouping.isAllHosts(model.orderingHost) && it.id == model.orderingHost }
            ?: sortedHosts.firstOrNull { it.id == preferredId && it.online && it.snapshot?.capabilities?.newThreads == true }
            ?: sortedHosts.firstOrNull { it.online && it.snapshot?.capabilities?.newThreads == true }
            ?: sortedHosts.firstOrNull { it.id == preferredId && it.online }
            ?: sortedHosts.firstOrNull { it.online }
            ?: sortedHosts.firstOrNull()
    val hostId = host?.id
    val canStart = host != null && host.online && !host.syncing && host.snapshot?.capabilities?.newThreads == true && connection == ConnectionState.Open
    val choices = remember(hosts) {
        ThreadTriage.fleet(hosts).sortedWith(compareBy<ThreadRow> { it.mark }.thenByDescending { it.thread.lastUsedAt })
    }
    val warps = remember(hosts, hostId) {
        if (hostId == null) emptyList() else ThreadGrouping.byWarp(hosts, hostId, Placement.Active).filter { it.warpId != null }
    }
    var recipientHost by rememberSaveable { mutableStateOf<String?>(null) }
    var recipientId by rememberSaveable { mutableStateOf<String?>(null) }
    var warpId by rememberSaveable(hostId) { mutableStateOf<String?>(null) }
    var warpMenu by remember { mutableStateOf(false) }
    var starting by remember { mutableStateOf(false) }
    var failed by rememberSaveable { mutableStateOf(false) }
    val recipient = choices.firstOrNull { it.hostId == recipientHost && it.thread.id == recipientId }
    val draftState = rememberMessageDraft(model, thread = null, recipient = recipient?.key)
    val draft = draftState.text
    val warp = warps.firstOrNull { it.warpId == warpId }
    val ready = if (recipientId == null) canStart && (warpId == null || warp != null)
        else recipient != null && (recipient.hostOnline && connection == ConnectionState.Open || store.queuesSends(recipient.key))
    val scope = rememberCoroutineScope()
    val editor = remember { FocusRequester() }

    // Only Cancel discards the draft. Back, a swipe down and a tap outside close the sheet and
    // keep it, saved for the next time the sheet opens.
    fun cancel() {
        draftState.discard()
        onDismiss()
    }

    fun open(key: ThreadKey) {
        onDismiss()
        model.open(key)
    }

    fun submit() {
        val text = draft.trim()
        if (starting || !ready || !draftState.canSubmit || text.isEmpty()) return
        if (recipient != null) {
            starting = true
            failed = false
            val finish = draftState.submit()
            store.send(recipient.hostId, recipient.thread.id, text, draftState.requestId, delivery = recipient.thread.sendDelivery) { receipt ->
                val accepted = receipt != SendReceipt.StorageUnavailable
                val retained = finish(accepted)
                starting = false
                if (scope.isActive) {
                    if (accepted) open(recipient.key) else failed = true
                }
                retained
            }
            return
        }
        if (hostId == null || recipientId != null) return
        val request = NewThreadAttempt(hostId, warpId, draftState.requestId)
        starting = true
        failed = false
        scope.launch {
            val finish = draftState.submit()
            var created = false
            try {
                val key = store.startThread(request.host, request.id, request.request, text, request.warp)
                created = true
                open(key)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                failed = true
            } finally {
                finish(created)
                starting = false
            }
        }
    }

    ModalBottomSheet(
        onDismissRequest = { if (!starting) onDismiss() },
        sheetState = rememberBottomSheetState(SheetValue.Hidden, setOf(SheetValue.Hidden, SheetValue.Expanded)),
        sheetGesturesEnabled = !starting,
        properties = ModalBottomSheetProperties(shouldDismissOnBackPress = !starting, shouldDismissOnClickOutside = !starting),
    ) {
        BoxWithConstraints(Modifier.fillMaxWidth().imePadding()) {
            val editorLimit = (maxHeight * 0.5f).coerceAtLeast(RiverPilotMetrics.touchTarget)
            Column(Modifier.fillMaxWidth()) {
                CenterAlignedTopAppBar(
                    expandedHeight = RiverPilotMetrics.topBarHeight,
                    windowInsets = WindowInsets(0),
                    title = {
                        Text(stringResource(R.string.dock_new_message), Modifier.semantics { heading() },
                            style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    },
                    navigationIcon = { TextButton(onClick = ::cancel, enabled = !starting) { Text(stringResource(R.string.common_cancel)) } },
                )
                val dismissOnScroll = rememberDismissKeyboardOnScroll()
                LazyColumn(
                    modifier = Modifier.fillMaxWidth().weight(1f, fill = false).nestedScroll(dismissOnScroll),
                    contentPadding = PaddingValues(start = RiverPilotMetrics.pageMargin, end = RiverPilotMetrics.pageMargin, bottom = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    item {
                        Row(
                            Modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget), horizontalArrangement = Arrangement.spacedBy(10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(stringResource(R.string.conversation_recipient), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            if (recipientId != null) {
                                Surface(
                                    onClick = { recipientHost = null; recipientId = null; failed = false },
                                    enabled = !starting,
                                    shape = CircleShape,
                                    color = MaterialTheme.colorScheme.surfaceContainerHigh,
                                    modifier = Modifier.weight(1f, fill = false).testTag("clear-recipient"),
                                ) {
                                    Row(
                                        Modifier.padding(start = 12.dp, end = 8.dp, top = 6.dp, bottom = 6.dp),
                                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Text(
                                            recipient?.thread?.title?.ifBlank { stringResource(R.string.search_untitled) } ?: stringResource(R.string.conversation_unavailable),
                                            Modifier.weight(1f, fill = false),
                                            style = MaterialTheme.typography.titleSmall,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        Icon(Icons.Filled.Close, stringResource(R.string.conversation_change_recipient), Modifier.size(16.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                                    }
                                }
                            } else {
                                Column(Modifier.weight(1f)) {
                                    Text(
                                        stringResource(if (canStart) R.string.conversation_new_thread else R.string.conversation_choose_thread),
                                        style = MaterialTheme.typography.titleSmall, maxLines = 2, overflow = TextOverflow.Ellipsis,
                                    )
                                    cleanHostDisplayName(host?.name)?.let {
                                        Text(it, style = MaterialTheme.typography.bodySmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
                                    }
                                }
                            }
                        }
                    }
                    if (recipientId == null && canStart && (warps.isNotEmpty() || warpId != null)) item {
                        Row(
                            Modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget),
                            horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(stringResource(R.string.conversation_destination), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            Box {
                                TextButton(enabled = !starting, onClick = { warpMenu = true }) {
                                    warp?.color?.let { color ->
                                        Spacer(Modifier.padding(end = 6.dp).size(8.dp).background(StatusColors.warp(color), CircleShape))
                                    }
                                    Text(
                                        warp?.title ?: stringResource(if (warpId == null) R.string.conversation_no_warp else R.string.conversation_warp_unavailable),
                                        Modifier.weight(1f, fill = false), maxLines = 2, overflow = TextOverflow.Ellipsis,
                                    )
                                    Icon(Icons.Filled.ArrowDropDown, contentDescription = stringResource(R.string.conversation_choose_warp), modifier = Modifier.size(18.dp))
                                }
                                DropdownMenu(expanded = warpMenu, onDismissRequest = { warpMenu = false }) {
                                    DropdownMenuItem(text = { Text(stringResource(R.string.conversation_no_warp)) }, onClick = { warpId = null; warpMenu = false; failed = false })
                                    for (section in warps) {
                                        DropdownMenuItem(
                                            leadingIcon = section.color?.let { color ->
                                                { Spacer(Modifier.size(8.dp).background(StatusColors.warp(color), CircleShape)) }
                                            },
                                            text = { Text(section.title) },
                                            onClick = { warpId = section.warpId; warpMenu = false; failed = false },
                                        )
                                    }
                                }
                            }
                        }
                    }
                    item {
                        Text(
                            stringResource(if (recipientId == null && !canStart) R.string.conversation_choose_recipient else R.string.conversation_alternative_recipient), Modifier.padding(top = 12.dp, bottom = 6.dp),
                            style = MaterialTheme.typography.labelMedium,
                        )
                    }
                    if (choices.isEmpty()) item { Text(stringResource(R.string.conversation_no_threads), style = MaterialTheme.typography.bodyMedium) }
                    items(choices, key = { it.id }) { row ->
                        val selected = row.hostId == recipientHost && row.thread.id == recipientId
                        Surface(
                            onClick = {
                                recipientHost = row.hostId
                                recipientId = row.thread.id
                                failed = false
                                editor.requestFocus()
                            },
                            enabled = !starting, shape = MaterialTheme.shapes.small,
                            color = MaterialTheme.colorScheme.surfaceContainer,
                        ) {
                            Row(
                                Modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget).padding(horizontal = 12.dp, vertical = 8.dp),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column(
                                    Modifier.weight(1f),
                                    verticalArrangement = Arrangement.spacedBy(2.dp, Alignment.CenterVertically),
                                ) {
                                    Text(row.thread.title.ifBlank { stringResource(R.string.search_untitled) }, style = MaterialTheme.typography.bodyLarge, maxLines = 2, overflow = TextOverflow.Ellipsis)
                                    Text(
                                        listOfNotNull(row.warpName, row.mark.localizedLabel(), row.hostName.takeIf { hosts.size > 1 }).joinToString(stringResource(R.string.conversation_detail_separator)),
                                        style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        maxLines = 2, overflow = TextOverflow.Ellipsis,
                                    )
                                }
                                if (selected) Icon(Icons.Filled.Check, contentDescription = null, modifier = Modifier.size(18.dp))
                            }
                        }
                    }
                }
                Column(Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 8.dp)) {
                    RiverPilotTextField(
                        value = draft, onValueChange = { draftState.text = it; failed = false }, enabled = !starting && draftState.ready,
                        placeholder = stringResource(
                            when {
                                recipientId != null -> R.string.common_message
                                canStart -> R.string.conversation_new_thread_prompt
                                else -> R.string.conversation_choose_thread_prompt
                            },
                        ),
                        modifier = Modifier.fillMaxWidth().heightIn(max = editorLimit).focusRequester(editor).testTag("new-message-text"),
                        maxLines = 8,
                        trailingIcon = {
                            val label = stringResource(when {
                                starting -> R.string.conversation_starting
                                failed -> R.string.inbox_retry
                                else -> R.string.common_send
                            })
                            FilledIconButton(
                                onClick = ::submit, enabled = ready && draftState.canSubmit && draft.isNotBlank() && !starting,
                                modifier = Modifier.size(RiverPilotMetrics.touchTarget).testTag("new-message-send").semantics { contentDescription = label },
                            ) {
                                if (starting) CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                                else Icon(painterResource(R.drawable.ic_thread_arrow_up), contentDescription = null, modifier = Modifier.size(20.dp))
                            }
                        },
                    )
                    MessageDraftProblem(draftState)
                    if (failed) Text(
                        stringResource(if (recipientId == null) R.string.conversation_start_unconfirmed else R.string.send_storage_failed),
                        Modifier.padding(start = 12.dp, top = 4.dp), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error,
                    )
                }
            }
        }
    }
}
