package ai.river.pilot.lab

import ai.river.pilot.R
import ai.river.pilot.ThreadAlertChoice
import ai.river.pilot.kit.*
import ai.river.pilot.lab.fixtures.ChatFixtures
import ai.river.pilot.lab.fixtures.reviewNotes
import ai.river.pilot.lab.fixtures.runNotes
import ai.river.pilot.lab.fixtures.runNotesText
import ai.river.pilot.ui.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

internal fun chatReady(id: String): String =
    when (id) {
        "chat" -> "attach"
        "chat-limited" -> "assistant-spike-5"
        "chief" -> "assistant-chief-2"
        "thread-notifications" -> "thread-alert-Default"
        "chat-menu" -> "menu-documents"
        "running-menu" -> "force-stop"
        "timestamps" -> "age-spike-5"
        "composer",
        "draft",
        "quote",
        "reconnected" -> "composer-model"
        "attach" -> "paste-image"
        "attached" -> "remove-attachment"
        "file-preview" -> "attachment-preview-sheet"
        "paste-failed" -> "attach-status"
        "model" -> "model-sample-large"
        "model-choice" -> "model-sample-fast"
        "model-none" -> "model-empty"
        "find-start" -> "find-field"
        "find-list" -> "find-list"
        "find",
        "find-notes",
        "find-next" -> "find-match"
        "find-empty" -> "find-count"
        "code-wrap" -> "wrapped-code"
        "code-expanded" -> "expanded-code"
        "question" -> "docked-question"
        "question-choice" -> "option-Step 48,000"
        "question-written",
        "question-text",
        "question-long" -> "answer"
        "question-collapsed" -> "request-toggle-restart-question"
        "question-expanded" -> "expanded-question"
        "question-answered" -> "answered-restart-question"
        "approval-chat" -> "approve"
        "running" -> "work-current-work-sweep-3"
        "force-stop" -> "kill-thread"
        "send-options" -> "send-after-turn"
        "queue" -> "queued-review1"
        "queue-edit" -> "queued-editor"
        "inline-work" -> "inline-work"
        "work" -> "work-details"
        "work-expanded" -> "tool-output-spike-3"
        "offline-chat" -> "thread-connection"
        "dictation-ready" -> "dictate"
        "dictation-listening",
        "dictation-review" -> "dictation-preview"
        "dictation-failed",
        "dictation-denied" -> "dictation-problem"
        else -> error("Unknown conversation scene: $id")
    }

private enum class Overlay {
    FilePreview,
    Model,
    ForceStop,
    Rename,
    Offline,
}

/** Mutable state belongs to this composition. Nothing is saved to a pairing, draft, or outbox. */
private class SampleChat(val sample: ChatFixtures, quoteHeader: String) {
    val id = sample.id
    var thread by mutableStateOf(sample.thread)
    var online by mutableStateOf(id != "offline-chat")
    var items by mutableStateOf(sample.items)
    var queued by mutableStateOf(sample.queued)
    var editing by mutableStateOf(if (id == "queue-edit") queued.first() else null)
    var request by mutableStateOf(sample.request)
    var minimized by mutableStateOf(id == "question-collapsed")
    val answers = SampleAnswers(sample.draft)
    var draft by
        mutableStateOf(
            when (id) {
                "draft" -> "Can you show me the test?"
                "send-options" -> "Check the final run."
                "attached" -> "Review these notes."
                "quote" -> appendQuote("", items.first().text, quoteHeader)
                "offline-chat",
                "reconnected" -> "Check the logs when online."
                else -> ""
            }
        )
    var attachments by
        mutableStateOf(
            when (id) {
                "attached" -> listOf(reviewNotes)
                "file-preview" -> listOf(runNotes)
                else -> emptyList()
            }
        )
    var pasteFailed by mutableStateOf(id == "paste-failed")
    var showTimes by mutableStateOf(id == "timestamps")
    var finding by mutableStateOf(id.startsWith("find"))
    var overlay by
        mutableStateOf(
            when (id) {
                "file-preview" -> Overlay.FilePreview
                "model",
                "model-choice",
                "model-none" -> Overlay.Model
                "force-stop" -> Overlay.ForceStop
                else -> null
            }
        )
    var alert by mutableStateOf(ThreadAlertChoice.Default)
    var expanded by
        mutableStateOf(if (id == "inline-work" || id == "work-expanded") "work-spike-2" else null)
    var details by
        mutableStateOf(if (id == "work" || id == "work-expanded") "work-spike-2" else null)
    var inspectedStep by mutableStateOf<String?>(null)
    var pending by mutableStateOf(emptyList<QueuedMessage>())
    val history = ThreadHistory()
    private var next = 0

    init {
        if (id == "question-answered") answer(answers.draft.answers.values.single())
    }

    fun answer(response: Answer) {
        val item = request ?: return
        val original = requireNotNull(item.request)
        val question = original.questions.orEmpty().single()
        val answered = response.isComplete || response.skipped == true
        val resolved =
            original.copy(
                questions = listOf(question.copy(answer = response.takeIf { answered })),
                dismissed = !answered,
            )
        items = items + item.copy(request = resolved, state = ItemState.Resolved)
        request = null
        thread = thread.copy(status = ThreadStatus.Idle)
    }

    fun approval(allow: Boolean) {
        request = null
        thread = thread.copy(status = ThreadStatus.Idle)
        append(
            if (allow) "Approved. The sample report is ready to share."
            else "Denied. The report remains private.",
            ItemKind.Assistant,
        )
    }

    fun append(
        text: String,
        kind: ItemKind = ItemKind.User,
        files: List<Attachment> = emptyList(),
    ) {
        items =
            items +
                Item(
                    "message-${next++}",
                    threadId = thread.id,
                    kind = kind,
                    text = text,
                    state = ItemState.Complete,
                    attachments = files,
                    at = "2026-01-15T12:00:00Z",
                )
    }

    fun send(afterTurn: Boolean) {
        val message =
            QueuedMessage(
                "draft-${next++}",
                thread.id,
                draft.trim(),
                "queued",
                attachments = attachments,
            )
        when {
            !online -> pending = pending + message
            afterTurn -> queued = queued + message
            else -> append(message.prompt, files = attachments)
        }
        draft = ""
        attachments = emptyList()
    }

    fun reconnect() {
        online = true
        overlay = null
        for (message in pending) append(message.prompt, files = message.attachments.orEmpty())
        pending = emptyList()
    }

    fun stop(force: Boolean) {
        thread = thread.copy(status = if (force) ThreadStatus.Killed else ThreadStatus.Idle)
        items = items.map { if (it.isToolInFlight) it.copy(state = ItemState.Complete) else it }
        overlay = null
    }
}

internal val samplePastedImage = Attachment("/attachments/curve.png", "Loss curve.png", "image/png")

@Composable
internal fun ChatScene(id: String) {
    val long = LocalLongText.current
    val header = stringResource(R.string.quote_header, stringResource(R.string.quote_user))
    val chat = remember(id) { SampleChat(ChatFixtures(id, longText = false), header) }
    val sample = remember(id, long) { if (long) ChatFixtures(id, longText = true) else chat.sample }
    // The stress labels are a display setting, not a new draft, selection or pending request.
    val heading = if (long) chat.thread.copy(title = sample.thread.title) else chat.thread
    val open = LocalOpenScene.current
    val host =
        HostState(
            sample.key.host,
            "Studio Mac",
            chat.online,
            lastSeen = 0L,
            syncGeneration = 1,
            snapshot =
                Snapshot(
                    listOf(chat.thread),
                    listOfNotNull(chat.request),
                    chat.queued,
                    emptyMap(),
                    capabilities = sample.capabilities,
                ),
            warps = listOfNotNull(sample.warp),
        )
    val openPr: (() -> Unit)? =
        sample.pr?.let { pr -> { open(if (pr.number == 133) "pr-failing" else "pr-detail") } }
    val focus = remember { FocusRequester() }
    LaunchedEffect(chat.history.documents) {
        if (chat.history.documents) {
            chat.history.documents = false
            open("chat-docs")
        }
    }
    val entries = remember(chat.items) { TranscriptEntry.blocks(chat.items) }
    val source = NavigationSource(entries, emptySet(), emptySet())
    val initialFind =
        remember(id) {
            val query =
                when (id) {
                    "find-next",
                    "find-list" -> "step"
                    "find-empty" -> "cobalt"
                    "find-notes",
                    "find" -> "shard"
                    else -> ""
                }
            val search = if (query.isNotEmpty()) ThreadSearch(query) else null
            val rows = ArrayList<LoadedRow>()
            val snippets = HashMap<String, SearchSnippet>()
            val listItems = ArrayList<FindListItem>()
            entries.forEachIndexed { index, entry ->
                val item = source.message(entry)
                val text = item?.text
                if (search != null && text != null && text.contains(query, ignoreCase = true)) {
                    val row = LoadedRow(entry.id, index)
                    val snippet = buildSearchSnippet(text, query, search)
                    rows.add(row)
                    snippets[entry.id] = snippet
                    listItems.add(FindListItem(row, senderKind(item), item.from, item.at, snippet))
                }
            }
            FindMatches(query, rows, rows.indices.associateBy { rows[it].id }, snippets, listItems)
        }
    val findSession =
        rememberThreadFindSession(
            id,
            active = chat.finding,
            initial = initialFind,
            initialIndex = 0,
            initialMode = if (id == "find-list") FindViewMode.List else FindViewMode.Chat,
        )
    DetailScaffold(
        onBack = { open("threads") },
        reconnecting = !chat.online,
        find = findSession,
        finding = chat.finding,
        onFindingChange = { chat.finding = it },
        title = {
            ThreadHeading(
                heading,
                host,
                null,
                reconnecting = if (chat.online) null else ThreadSyncStatus.Reconnecting("offline"),
                onConnection = { chat.overlay = Overlay.Offline },
            )
        },
        actions = {
            ConversationMenu(
                sample.key,
                host,
                chat.thread,
                chat.history,
                chat.online,
                false,
                chat.showTimes,
                onToggleTimes = { chat.showTimes = !chat.showTimes },
                setUnread = { open("threads") },
                notifications = { ThreadNotificationOptions(chat.alert, true) { chat.alert = it } },
                onRename = { chat.overlay = Overlay.Rename },
                onSettings = { open("settings") },
                onChooseModel = { chat.overlay = Overlay.Model },
                initialMenu =
                    when (id) {
                        "chat-menu",
                        "running-menu" -> ThreadMenuPage.Actions
                        "thread-notifications" -> ThreadMenuPage.Notifications
                        else -> null
                    },
            ) { dismiss ->
                if (chat.thread.isRunning) {
                    PilotMenuDivider()
                    ForceStopMenuItem(chat.online) {
                        dismiss()
                        chat.overlay = Overlay.ForceStop
                    }
                }
            }
        },
    ) {
        Column(Modifier.weight(1f).fillMaxWidth()) {
            ChatTranscript(chat, entries, source, findSession, focus, openPr)
            if (!chat.finding) {
                chat.request?.let { request ->
                    RequestDock(
                        sample.request ?: request,
                        0,
                        1,
                        chat.minimized,
                        hasHistory = true,
                        onStep = {},
                        onToggle = { chat.minimized = !chat.minimized },
                    ) {
                        if (it.kind == ItemKind.Question)
                            SampleQuestion(
                                it,
                                chat.answers,
                                docked = true,
                                expanded = id == "question-expanded",
                                onExplain = { prompt -> chat.append(prompt) },
                                onAnswered = chat::answer,
                            )
                        else
                            SampleApproval(it, host.name, docked = true, onRespond = chat::approval)
                    }
                }
            }
        }
        if (chat.finding) ThreadFindBottomBar(findSession) else ChatComposer(chat, focus)
    }
    ChatOverlay(chat, host.name)
}

@Composable
private fun ColumnScope.ChatTranscript(
    chat: SampleChat,
    entries: List<TranscriptEntry>,
    source: NavigationSource,
    findSession: ThreadFindSession,
    focus: FocusRequester,
    openPr: (() -> Unit)?,
) {
    val id = chat.id
    val sample = chat.sample
    val open = LocalOpenScene.current
    val conclusions =
        remember(chat.items, chat.thread.status) {
            TurnReading.conclusions(chat.items, chat.thread.status.turnUnfinished)
        }
    val workActivities =
        remember(entries, chat.items) {
            entries.filterIsInstance<TranscriptEntry.Work>().associate { work ->
                work.id to TurnReading.WorkActivity(chat.items.filter { work.contains(it.id) })
            }
        }
    val turnTotals =
        remember(entries, workActivities, chat.thread.isRunning) {
            TurnReading.turnTotals(entries, workActivities, running = chat.thread.isRunning)
        }
    val list =
        rememberLazyListState(
            if (chat.expanded == null && id != "find-next") entries.lastIndex else 0
        )
    val scope = rememberCoroutineScope()
    fun jump(index: Int) {
        scope.launch { list.scrollToItem(index) }
    }
    var highlight by remember(chat.finding) { mutableStateOf<FindHighlight?>(null) }
    if (chat.finding) {
        ThreadFindEffect(
            session = findSession,
            source = source,
            revision = entries.size,
            onTarget = { target ->
                highlight = target?.let { FindHighlight(it, list) }
                if (target != null) jump(target.row.index)
            },
            onDone = { chat.finding = false },
        )
    } else
        ThreadChips(
            sample.plan,
            listOfNotNull(sample.pr),
            openPlan = { open("plan") },
            openPr = openPr,
            live = chat.online,
        )
    val last = entries.size + chat.queued.size + chat.pending.size
    LaunchedEffect(last) { if (!chat.finding && chat.expanded == null) list.scrollToItem(last) }
    if (chat.finding && findSession.mode == FindViewMode.List) {
        ThreadFindList(
            session = findSession,
            titles = emptyMap(),
            remoteFromTitles = emptyMap(),
            onSelect = { row -> findSession.selectFromList(row.id) },
            modifier = Modifier.weight(1f).fillMaxWidth(),
        )
    } else {
        TranscriptViewport(
            Modifier.weight(1f).fillMaxWidth(),
            Modifier,
            list,
            showJump = !chat.finding && list.canScrollForward,
            jump = { jump(last) },
            scrubber = { if (!chat.finding) TurnScrubber(source, entries.size) { jump(it.index) } },
            overlay = {
                if (chat.finding) {
                    ThreadFindStepButtons(
                        session = findSession,
                        modifier = Modifier.align(Alignment.BottomEnd).padding(12.dp),
                    )
                }
            },
        ) {
            items(entries, key = { it.id }) { entry ->
                when (entry) {
                    is TranscriptEntry.Message -> {
                        val message = entry.item
                        FoundMessage(highlight?.takeIf { it.target.row.id == entry.id }) {
                            if (message.kind == ItemKind.Question) {
                                Column(Modifier.testTag("answered-${message.id}")) {
                                    SampleQuestion(message) {}
                                }
                            } else {
                                val display =
                                    if (message.id == "spike-5")
                                        CodeDisplay(
                                            id == "code-wrap" || id == "code-expanded",
                                            id == "code-expanded",
                                        )
                                    else CodeDisplay()
                                CompositionLocalProvider(LocalCodeDisplay provides display) {
                                    TextMessage(
                                        message,
                                        null,
                                        TurnPlace(
                                            conclusion = entry.id in conclusions,
                                            footer = turnTotals[entry.id]?.label,
                                        ),
                                        chat.showTimes,
                                        onQuote = { text, header ->
                                            chat.draft = appendQuote(chat.draft, text, header)
                                            chat.finding = false
                                            if (chat.request != null) chat.minimized = true
                                            scope.launch {
                                                withFrameNanos {}
                                                if (chat.request == null || chat.minimized)
                                                    focus.requestFocus()
                                            }
                                        },
                                        onOpenThread = { open("threads") },
                                        recorded = {
                                            RecordedReply(message.id, message.recordedQuestions)
                                        },
                                        onCut = {},
                                    )
                                }
                            }
                        }
                    }
                    is TranscriptEntry.Work -> {
                        val activity =
                            workActivities[entry.id] ?: TurnReading.WorkActivity(emptyList())
                        val members = activity.items
                        val expanded = chat.expanded == entry.id
                        val details = { chat.details = entry.id }
                        val toggle = { chat.expanded = if (expanded) null else entry.id }
                        WorkGroup(
                            entry.id,
                            activity,
                            entry.running && chat.thread.isRunning,
                            expanded,
                            toggle,
                            { step ->
                                chat.inspectedStep = step
                                details()
                            },
                        ) { expansion ->
                            InlineWorkContent(
                                expansion,
                                members.map { WorkRow.Step(it) },
                                members.size,
                                details,
                                retry = {},
                                tool = { step, initial ->
                                    ToolDetailContent(
                                        sample.key,
                                        step,
                                        expansion,
                                        initiallyExpanded = initial,
                                        cancel = { SampleCancelCall(chat, step) },
                                        readMore = { _, _, _ -> },
                                    )
                                },
                                readFullText = { it.text },
                            )
                        }
                    }
                }
            }
            items(chat.queued, key = { it.id }) { message ->
                val edit = chat.editing
                if (edit != null && edit.id == message.id) {
                    QueuedEditorContent(
                        message,
                        edit.prompt,
                        enabled = true,
                        ready = true,
                        saving = false,
                        unsaved = false,
                        onEdit = { chat.editing = edit.copy(prompt = it) },
                        onCancel = { chat.editing = null },
                        onSave = {
                            chat.queued =
                                chat.queued.map {
                                    if (it.id == edit.id) edit.copy(prompt = edit.prompt.trim())
                                    else it
                                }
                            chat.editing = null
                        },
                        problem = {},
                    )
                } else
                    QueuedBubbleContent(
                        message,
                        enabled = true,
                        change = null,
                        onChange = { action ->
                            chat.queued = chat.queued - message
                            if (action == QueuedChange.Sending)
                                chat.append(message.prompt, files = message.attachments.orEmpty())
                        },
                        onEdit = { chat.editing = message },
                    )
            }
            items(chat.pending, key = { it.id }) {
                UserBubble(
                    it.prompt,
                    stringResource(R.string.conversation_waiting_to_send),
                    it.attachments.orEmpty(),
                )
            }
            item {}
        }
    }
    val work =
        entries.filterIsInstance<TranscriptEntry.Work>().firstOrNull { it.id == chat.details }
    if (work != null) {
        val members = chat.items.filter { work.contains(it.id) }
        val expandedCall = chat.inspectedStep ?: if (id == "work-expanded") "spike-3" else null
        WorkSheetContent(
            members,
            members.map { WorkRow.Step(it) },
            work,
            work.running,
            onDismiss = {
                chat.details = null
                chat.inspectedStep = null
            },
            retry = {},
            savedAnchor = expandedCall,
            onAnchor = {},
        ) { item ->
            if (item.tool != null) {
                ToolDetailContent(
                    sample.key,
                    item,
                    initiallyExpanded = item.id == expandedCall,
                    cancel = { SampleCancelCall(chat, item) },
                    readMore = { _, _, _ -> },
                )
            } else Note(item.shownText)
        }
    }
}

@Composable
private fun SampleCancelCall(chat: SampleChat, item: Item) {
    if (!item.canCancelTool(chat.thread.runningTools)) return
    HostActionButton(
        stringResource(R.string.conversation_cancel_tool),
        stringResource(R.string.conversation_cancelling),
        "cancel-tool-${item.id}",
        enabled = true,
    ) {
        chat.items =
            chat.items.map { if (it.id == item.id) it.copy(state = ItemState.Complete) else it }
        true
    }
}

@Composable
private fun ChatComposer(chat: SampleChat, focus: FocusRequester) {
    val manager = LocalFocusManager.current
    val thread = chat.thread
    val question = chat.request?.singleQuestion
    if (question != null && !chat.minimized) {
        AnswerComposer(
            question,
            chat.answers.draft,
            chat.online,
            onChange = { text ->
                chat.answers.change(question.id) { it.copy(text = text, skipped = null) }
            },
            onSend = {
                chat.answer(chat.answers.draft.answers.getValue(question.id))
                manager.clearFocus()
            },
        )
        return
    }
    val text = chat.draft
    val canAttach = chat.sample.capabilities.attachments == true
    val canSend = text.isNotBlank() || chat.attachments.isNotEmpty()
    val attacher =
        Attacher(
            error =
                if (chat.pasteFailed) stringResource(R.string.attach_paste_unavailable) else null,
            initiallyOpen = chat.id == "attach",
            hasImage = { true },
        ) { source ->
            if (source == AttachmentSource.Paste && !chat.pasteFailed) {
                chat.pasteFailed = true
            } else {
                val file = if (source == AttachmentSource.Files) reviewNotes else samplePastedImage
                chat.attachments = (chat.attachments + file).distinctBy { it.path }
                chat.pasteFailed = false
            }
        }
    fun send(queue: Boolean) {
        chat.send(queue)
        manager.clearFocus()
    }
    val voice =
        if (chat.id.startsWith("dictation")) {
            val now = LocalDisplayTime.current ?: 0L
            remember(chat) {
                SampleDictation(chat.id, now) { words ->
                    chat.draft =
                        listOf(chat.draft, words).filter { it.isNotBlank() }.joinToString(" ")
                }
            }
        } else null
    ConversationComposer(
        text = text,
        onChange = { chat.draft = it },
        writtenAnswer = false,
        editable = true,
        canSend = canSend,
        onSend = { send(false) },
        stop = ActionFeedback.Ready.takeIf { thread.isRunning },
        canStop = true,
        onStop = { chat.stop(false) },
        attacher = attacher.takeIf { canAttach },
        canAttach = chat.online,
        modelLabel =
            composerModelLabel(
                thread.model,
                thread.effort,
                thread.chosenWindow,
                stringResource(R.string.conversation_model_default),
            ),
        canChooseModel = chat.online,
        onChooseModel = { chat.overlay = Overlay.Model },
        modelPickerOpen = chat.overlay == Overlay.Model,
        dictation = voice,
        onQueueAfterTurn = if (thread.isRunning) ({ send(true) }) else null,
        sendOptionsOpen = chat.id == "send-options",
        composerFocus = focus,
        onFocusChange = {
            if (it && chat.request != null && !chat.minimized) chat.minimized = true
        },
        attachments = {
            ComposerAttachments(chat.attachments, attacher) {
                chat.attachments = chat.attachments - it
            }
        },
    )
    if (chat.id == "composer") LaunchedEffect(focus) { focus.requestFocus() }
}

@Composable
private fun ChatOverlay(chat: SampleChat, computer: String) {
    val open = LocalOpenScene.current
    val dismiss = { chat.overlay = null }
    when (chat.overlay) {
        Overlay.Model ->
            SampleModelPicker(
                initial = null,
                onDismiss = dismiss,
                thread = chat.thread,
                selection =
                    if (chat.id == "model-choice") ModelSettings("sample-fast", "medium", null)
                    else null,
                query = if (chat.id == "model-none") "cobalt" else "",
            ) {
                chat.thread =
                    chat.thread.copy(
                        model = it.model,
                        effort = it.effort,
                        contextWindow = it.contextWindow,
                    )
            }
        Overlay.FilePreview ->
            AttachmentPreviewSheet(
                runNotes,
                ShownFilePreview.Text(runNotesText, null),
                loading = false,
                failed = null,
                onDismiss = dismiss,
            )
        Overlay.ForceStop -> ForceStopDialog(dismiss) { chat.stop(true) }
        Overlay.Rename ->
            RenameThreadForm(chat.sample.key, chat.thread.title, true, dismiss) {
                chat.thread = chat.thread.copy(title = it)
                true
            }
        Overlay.Offline ->
            OfflineSheetContent(
                computer,
                null,
                LocalDisplayTime.current ?: 0L,
                true,
                null,
                chat::reconnect,
                dismiss,
                onSettings = { open("settings-offline") },
            )
        null -> Unit
    }
}
