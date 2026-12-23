package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.ActionFeedback
import ai.river.pilot.kit.Answer
import ai.river.pilot.kit.ApprovalKey
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.MarkdownBlock
import ai.river.pilot.kit.MarkdownParser
import ai.river.pilot.kit.Question
import ai.river.pilot.kit.QuestionDraft
import ai.river.pilot.kit.QuestionDrafts
import ai.river.pilot.kit.SnoozePreset
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.ThreadStore
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowLeft
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableIntState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle

private val requestSurface: Color
    @Composable get() = lerp(ConversationColors.panel, RiverPilotPalette.needsYou, 0.14f)

@Composable
internal fun RequestPanel(question: Boolean, content: @Composable () -> Unit) {
    val shape = RoundedCornerShape(18.dp)
    Column(
        Modifier.padding(horizontal = 12.dp)
            .fillMaxWidth()
            .then(if (question) Modifier.testTag("docked-question") else Modifier)
            .clip(shape)
            .background(requestSurface)
            .border(1.dp, RiverPilotPalette.needsYou.copy(alpha = 0.5f), shape)
    ) {
        content()
    }
}

internal fun requestPreviewLine(item: Item): String? {
    val firstLine =
        (item.request?.questions?.firstOrNull()?.question ?: item.text)
            .lineSequence()
            .firstOrNull { it.isNotBlank() }
            ?.trim() ?: return null
    return if (item.kind == ItemKind.Approval) firstLine
    else
        when (val first = MarkdownParser.blocks(firstLine).firstOrNull()) {
            is MarkdownBlock.Paragraph -> MarkdownParser.plain(first.inline)
            is MarkdownBlock.Heading -> MarkdownParser.plain(first.inline)
            else -> firstLine
        }
}

@Composable
internal fun RequestToggle(
    item: Item,
    index: Int,
    count: Int,
    minimized: Boolean,
    onStep: (Int) -> Unit,
    onToggle: () -> Unit,
) {
    val label =
        stringResource(if (minimized) R.string.request_reopen else R.string.request_minimize)
    val title =
        stringResource(
            if (item.kind == ItemKind.Question) R.string.question_waiting
            else R.string.approval_heading
        )
    val summary = remember(item, minimized) { if (minimized) requestPreviewLine(item) else null }
    val dragThresholdPx = with(LocalDensity.current) { 24.dp.toPx() }
    val currentOnToggle by rememberUpdatedState(onToggle)
    val currentMinimized by rememberUpdatedState(minimized)
    Row(
        Modifier.fillMaxWidth()
            .pointerInput(dragThresholdPx) {
                var dragY = 0f
                detectVerticalDragGestures(
                    onDragStart = { dragY = 0f },
                    onVerticalDrag = { _, dragAmount -> dragY += dragAmount },
                    onDragEnd = {
                        if (!currentMinimized && dragY > dragThresholdPx) currentOnToggle()
                        else if (currentMinimized && dragY < -dragThresholdPx) currentOnToggle()
                    },
                )
            }
            .clickable(role = Role.Button, onClickLabel = label, onClick = onToggle)
            .heightIn(min = if (minimized) RiverPilotMetrics.touchTarget else 60.dp)
            .padding(horizontal = if (minimized) 12.dp else 16.dp)
            .testTag("request-toggle-${item.id}"),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        StateMark(ThreadMark.Waiting)
        Text(
            if (summary != null && item.kind == ItemKind.Approval)
                stringResource(R.string.request_approval_preview, summary)
            else summary?.takeIf { it.isNotBlank() } ?: title,
            Modifier.weight(1f).semantics { heading() },
            style = MaterialTheme.typography.titleSmall,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        if (count > 1) {
            if (!minimized)
                IconButton(onClick = { onStep((index - 1 + count) % count) }) {
                    Icon(
                        Icons.AutoMirrored.Filled.KeyboardArrowLeft,
                        stringResource(R.string.request_previous),
                    )
                }
            Text(
                stringResource(R.string.request_count, index + 1, count),
                style = MaterialTheme.typography.labelMedium,
            )
            if (!minimized)
                IconButton(onClick = { onStep((index + 1) % count) }) {
                    Icon(
                        Icons.AutoMirrored.Filled.KeyboardArrowRight,
                        stringResource(R.string.request_next),
                    )
                }
        }
        Icon(
            if (minimized) Icons.Default.KeyboardArrowUp else Icons.Default.KeyboardArrowDown,
            label,
            modifier =
                if (minimized) Modifier
                else
                    Modifier.size(30.dp)
                        .background(RiverPilotPalette.page.copy(alpha = 0.65f), CircleShape)
                        .border(0.5.dp, RiverPilotPalette.border, CircleShape)
                        .padding(5.dp),
            tint = RiverPilotPalette.muted,
        )
    }
}

internal val Item.singleQuestion: Question?
    get() =
        if (kind == ItemKind.Question && isPendingRequest) request?.questions?.singleOrNull()
        else null

// Options, the keyboard and dictation can all edit the same answer before the next frame.
internal fun QuestionDrafts.editAnswer(
    host: String,
    item: Item,
    id: String,
    change: (Answer) -> Answer,
) {
    val draft = drafts.value[key(host, item)]
    if (draft?.sending != true) set(host, item, id, change(draft?.answers?.get(id) ?: Answer()))
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun QuestionCard(
    item: Item,
    hostId: String,
    store: ThreadStore,
    drafts: QuestionDrafts,
    docked: Boolean = false,
    dictatingAnswer: Boolean = false,
    answerFocused: Boolean = false,
    stillTargeted: () -> Boolean = { true },
    onSnooze: ((SnoozePreset) -> Unit)? = null,
) {
    val key = ThreadKey(hostId, item.threadId)
    val host by
        remember(store, hostId) { store.observeHost(hostId) }
            .collectAsStateWithLifecycle(store.host(hostId))
    val all by drafts.drafts.collectAsStateWithLifecycle()
    // The draft lives in `drafts`, not here: this card leaves composition when it scrolls away.
    val draft = all[drafts.key(hostId, item)] ?: QuestionDraft()
    // Back hides the keyboard without necessarily clearing focus on Android.
    val question = item.singleQuestion
    if (answerFocused && question != null && WindowInsets.isImeVisible) {
        val focus = LocalFocusManager.current
        val selected = draft.answers[question.id]?.selected.orEmpty()
        Column(Modifier.padding(horizontal = 16.dp).padding(bottom = 10.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    remember(item) { requestPreviewLine(item) } ?: question.question,
                    Modifier.weight(1f),
                    style = MaterialTheme.typography.bodySmall,
                    color = RiverPilotPalette.muted,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
                OutlinedButton(
                    onClick = { focus.clearFocus() },
                    modifier = Modifier.testTag("answer-options"),
                ) {
                    Text(stringResource(R.string.question_options))
                }
            }
            if (selected.isNotEmpty())
                Text(
                    selected.joinToString(" · "),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = MaterialTheme.typography.labelMedium,
                )
            if (draft.error != null)
                Text(
                    stringResource(R.string.question_send_failed),
                    color = MaterialTheme.colorScheme.error,
                )
        }
        return
    }
    val connection by store.connection.collectAsStateWithLifecycle()
    QuestionContent(
        item,
        draft,
        online = connection == ConnectionState.Open && host?.hasCurrentSnapshot == true,
        allowSkip = host?.questionBatches == true,
        placement = if (docked) QuestionPlacement.Docked else QuestionPlacement.Inline,
        dictatingAnswer = dictatingAnswer,
        onChange = { id, change ->
            if (stillTargeted()) drafts.editAnswer(hostId, item, id, change)
        },
        onAnswer = { if (stillTargeted()) drafts.answer(hostId, item) },
        onDismiss =
            if (host?.questionDismiss == true)
                ({ if (stillTargeted()) drafts.dismiss(hostId, item) })
            else null,
        onSnooze = onSnooze?.let { snooze -> { preset -> if (stillTargeted()) snooze(preset) } },
        onExplain = { id, prompt -> if (stillTargeted()) drafts.explain(hostId, item, id, prompt) },
        explanation = { request ->
            val pending by
                remember(store, key) { store.observePending(key) }
                    .collectAsStateWithLifecycle(
                        remember(store, key) { store.pending.value[key].orEmpty() }
                    )
            val send = pending.firstOrNull { it.id == request }
            Note(
                stringResource(
                    when {
                        send == null -> R.string.question_explain_sent
                        send.error != null -> R.string.question_explain_retry
                        else -> R.string.question_explain_pending
                    }
                )
            )
        },
        history = { RecordedHistory(item, hostId, store) { shown, _ -> RecordedQuestion(shown) } },
    )
}

@Composable
internal fun RecordedQuestion(item: Item) {
    for (question in item.request?.questions.orEmpty()) {
        MarkdownView(question.question)
        question.answer?.let { Note(it.localizedLabel()) }
    }
}

internal enum class QuestionPlacement {
    Inline,
    Docked,
    Sheet,
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun QuestionContent(
    item: Item,
    draft: QuestionDraft,
    online: Boolean,
    allowSkip: Boolean,
    placement: QuestionPlacement,
    dictatingAnswer: Boolean,
    onChange: (String, (Answer) -> Answer) -> Unit,
    onAnswer: () -> Unit,
    onDismiss: (() -> Unit)?,
    onExplain: (String, String) -> Unit,
    explanation: @Composable (String) -> Unit,
    history: @Composable () -> Unit,
    onSnooze: ((SnoozePreset) -> Unit)? = null,
    stepState: MutableIntState = rememberSaveable(item.id) { mutableIntStateOf(0) },
    initiallyReading: Boolean = false,
    scrollActions: Boolean = false,
) {
    val docked = placement == QuestionPlacement.Docked
    val sending = draft.sending
    val questions = item.request?.questions.orEmpty()
    fun settled(id: String): Boolean =
        draft.answers[id]?.let { it.isComplete || it.skipped == true } == true
    val complete = questions.isNotEmpty() && questions.all { settled(it.id) }
    var step by stepState
    val shown = step.coerceAtMost(questions.lastIndex)
    val current = questions.getOrNull(shown)
    var reading by rememberSaveable(item.id) { mutableStateOf(initiallyReading) }
    if (reading && docked && item.state == ItemState.Pending) {
        PilotSheet(onDismiss = { reading = false }, locked = sending) {
            Column(Modifier.fillMaxWidth().imePadding().testTag("expanded-question")) {
                SheetHeader(
                    stringResource(R.string.needs_kind_question),
                    onNavigate = { reading = false },
                    enabled = !sending,
                    navigationModifier = Modifier.testTag("close-question-sheet"),
                )
                BoxWithConstraints {
                    QuestionContent(
                        item,
                        draft,
                        online,
                        allowSkip,
                        QuestionPlacement.Sheet,
                        dictatingAnswer,
                        onChange,
                        onAnswer,
                        onDismiss,
                        onExplain,
                        explanation,
                        history,
                        onSnooze = onSnooze,
                        stepState = stepState,
                        // On short screens the wrapped actions can otherwise take the entire
                        // viewport.
                        scrollActions = maxHeight < 400.dp * LocalDensity.current.fontScale,
                    )
                }
            }
        }
    }

    val surface = RiverPilotPalette.card
    val shape = RoundedCornerShape(22.dp)
    val sheet = placement == QuestionPlacement.Sheet
    val cardModifier =
        Modifier.fillMaxWidth()
            .then(
                if (scrollActions)
                    Modifier.verticalScroll(
                        androidx.compose.runtime.key(current?.id) { rememberScrollState() }
                    )
                else Modifier
            )
            .then(
                if (docked) Modifier.padding(horizontal = 16.dp).padding(bottom = 12.dp)
                else if (sheet)
                    Modifier.padding(horizontal = RiverPilotMetrics.pageMargin, vertical = 8.dp)
                else
                    Modifier.clip(shape)
                        .background(surface)
                        .border(0.5.dp, RiverPilotPalette.border, shape)
                        .padding(14.dp)
            )
    Column(cardModifier, verticalArrangement = Arrangement.spacedBy(if (docked) 6.dp else 8.dp)) {
        if (item.state != ItemState.Pending) {
            if (item.from != null) Note(stringResource(R.string.question_answered_for_you))
            if (item.request?.dismissed == true) Note(stringResource(R.string.question_unanswered))
            history()
            return@Column
        }
        if (current == null) return@Column
        if (questions.size > 1) {
            QuestionProgress(questions, draft.answers, shown, enabled = !sending) { step = it }
        }
        val question = current
        androidx.compose.runtime.key(question.id) {
            // The keyboard opens under the answer field. The question it answers, with its options,
            // is brought into view with the field, so the reader sees what they are answering. The
            // field is brought last: when the question is taller than the space above the keyboard,
            // the field stays in view and the question's beginning gives way.
            val whole = remember(question.id) { BringIntoViewRequester() }
            val field = remember(question.id) { BringIntoViewRequester() }
            var writing by remember(question.id) { mutableStateOf(false) }
            val keyboard = WindowInsets.isImeVisible
            LaunchedEffect(writing, keyboard, scrollActions) {
                if (!writing) return@LaunchedEffect
                whole.bringIntoView()
                field.bringIntoView()
            }
            val body =
                if (placement == QuestionPlacement.Inline || scrollActions) Modifier
                else Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState())
            Column(
                body.fillMaxWidth().bringIntoViewRequester(whole),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                val answer = draft.answers[question.id] ?: Answer()
                val multiple = question.multiple == true
                if (docked)
                    DockedQuestionPrompt(question.question, requestSurface) { reading = true }
                else MarkdownView(question.question)
                val request = draft.explanations[question.id]
                if (request != null) explanation(request)
                val options = question.options.orEmpty()
                if (options.isNotEmpty() && multiple)
                    Note(stringResource(R.string.question_select_multiple))
                AnswerGroup(sheet) {
                    if (options.isNotEmpty()) {
                        Column(if (multiple) Modifier else Modifier.selectableGroup()) {
                            options.forEachIndexed { index, option ->
                                if (index > 0 && sheet) SettingsDivider()
                                else if (index > 0)
                                    HorizontalDivider(
                                        modifier = Modifier.padding(start = 32.dp),
                                        thickness = 0.5.dp,
                                        color = RiverPilotPalette.border,
                                    )
                                val selected = option in answer.selected
                                val choose = {
                                    onChange(question.id) { current ->
                                        val next =
                                            when {
                                                option in current.selected ->
                                                    current.selected - option
                                                multiple -> current.selected + option
                                                else -> listOf(option)
                                            }
                                        current.copy(selected = next, skipped = null)
                                    }
                                }
                                val action =
                                    if (multiple)
                                        Modifier.toggleable(selected, !sending, Role.Checkbox) {
                                            choose()
                                        }
                                    else
                                        Modifier.selectable(
                                            selected,
                                            !sending,
                                            Role.RadioButton,
                                            onClick = choose,
                                        )
                                Row(
                                    Modifier.fillMaxWidth()
                                        .then(action)
                                        .heightIn(min = RiverPilotMetrics.touchTarget)
                                        .testTag("option-$option")
                                        .padding(
                                            horizontal = if (sheet) 16.dp else 0.dp,
                                            vertical = 8.dp,
                                        ),
                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    if (!sheet) {
                                        if (multiple)
                                            Checkbox(
                                                selected,
                                                onCheckedChange = null,
                                                enabled = !sending,
                                            )
                                        else
                                            RadioButton(
                                                selected,
                                                onClick = null,
                                                enabled = !sending,
                                            )
                                    }
                                    val ink =
                                        if (sending) RiverPilotPalette.muted
                                        else RiverPilotPalette.ink
                                    Text(
                                        option,
                                        modifier = if (sheet) Modifier.weight(1f) else Modifier,
                                        style = MaterialTheme.typography.bodyMedium,
                                        color = ink,
                                    )
                                    if (sheet && selected)
                                        Icon(Icons.Filled.Check, null, tint = ink)
                                }
                            }
                        }
                    }
                    if (docked && item.singleQuestion != null) return@AnswerGroup
                    if (options.isNotEmpty()) {
                        if (sheet) SettingsDivider()
                        else if (docked)
                            HorizontalDivider(
                                modifier = Modifier.padding(start = 32.dp),
                                thickness = 0.5.dp,
                                color = RiverPilotPalette.border,
                            )
                    }
                    val label =
                        stringResource(
                            if (options.isEmpty()) R.string.question_input
                            else R.string.question_write_answer
                        )
                    BasicTextField(
                        value = answer.text,
                        onValueChange = { text ->
                            onChange(question.id) { it.copy(text = text, skipped = null) }
                        },
                        enabled = !sending,
                        maxLines = 5,
                        textStyle =
                            MaterialTheme.typography.bodyMedium.copy(
                                color = RiverPilotPalette.primaryText
                            ),
                        cursorBrush = SolidColor(RiverPilotPalette.ink),
                        modifier =
                            Modifier.fillMaxWidth()
                                .bringIntoViewRequester(field)
                                .onFocusChanged { writing = it.isFocused }
                                .testTag("answer-text-${question.id}")
                                .semantics { contentDescription = label },
                        decorationBox = { editor ->
                            Row(
                                Modifier.fillMaxWidth()
                                    .heightIn(min = RiverPilotMetrics.touchTarget)
                                    .padding(horizontal = if (sheet) 16.dp else 0.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(12.dp),
                            ) {
                                Icon(
                                    Icons.Filled.Edit,
                                    null,
                                    Modifier.size(20.dp).padding(2.dp),
                                    tint = RiverPilotPalette.subtle,
                                )
                                Box(Modifier.weight(1f).padding(vertical = 8.dp)) {
                                    if (answer.text.isEmpty())
                                        Text(
                                            label,
                                            style = MaterialTheme.typography.bodyMedium,
                                            color = RiverPilotPalette.muted,
                                        )
                                    editor()
                                }
                            }
                        },
                    )
                }
            }
        }
        if (draft.error != null)
            Text(
                stringResource(R.string.question_send_failed),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.error,
            )
        val compact = docked && item.singleQuestion != null
        FlowRow(
            Modifier.fillMaxWidth(),
            horizontalArrangement = if (compact) Arrangement.End else Arrangement.SpaceBetween,
            itemVerticalAlignment = Alignment.CenterVertically,
        ) {
            val last = shown == questions.lastIndex
            val prompt = stringResource(R.string.question_explain_prompt, question.question)
            val actionSize =
                if (compact) Modifier.widthIn(min = RiverPilotMetrics.touchTarget) else Modifier
            val actionPadding =
                if (compact) PaddingValues(horizontal = 4.dp)
                else ButtonDefaults.TextButtonContentPadding
            val actionColors =
                ButtonDefaults.textButtonColors(
                    contentColor =
                        if (compact) RiverPilotPalette.muted else MaterialTheme.colorScheme.primary
                )
            if (allowSkip) {
                TextButton(
                    onClick = {
                        onChange(question.id) { Answer(skipped = true) }
                        val next =
                            questions.indexOfFirst { it.id != question.id && !settled(it.id) }
                        if (next < 0) onAnswer() else step = next
                    },
                    enabled = online && !sending && !dictatingAnswer,
                    modifier = actionSize.testTag("skip"),
                    contentPadding = actionPadding,
                    colors = actionColors,
                ) {
                    Text(stringResource(R.string.question_skip))
                }
            }
            TextButton(
                onClick = { onExplain(question.id, prompt) },
                enabled = online && !sending && question.id !in draft.explanations,
                modifier = actionSize.testTag("explain"),
                contentPadding = actionPadding,
                colors = actionColors,
            ) {
                Text(stringResource(R.string.question_explain))
            }
            if (!compact && onSnooze != null)
                androidx.compose.runtime.key(item.id, question.id) {
                    var menu by remember { mutableStateOf(false) }
                    PilotMenu(
                        menu,
                        { menu = false },
                        width = 220.dp,
                        button = {
                            TextButton(
                                { menu = true },
                                Modifier.testTag("snooze"),
                                enabled = !sending,
                            ) {
                                Text(stringResource(R.string.question_snooze))
                            }
                        },
                    ) {
                        fun snooze(preset: SnoozePreset) {
                            menu = false
                            onSnooze(preset)
                        }
                        PilotMenuItem(
                            null,
                            stringResource(R.string.question_snooze_1h),
                            Modifier.testTag("snooze-1h"),
                            enabled = !sending,
                        ) {
                            snooze(SnoozePreset.OneHour)
                        }
                        PilotMenuItem(
                            null,
                            stringResource(R.string.question_snooze_3h),
                            Modifier.testTag("snooze-3h"),
                            enabled = !sending,
                        ) {
                            snooze(SnoozePreset.ThreeHours)
                        }
                        PilotMenuItem(
                            null,
                            stringResource(R.string.question_snooze_tomorrow),
                            Modifier.testTag("snooze-tomorrow"),
                            enabled = !sending,
                        ) {
                            snooze(SnoozePreset.TomorrowMorning)
                        }
                    }
                }
            if (compact) Spacer(Modifier.weight(1f))
            else if (onDismiss != null) {
                TextButton(
                    onClick = onDismiss,
                    enabled = online && !sending && !dictatingAnswer,
                    modifier = Modifier.testTag("dismiss"),
                ) {
                    Text(stringResource(R.string.question_dismiss))
                }
            }
            val canAnswer =
                online &&
                    !sending &&
                    !dictatingAnswer &&
                    (if (last) complete else settled(question.id))
            Button(
                onClick = { if (last) onAnswer() else step++ },
                enabled = canAnswer,
                modifier =
                    (if (sheet)
                            Modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget)
                        else if (compact) Modifier.widthIn(min = 108.dp).heightIn(min = 44.dp)
                        else Modifier.widthIn(min = 112.dp))
                        .testTag(if (last) "answer" else "next"),
                colors =
                    ButtonDefaults.buttonColors(
                        containerColor =
                            if (compact) RiverPilotPalette.needsYou
                            else MaterialTheme.colorScheme.primary,
                        contentColor =
                            if (compact) RiverPilotPalette.needsYouInk
                            else MaterialTheme.colorScheme.onPrimary,
                        disabledContainerColor = Color.Transparent,
                        disabledContentColor = RiverPilotPalette.muted,
                    ),
                border = if (canAnswer) null else BorderStroke(1.dp, RiverPilotPalette.quiet),
            ) {
                Text(
                    stringResource(
                        if (sending) R.string.request_sending
                        else if (last) R.string.question_answer else R.string.question_next
                    )
                )
            }
        }
    }
}

@Composable
private fun AnswerGroup(sheet: Boolean, content: @Composable () -> Unit) {
    if (sheet) SheetGroup { content() } else content()
}

@Composable
private fun DockedQuestionPrompt(text: String, background: Color, onExpand: () -> Unit) {
    val limit = 96.dp
    val limitPx = with(LocalDensity.current) { limit.roundToPx() }
    var clipped by remember(text, limitPx) { mutableStateOf(false) }
    Box(Modifier.fillMaxWidth().heightIn(max = limit).clipToBounds()) {
        MarkdownView(
            text,
            Modifier.wrapContentHeight(Alignment.Top, unbounded = true).onSizeChanged {
                clipped = it.height > limitPx
            },
        )
        if (clipped)
            Box(
                Modifier.align(Alignment.BottomCenter)
                    .fillMaxWidth()
                    .height(18.dp)
                    .background(Brush.verticalGradient(listOf(Color.Transparent, background)))
            )
    }
    if (clipped)
        Text(
            stringResource(R.string.question_read_full),
            Modifier.clickable(role = Role.Button, onClick = onExpand)
                .padding(vertical = 4.dp)
                .testTag("read-question"),
            style = MaterialTheme.typography.titleSmall,
            color = MaterialTheme.colorScheme.primary,
        )
}

@Composable
fun ApprovalCard(preview: Item, hostId: String, store: ThreadStore, docked: Boolean = false) {
    val hostState by
        remember(store, hostId) { store.observeHost(hostId) }
            .collectAsStateWithLifecycle(store.host(hostId))
    val host = hostState
    val connection by store.connection.collectAsStateWithLifecycle()
    val key = ApprovalKey.from(hostId, preview)
    val item = reviewedApproval(store, preview, key.thread)
    if (
        item.state != ItemState.Pending ||
            (host?.hasCurrentSnapshot == true && !key.isPendingOn(host))
    ) {
        Note(item.text)
        return
    }

    val decisions by store.approvals.pending.collectAsStateWithLifecycle()
    val failures by store.cutFailures.collectAsStateWithLifecycle()
    val decision = decisions[key]
    val feedback = decision?.feedback ?: ActionFeedback.Ready
    val online = connection == ConnectionState.Open && host?.hasCurrentSnapshot == true
    // Allow only what is shown in full: a request whose text a row cut short waits for the rest.
    val wait = ApprovalWait.of(item, item.id in failures)
    ApprovalContent(
        item,
        host?.name ?: hostId,
        docked,
        online,
        feedback,
        decision?.allow,
        onRespond = { store.approvals.respond(key, it) },
        waitNote = if (wait == null) null else ({ ApprovalWaitNote(wait, item, hostId, store) }),
    )
}

@Composable
internal fun ApprovalContent(
    item: Item,
    computer: String,
    docked: Boolean,
    online: Boolean,
    feedback: ActionFeedback,
    submitted: Boolean?,
    onRespond: (Boolean) -> Unit,
    waitNote: (@Composable () -> Unit)?,
) {
    val sending = stringResource(R.string.request_sending)
    val allow = stringResource(R.string.approval_allow)
    val deny = stringResource(R.string.approval_deny)
    val shape = RoundedCornerShape(22.dp)
    Column(
        if (docked) Modifier.fillMaxWidth().padding(horizontal = 14.dp).padding(bottom = 12.dp)
        else
            Modifier.fillMaxWidth()
                .clip(shape)
                .background(requestSurface)
                .border(1.dp, RiverPilotPalette.needsYou.copy(alpha = 0.5f), shape)
                .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (!docked)
            Text(
                stringResource(R.string.approval_heading),
                Modifier.semantics { heading() },
                style = MaterialTheme.typography.titleMedium,
                color = RiverPilotPalette.primaryText,
            )
        // The computer it would run on, always: two computers can hold the same request.
        Text(
            stringResource(R.string.approval_on_computer, computer),
            Modifier.testTag("approval-computer-${item.id}"),
            style = MaterialTheme.typography.labelLarge,
            color = RiverPilotPalette.ink,
        )
        SelectionContainer {
            Text(
                item.text,
                Modifier.fillMaxWidth()
                    .background(RiverPilotPalette.inset, RoundedCornerShape(10.dp))
                    .padding(12.dp),
                style = MaterialTheme.typography.bodyMedium,
                fontFamily = FontFamily.Monospace,
                color = RiverPilotPalette.primaryText,
            )
        }
        waitNote?.invoke()
        feedback.helpResource?.let { Note(stringResource(it)) }
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            OutlinedButton(
                onClick = { onRespond(false) },
                enabled = online && feedback.canSubmit,
                modifier = Modifier.weight(1f).testTag("deny"),
            ) {
                Text(if (submitted == false) feedback.title(deny, sending) else deny)
            }
            Button(
                onClick = { onRespond(true) },
                enabled = online && feedback.canSubmit && item.textBytes == null,
                modifier = Modifier.weight(1f).testTag("approve"),
                colors =
                    ButtonDefaults.buttonColors(
                        containerColor = RiverPilotPalette.needsYou,
                        contentColor = RiverPilotPalette.needsYouInk,
                    ),
            ) {
                Text(if (submitted == true) feedback.title(allow, sending) else allow)
            }
        }
    }
}

/**
 * Why Allow waits: the request's text is cut short, so the card would ask to allow more than it
 * shows. Deny never waits.
 */
internal enum class ApprovalWait {
    /** The rest is on its way. */
    Loading,
    /** Reading the rest failed. */
    Failed,
    /** The rest is longer than the phone reads without being asked. */
    TooLong;

    companion object {
        fun of(item: Item, failed: Boolean): ApprovalWait? {
            val bytes = item.textBytes ?: return null
            return when {
                failed -> Failed
                bytes > ThreadStore.AUTO_TEXT_BYTES -> TooLong
                else -> Loading
            }
        }
    }
}

/** Never enable Allow on a preview, or on an older transcript's copy of a different request. */
@Composable
private fun reviewedApproval(store: ThreadStore, item: Item, key: ThreadKey): Item {
    if (item.textBytes == null) return item
    val transcript by
        remember(store, key) { store.observeTranscript(key) }
            .collectAsStateWithLifecycle(store.transcript(key))
    if (
        transcript.generation != store.host(key.host)?.syncGeneration ||
            transcript.error != null ||
            !transcript.loaded
    )
        return item
    return transcript.items.firstOrNull { full ->
        full.threadId == item.threadId &&
            full.id == item.id &&
            full.request?.id == item.request?.id &&
            full.kind == item.kind &&
            full.state == item.state &&
            full.rev == item.rev &&
            full.textBytes == null &&
            full.text.startsWith(item.text) &&
            full.text.toByteArray().size.toLong() == item.textBytes
    } ?: item
}

@Composable
private fun ApprovalWaitNote(wait: ApprovalWait, item: Item, hostId: String, store: ThreadStore) {
    val kilobytes = ((item.textBytes ?: 0L) + 1023) / 1024
    Column(Modifier.testTag("approval-wait-${item.id}")) {
        Note(
            when (wait) {
                ApprovalWait.Loading -> stringResource(R.string.approval_cut_loading)
                ApprovalWait.Failed -> stringResource(R.string.approval_cut_failed)
                ApprovalWait.TooLong -> stringResource(R.string.approval_cut_too_long, kilobytes)
            }
        )
        TextButton(
            onClick = {
                // A computer that serves turns reads the rest of a text on request. One that does
                // not has no such read: its whole text comes with a fresh snapshot and transcript,
                // asked for unless one is already on its way, so a second tap restarts nothing.
                val key = ThreadKey(hostId, item.threadId)
                val page = store.transcript(key)
                when {
                    store.host(hostId)?.turns != true -> store.refresh(key)
                    !page.loaded || page.error != null -> store.ensureTranscript(key)
                    else -> store.readCutTexts(key, asked = item.id)
                }
            },
            modifier = Modifier.testTag("approval-load-${item.id}"),
        ) {
            Text(
                stringResource(
                    if (wait == ApprovalWait.TooLong) R.string.approval_cut_load
                    else R.string.approval_cut_retry
                )
            )
        }
    }
}

internal val ActionFeedback.helpResource: Int?
    get() =
        when (this) {
            ActionFeedback.Ready -> null
            ActionFeedback.Unsent -> R.string.action_unsent
            ActionFeedback.Pending,
            ActionFeedback.Unknown -> R.string.action_waiting
            ActionFeedback.Unconfirmed -> R.string.action_unconfirmed
        }

@Composable
internal fun snoozedUntilLabel(untilMillis: Long, nowMillis: Long): String {
    val locale = LocalConfiguration.current.locales[0]
    val zone = ZoneId.systemDefault()
    val target = Instant.ofEpochMilli(untilMillis).atZone(zone)
    val today = Instant.ofEpochMilli(nowMillis).atZone(zone).toLocalDate()
    val formatter =
        if (target.toLocalDate() == LocalDate.from(today)) {
            DateTimeFormatter.ofLocalizedTime(FormatStyle.SHORT).withLocale(locale)
        } else {
            DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT)
                .withLocale(locale)
        }
    return stringResource(R.string.question_snoozed_until, formatter.format(target))
}

@Composable
internal fun SnoozedRequestsBar(count: Int, onClick: () -> Unit) {
    val shape = RoundedCornerShape(14.dp)
    Row(
        Modifier.padding(horizontal = 12.dp, vertical = 4.dp)
            .fillMaxWidth()
            .clip(shape)
            .background(RiverPilotPalette.inset)
            .border(0.5.dp, RiverPilotPalette.border, shape)
            .clickable(role = Role.Button, onClick = onClick)
            .heightIn(min = RiverPilotMetrics.touchTarget)
            .padding(horizontal = 14.dp)
            .testTag("snoozed-requests-bar"),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(
            pluralStringResource(R.plurals.question_snoozed_bar, count, count),
            style = MaterialTheme.typography.labelLarge,
            color = RiverPilotPalette.muted,
        )
        Text(
            stringResource(R.string.question_snoozed_show),
            style = MaterialTheme.typography.labelLarge,
            color = MaterialTheme.colorScheme.primary,
        )
    }
}

@Composable
internal fun SnoozedRequestsSheet(
    items: List<Pair<Item, Long>>,
    nowMillis: Long,
    onUnsnooze: (Item) -> Unit,
    onUnsnoozeAll: () -> Unit,
    onDismiss: () -> Unit,
) {
    PilotSheet(onDismiss = onDismiss) {
        Column(Modifier.fillMaxWidth().padding(bottom = 16.dp).testTag("snoozed-requests-sheet")) {
            SheetHeader(
                stringResource(R.string.question_snoozed_title),
                onNavigate = onDismiss,
                trailing =
                    if (items.size > 1) {
                        {
                            TextButton(
                                onClick = onUnsnoozeAll,
                                modifier = Modifier.testTag("unsnooze-all"),
                            ) {
                                Text(stringResource(R.string.question_unsnooze_all))
                            }
                        }
                    } else null,
            )
            Column(
                Modifier.fillMaxWidth()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = RiverPilotMetrics.pageMargin, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                for ((item, until) in items) {
                    val preview =
                        remember(item) {
                            requestPreviewLine(item)?.takeIf { it.isNotBlank() } ?: item.text
                        }
                    val shape = RoundedCornerShape(16.dp)
                    Row(
                        Modifier.fillMaxWidth()
                            .clip(shape)
                            .background(RiverPilotPalette.card)
                            .border(0.5.dp, RiverPilotPalette.border, shape)
                            .padding(start = 14.dp, end = 6.dp, top = 10.dp, bottom = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Column(
                            Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Text(
                                preview,
                                style = MaterialTheme.typography.titleSmall,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Text(
                                snoozedUntilLabel(until, nowMillis),
                                style = MaterialTheme.typography.bodySmall,
                                color = RiverPilotPalette.muted,
                            )
                        }
                        TextButton(
                            onClick = { onUnsnooze(item) },
                            modifier = Modifier.testTag("unsnooze-${item.id}"),
                        ) {
                            Text(stringResource(R.string.question_unsnooze))
                        }
                    }
                }
            }
        }
    }
}
