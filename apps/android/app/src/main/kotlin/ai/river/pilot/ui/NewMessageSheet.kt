package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.QueuedThread
import ai.river.pilot.kit.RemoteFolder
import ai.river.pilot.kit.ThreadRow
import ai.river.pilot.kit.SendReceipt
import ai.river.pilot.kit.NewThreadOptions
import ai.river.pilot.kit.NewThreadRequest
import ai.river.pilot.kit.RelayError
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.kit.cleanHostDisplayName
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
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.foundation.selection.selectable
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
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
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun NewMessageSheet(model: AppModel, initial: NewThreadOptions? = null, onDismiss: () -> Unit) {
    ReportScreen(model, ai.river.pilot.kit.UsageEvent.Screen.NewThread)
    val store = model.store
    val computers = rememberThreadComputers(model)
    val hosts = computers.hosts
    val connection = computers.connection
    val preferredId = model.preferredComputer(hosts)
    val sortedHosts = remember(hosts, model.pairings) {
        val order = model.pairings.withIndex().associate { it.value.hostId to it.index }
        model.knownComputerEntries(hosts).sortedWith(compareBy({ order[it.id] ?: Int.MAX_VALUE }, { it.id }))
    }
    val suggested =
        sortedHosts.firstOrNull { !ThreadGrouping.isAllHosts(model.orderingHost) && it.id == model.orderingHost }
            ?: sortedHosts.firstOrNull { it.id == preferredId && it.online && it.snapshot?.capabilities?.newThreads == true }
            ?: sortedHosts.firstOrNull { it.online && it.snapshot?.capabilities?.newThreads == true }
            ?: sortedHosts.firstOrNull { it.id == preferredId && it.online }
            ?: sortedHosts.firstOrNull { it.online }
            ?: sortedHosts.firstOrNull()
    val choices = remember(hosts, model.orderingHost, model.pairings, computers.liveHosts) {
        ThreadTriage.fleet(hosts, orderingHost = model.orderingHost, preferredOrderingHost = model.unifiedOrderingHost(hosts), liveHosts = computers.liveHosts)
    }
    var recipientHost by rememberSaveable { mutableStateOf<String?>(null) }
    var recipientId by rememberSaveable { mutableStateOf<String?>(null) }
    var starting by remember { mutableStateOf(false) }
    var failed by rememberSaveable { mutableStateOf(false) }
    val recipient = choices.firstOrNull { it.hostId == recipientHost && it.thread.id == recipientId }
    val draftState = rememberMessageDraft(model, thread = null, recipient = recipient?.key)
    val draft = draftState.text
    // Only a pristine draft follows the sidebar. Never substitute a different computer when a
    // saved one is missing, or drop a dissolved warp from an unconfirmed request.
    val options = draftState.creation ?: initial ?: suggested?.let { NewThreadOptions(it.id) }
    var optionsRefused by remember { mutableStateOf(false) }
    var refusal by rememberSaveable { mutableStateOf<String?>(null) }
    fun choose(next: NewThreadOptions) {
        draftState.creation = next
        failed = false
        optionsRefused = false
    }
    val destination = NewMessageDestination(
        sortedHosts, choices, hosts.size > 1, options, recipientId, recipient,
        connected = connection == ConnectionState.Open,
        queuesStart = store.threadStarts::queues,
        queuesSends = recipient != null && store.queuesSends(recipient.key),
    )
    val attached = draftState.attachments
    val attacher = if (draftState.ready && options != null) {
        rememberAttacher(
            store, options.host, draftState, enabled = destination.canAttach && !starting,
            limit = NewThreadRequest.ATTACHMENT_LIMIT,
            // Pin a pristine draft only once it actually receives files, not on picker cancellation.
            onUpload = { choose(options) },
        )
    } else null
    val editor = NewMessageEditor(
        draft, attached, attacher, draftState.creation != null, draftState.attempted,
        draftState.ready, draftState.canSubmit, starting, failed,
    )
    val pending by store.threadStarts.queued.collectAsStateWithLifecycle()
    val restored = draftState.restoredRequestId
    LaunchedEffect(restored, pending) {
        // A process can die after the outbox commits but before the editor is cleared.
        if (restored != null && draftState.attempted && options != null && pending.isNotEmpty()) {
            val id = options.request(restored, draft, attached).id
            if (pending.any { it.start.id == id }) draftState.confirmed(restored)
        }
    }
    val busy by store.threadStarts.busy.collectAsStateWithLifecycle()
    val storageProblem by store.threadStarts.storageProblem.collectAsStateWithLifecycle()
    val scope = rememberCoroutineScope()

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
        if (starting || !draftState.canSubmit || attached != draftState.attachments || !destination.sendable(editor)) return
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
        if (options == null || recipientId != null) return
        starting = true
        failed = false
        optionsRefused = false
        scope.launch {
            try {
                val key = draftState.startThread(options, store.threadStarts::submit)
                if (key == null) onDismiss() else open(key)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                optionsRefused = failure is RelayError.HostError && options.request(draftState.requestId, draft, attached).hasOptions
                refusal = (failure as? RelayError.HostError)?.hostMessage
                failed = true
            } finally {
                starting = false
            }
        }
    }

    destination.NewMessageContent(
        editor, optionsRefused, refusal,
        silentSince = computers.silentSince,
        liveHosts = computers.liveHosts,
        onDismiss = { if (!starting) onDismiss() },
        cancel = ::cancel,
        submit = ::submit,
        choose = ::choose,
        select = { key ->
            recipientHost = key?.host
            recipientId = key?.thread
            failed = false
        },
        onText = { draftState.text = it; failed = false },
        onRemove = { draftState.attachments = draftState.attachments - it },
        draftProblem = { MessageDraftProblem(draftState) },
        listFolder = store::listFolder,
        modelPicker = { target, close ->
            ModelPicker(model, target.host, null, target.settings, onDismiss = close,
                reset = { choose(target.withModel(null)) }) { picked ->
                choose(target.withModel(picked))
                true
            }
        },
        retryStorage = if (storageProblem) ({ store.threadStarts.retryStorage() }) else null,
        pending = pending,
        queuedStart = { entry, name ->
            QueuedStart(entry, name, entry.start.id in busy, store.threadStarts::retry, store.threadStarts::discard)
        },
    )
}

internal class NewMessageEditor(
    val text: String,
    val attachments: List<Attachment>,
    val attacher: Attacher?,
    val hasCreation: Boolean,
    val attempted: Boolean,
    val ready: Boolean,
    val canSubmit: Boolean,
    val starting: Boolean,
    val failed: Boolean,
) {
    val locked = starting || !ready
}

/** A selected recipient can become unavailable while the draft stays open. */
internal class NewMessageDestination(
    val hosts: List<HostState>,
    val choices: List<ThreadRow>,
    val multipleHosts: Boolean,
    val options: NewThreadOptions?,
    val recipientId: String?,
    val recipient: ThreadRow?,
    private val connected: Boolean,
    private val queuesStart: (String) -> Boolean,
    private val queuesSends: Boolean,
) {
    val host = hosts.firstOrNull { it.id == options?.host }
    val warp = host?.warps?.firstOrNull { it.id == options?.warp }
    val queues = options != null && queuesStart(options.host)
    val online = host?.hasCurrentSnapshot == true && connected
    fun availability(candidate: HostState): ComputerAvailability = when {
        candidate.snapshot?.capabilities?.newThreads != true -> ComputerAvailability.Unavailable
        connected && candidate.hasCurrentSnapshot -> ComputerAvailability.Ready
        queuesStart(candidate.id) -> ComputerAvailability.Queued
        else -> ComputerAvailability.Unavailable
    }
    val canStart = host?.snapshot?.capabilities?.newThreads == true && (online || queues)
    val canAttach = recipientId == null && canStart && online && host?.snapshot?.capabilities?.attachments == true

    fun sendable(editor: NewMessageEditor): Boolean {
        val ready = if (recipientId == null) canStart && (options?.warp == null || warp != null || editor.attempted)
            else recipient != null && editor.attachments.isEmpty() && (recipient.hostOnline && connected || queuesSends)
        return ready && !editor.locked && editor.canSubmit && editor.attacher?.busy != true && (editor.text.isNotBlank() || editor.attachments.isNotEmpty())
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun NewMessageDestination.NewMessageContent(
    draftState: NewMessageEditor,
    optionsRefused: Boolean,
    refusal: String?,
    onDismiss: () -> Unit,
    cancel: () -> Unit,
    submit: () -> Unit,
    choose: (NewThreadOptions) -> Unit,
    select: (ThreadKey?) -> Unit,
    onText: (String) -> Unit,
    onRemove: (Attachment) -> Unit,
    draftProblem: @Composable () -> Unit,
    listFolder: suspend (String, String?) -> RemoteFolder,
    modelPicker: @Composable (NewThreadOptions, () -> Unit) -> Unit,
    retryStorage: (() -> Unit)?,
    pending: List<QueuedThread>,
    queuedStart: @Composable (QueuedThread, String) -> Unit,
    initialPanel: NewMessagePanel? = null,
    silentSince: Map<String, String> = emptyMap(),
    liveHosts: Set<String> = hosts.filter { it.hasCurrentSnapshot }.map { it.id }.toSet(),
) {
    val warpId = options?.warp
    val warps = host?.warps.orEmpty()
    val attached = draftState.attachments
    val attacher = draftState.attacher
    val starting = draftState.starting
    val locked = draftState.locked
    val hasFiles = attached.isNotEmpty() || attacher?.busy == true
    val failed = draftState.failed
    val sendable = sendable(draftState)
    val editor = remember { FocusRequester() }
    val list = rememberLazyListState()
    var focusEditor by remember { mutableStateOf(false) }
    var warpMenu by remember { mutableStateOf(initialPanel == NewMessagePanel.Warps) }
    val creation = options?.takeIf { recipientId == null && host != null && canStart }
    val legacy = host?.snapshot != null && host.snapshot?.capabilities?.newThreads != true
    var models by remember(creation?.host) { mutableStateOf(initialPanel == NewMessagePanel.Models) }
    PilotSheet(onDismiss, expandable = true, locked = starting, fillViewport = true, containerColor = RiverPilotPalette.page) {
        BoxWithConstraints(Modifier.fillMaxWidth().imePadding()) {
            val editorLimit = (maxHeight * 0.5f).coerceAtLeast(RiverPilotMetrics.touchTarget)
            Column(Modifier.fillMaxWidth()) {
                CenteredSheetHeader(
                    title = stringResource(when {
                        recipientId != null -> R.string.dock_new_message
                        legacy -> R.string.conversation_choose_thread
                        else -> R.string.conversation_new_thread
                    }),
                    label = stringResource(R.string.common_cancel), onNavigate = cancel, leading = true, enabled = !starting,
                )
                val dismissOnScroll = rememberDismissKeyboardOnScroll()
                LazyColumn(
                    modifier = Modifier.fillMaxWidth().weight(1f, fill = false).nestedScroll(dismissOnScroll).testTag("new-message-list"),
                    state = list,
                    contentPadding = PaddingValues(start = RiverPilotMetrics.pageMargin, end = RiverPilotMetrics.pageMargin, bottom = 8.dp),
                ) {
                    item {
                        Column(Modifier.fillMaxWidth().padding(vertical = 4.dp)) {
                                if (recipientId != null) {
                                    Row(
                                        Modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget), horizontalArrangement = Arrangement.spacedBy(10.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Text(stringResource(R.string.conversation_recipient), style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                                        Surface(
                                            onClick = { select(null) },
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
                                    }
                                    if (recipient != null) Text(
                                        listOfNotNull(recipient.hostName, recipient.thread.cwd.takeIf { it.isNotBlank() }).joinToString(stringResource(R.string.conversation_detail_separator)),
                                        style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                } else {
                                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                                        Box(Modifier.weight(1f)) {
                                            ComputerChoice(hosts, options, draftState.attempted, enabled = !locked && !hasFiles, initialPanel = initialPanel, availability = ::availability) { id ->
                                                choose(NewThreadOptions(id))
                                            }
                                        }
                                        if (canStart && options != null) Box(Modifier.weight(1f)) {
                                            PilotMenu(warpMenu, { warpMenu = false }, Modifier.testTag("new-thread-warps"), button = {
                                                DestinationPill(
                                                    title = warp?.name ?: stringResource(if (warpId == null) R.string.conversation_no_warp else R.string.conversation_warp_unavailable),
                                                    icon = ThreadGlyph.Layers,
                                                    label = stringResource(R.string.conversation_choose_warp),
                                                    enabled = !locked, onClick = { warpMenu = true },
                                                ) {
                                                    warp?.color?.let { color ->
                                                        Spacer(Modifier.size(7.dp).background(StatusColors.warp(color), CircleShape))
                                                    }
                                                    Icon(ThreadGlyph.Arrange.image, null, Modifier.size(16.dp), tint = RiverPilotPalette.muted)
                                                }
                                            }) {
                                                PilotMenuItem(null, stringResource(R.string.conversation_no_warp), selected = warpId == null) {
                                                    choose(options.copy(warp = null))
                                                    warpMenu = false
                                                }
                                                for (choice in warps) {
                                                    PilotMenuItem(
                                                        null, choice.name,
                                                        dot = StatusColors.warp(choice.color),
                                                        selected = warpId == choice.id,
                                                        onClick = { choose(options.copy(warp = choice.id)); warpMenu = false },
                                                    )
                                                }
                                            }
                                        }
                                    }
                                    if (options != null && host != null && canStart) {
                                        Spacer(Modifier.size(8.dp))
                                        FolderChoice(listFolder, host, options, enabled = !locked, online = online, onChoose = choose, initialPanel = initialPanel)
                                    }
                                }
                                if (recipientId == null) {
                                    val status = when {
                                        attacher?.error != null -> attacher.error
                                        !canStart && (!legacy || draftState.hasCreation) -> "This computer is unavailable."
                                        queues && canStart -> "Offline. This thread will start when this computer reconnects."
                                        draftState.attempted && !failed && !starting -> stringResource(R.string.conversation_start_unconfirmed)
                                        else -> null
                                    }
                                    if (status != null) Text(status, Modifier.testTag("new-message-status"), style = MaterialTheme.typography.bodySmall)
                                }
                                Spacer(Modifier.size(7.dp))
                                var focused by remember { mutableStateOf(false) }
                                ComposerSurface(focused) {
                                    Column(Modifier.fillMaxWidth().padding(horizontal = 6.dp, vertical = 4.dp)) {
                                        if (recipientId == null) {
                                            AttachmentsRow(attached, insideComposer = true, pending = attacher?.pending.orEmpty(), onRemove = { if (!locked) onRemove(it) })
                                        }
                                        ComposerTextField(
                                            text = draftState.text,
                                            onChange = {
                                                if (!draftState.hasCreation && creation != null) choose(creation)
                                                onText(it)
                                            },
                                            editable = !starting && draftState.ready,
                                            placeholder = stringResource(when {
                                                recipientId != null -> R.string.common_message
                                                legacy -> R.string.conversation_choose_thread_prompt
                                                else -> R.string.conversation_new_thread_prompt
                                            }),
                                            onFocusChange = { focused = it },
                                            modifier = Modifier.fillMaxWidth().heightIn(min = minOf(96.dp, editorLimit), max = editorLimit).focusRequester(editor),
                                            tag = "new-message-text",
                                            maxLines = 14,
                                            alignment = Alignment.TopStart,
                                        )
                                        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                                            if (creation != null && canAttach && attacher != null) {
                                                ComposerAttachButton(
                                                    attacher = attacher,
                                                    canAttach = !locked && attached.size + attacher.pending.size < NewThreadRequest.ATTACHMENT_LIMIT,
                                                    tag = "new-thread-attach",
                                                )
                                            }
                                            Box(Modifier.weight(1f).padding(horizontal = 2.dp)) {
                                                if (creation != null && (creation.settings != null || online && host?.snapshot?.capabilities?.modelSettings == true)) {
                                                    val settings = creation.settings
                                                    ComposerModelPill(
                                                        label = composerModelLabel(settings?.model.orEmpty(), settings?.effort, settings?.contextWindow, stringResource(R.string.destination_default_model)),
                                                        enabled = !locked && online,
                                                        onClick = { models = true },
                                                        tag = "new-thread-model",
                                                    )
                                                }
                                            }
                                            ComposerSendButton(
                                                sendLabel = stringResource(when {
                                                    starting -> R.string.conversation_starting
                                                    failed || draftState.attempted -> R.string.inbox_retry
                                                    queues && recipientId == null -> R.string.conversation_waiting_to_send
                                                    else -> R.string.common_send
                                                }),
                                                canSend = sendable,
                                                onSend = submit,
                                                starting = starting,
                                                tag = "new-message-send",
                                            )
                                        }
                                    }
                                }
                                draftProblem()
                                if (failed) Text(
                                    if (optionsRefused && recipientId == null) "The computer refused these options. Check them or update River Pilot there."
                                    else stringResource(if (recipientId == null) R.string.conversation_start_unconfirmed else R.string.send_storage_failed),
                                    Modifier.padding(start = 12.dp, top = 4.dp).testTag("new-message-failed"), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error,
                                )
                                if (failed && recipientId == null && !refusal.isNullOrBlank()) {
                                    Column(Modifier.padding(horizontal = 12.dp)) { HostError(refusal) }
                                }
                                if (focusEditor) LaunchedEffect(Unit) {
                                    editor.requestFocus()
                                    focusEditor = false
                                }
                                if (creation != null) {
                                    Spacer(Modifier.size(10.dp))
                                    SheetGroup {
                                        Column(Modifier.padding(horizontal = 14.dp, vertical = 10.dp)) {
                                            CreationChoices(creation, enabled = !locked, onChoose = choose)
                                        }
                                    }
                                }
                        }
                    }
                    if (retryStorage != null) item {
                        Text("Couldn’t update saved thread starts. An unsaved discard may return on restart.")
                        TextButton(onClick = retryStorage) { Text(stringResource(R.string.inbox_retry)) }
                    }
                    if (pending.isNotEmpty()) item { Text("Waiting to start", style = MaterialTheme.typography.titleSmall) }
                    items(pending, key = { "start-${it.start.id}" }) { entry ->
                        val name = cleanHostDisplayName(hosts.firstOrNull { it.id == entry.start.host }?.name)
                        queuedStart(entry, name ?: entry.start.host)
                    }
                    // Only the legacy Choose a thread flow needs the recipient list.
                    if (!legacy && recipientId == null) return@LazyColumn
                    item {
                        Text(
                            stringResource(R.string.conversation_choose_recipient), Modifier.padding(top = 12.dp, bottom = 6.dp),
                            style = MaterialTheme.typography.labelMedium,
                        )
                    }
                    if (choices.isEmpty()) item { Text(stringResource(R.string.conversation_no_threads), style = MaterialTheme.typography.bodyMedium) }
                    items(choices, key = { it.id }) { row ->
                        val selected = row.key == recipient?.key
                        SheetChoiceRow(selected, Modifier.selectable(
                            selected = selected, role = Role.RadioButton,
                            enabled = !locked && !hasFiles && !draftState.attempted,
                            onClick = {
                                select(row.key)
                                // The editor may be offscreen and not yet composed.
                                list.requestScrollToItem(0)
                                focusEditor = true
                            },
                        )) {
                            Column(
                                Modifier.weight(1f),
                                verticalArrangement = Arrangement.spacedBy(2.dp, Alignment.CenterVertically),
                            ) {
                                Text(row.thread.title.ifBlank { stringResource(R.string.search_untitled) }, style = MaterialTheme.typography.bodyLarge, maxLines = 2, overflow = TextOverflow.Ellipsis)
                                Text(
                                    listOfNotNull(row.warpName, row.displayMark(silentSince[row.hostId], row.hostId in liveHosts).localizedLabel(), row.hostName.takeIf { multipleHosts }).joinToString(stringResource(R.string.conversation_detail_separator)),
                                    style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    maxLines = 2, overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                    }
                }
            }
        }
    }
    if (models && creation != null) modelPicker(creation) { models = false }
}
