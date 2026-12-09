package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.ActionFeedback
import ai.river.pilot.kit.Answer
import ai.river.pilot.kit.ApprovalKey
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.QuestionDraft
import ai.river.pilot.kit.QuestionDrafts
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadMark
import ai.river.pilot.kit.ThreadStore
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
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
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.RadioButton
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableIntState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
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
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle

@Composable
fun QuestionCard(
    item: Item,
    hostId: String,
    store: ThreadStore,
    drafts: QuestionDrafts,
    docked: Boolean = false,
) {
    val step = rememberSaveable(item.id) { mutableIntStateOf(0) }
    QuestionContent(
        item,
        hostId,
        store,
        drafts,
        if (docked) QuestionPlacement.Docked else QuestionPlacement.Inline,
        step,
    )
}

private enum class QuestionPlacement {
    Inline,
    Docked,
    Sheet,
}

@OptIn(ExperimentalLayoutApi::class, ExperimentalMaterial3Api::class)
@Composable
private fun QuestionContent(
    item: Item,
    hostId: String,
    store: ThreadStore,
    drafts: QuestionDrafts,
    placement: QuestionPlacement,
    stepState: MutableIntState,
) {
    val docked = placement == QuestionPlacement.Docked
    val host by
        remember(store, hostId) { store.observeHost(hostId) }
            .collectAsStateWithLifecycle(store.host(hostId))
    val all by drafts.drafts.collectAsStateWithLifecycle()
    // The draft lives in `drafts`, not here: this card leaves composition when it scrolls away.
    val draft = all[drafts.key(hostId, item)] ?: QuestionDraft()
    val sending = draft.sending
    val questions = item.request?.questions.orEmpty()
    val connection by store.connection.collectAsStateWithLifecycle()
    val online = connection == ConnectionState.Open && host?.hasCurrentSnapshot == true
    fun settled(id: String): Boolean =
        draft.answers[id]?.let { it.isComplete || it.skipped == true } == true
    val complete = questions.isNotEmpty() && questions.all { settled(it.id) }
    var step by stepState
    val shown = step.coerceAtMost(questions.lastIndex)
    val current = questions.getOrNull(shown)
    var reading by rememberSaveable(item.id) { mutableStateOf(false) }
    if (reading && docked && item.state == ItemState.Pending) {
        ModalBottomSheet(
            onDismissRequest = { reading = false },
            sheetState =
                rememberBottomSheetState(
                    SheetValue.Hidden,
                    setOf(SheetValue.Hidden, SheetValue.Expanded),
                ),
            containerColor = RiverPilotPalette.page,
        ) {
            Column(
                Modifier.fillMaxWidth()
                    .imePadding()
                    .testTag("expanded-question")
            ) {
                Box(
                    Modifier.fillMaxWidth()
                        .heightIn(min = RiverPilotMetrics.touchTarget)
                        .padding(horizontal = 8.dp),
                ) {
                    Text(
                        stringResource(R.string.needs_kind_question),
                        Modifier.align(Alignment.Center)
                            .padding(horizontal = RiverPilotMetrics.touchTarget)
                            .semantics { heading() },
                        style = MaterialTheme.typography.titleMedium,
                    )
                    IconButton(
                        onClick = { reading = false },
                        modifier = Modifier.align(Alignment.CenterEnd).testTag("close-question-sheet"),
                    ) {
                        Icon(Icons.Filled.Close, stringResource(R.string.work_close))
                    }
                }
                QuestionContent(item, hostId, store, drafts, QuestionPlacement.Sheet, stepState)
            }
        }
    }

    val surface = RiverPilotPalette.card
    val background = if (docked) lerp(surface, RiverPilotPalette.needsYou, 0.14f) else surface
    val shape = RoundedCornerShape(22.dp)
    val sheet = placement == QuestionPlacement.Sheet
    val cardModifier =
        Modifier.fillMaxWidth()
            .then(if (docked) Modifier.testTag("docked-question") else Modifier)
            .then(
                if (sheet) Modifier.padding(horizontal = RiverPilotMetrics.pageMargin, vertical = 8.dp)
                else Modifier.clip(shape).background(background).border(0.5.dp, RiverPilotPalette.border, shape).padding(if (docked) 14.dp else 14.dp),
            )
    Column(
        cardModifier,
        verticalArrangement = Arrangement.spacedBy(if (docked) 6.dp else 8.dp),
    ) {
        if (item.state != ItemState.Pending) {
            if (item.from != null) Note(stringResource(R.string.question_answered_for_you))
            if (item.request?.dismissed == true) Note(stringResource(R.string.question_unanswered))
            RecordedHistory(item, hostId, store) { shown, _ ->
                for (question in shown.request?.questions.orEmpty()) {
                    MarkdownView(question.question)
                    question.answer?.let { Note(it.localizedLabel()) }
                }
            }
            return@Column
        }
        if (current == null) return@Column
        if (docked) {
            Row(
                Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                StateMark(ThreadMark.Waiting)
                Text(
                    stringResource(R.string.question_waiting),
                    style = MaterialTheme.typography.titleSmall,
                )
            }
        }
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
            LaunchedEffect(writing, keyboard) {
                if (!writing) return@LaunchedEffect
                whole.bringIntoView()
                field.bringIntoView()
            }
            val body =
                if (placement == QuestionPlacement.Inline) Modifier
                else Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState())
            Column(
                body.fillMaxWidth().bringIntoViewRequester(whole),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                val answer = draft.answers[question.id] ?: Answer()
                val multiple = question.multiple == true
                if (docked) DockedQuestionPrompt(question.question, background) { reading = true }
                else MarkdownView(question.question)
                val options = question.options.orEmpty()
                if (options.isNotEmpty()) {
                    if (multiple) Note(stringResource(R.string.question_select_multiple))
                    Column(if (multiple) Modifier else Modifier.selectableGroup()) {
                        options.forEachIndexed { index, option ->
                            if (index > 0)
                                HorizontalDivider(thickness = 0.5.dp, color = RiverPilotPalette.border)
                            val selected = option in answer.selected
                            val choose = {
                                val next =
                                    when {
                                        selected -> answer.selected - option
                                        multiple -> answer.selected + option
                                        else -> listOf(option)
                                    }
                                drafts.set(
                                    hostId,
                                    item,
                                    question.id,
                                    answer.copy(selected = next, skipped = null),
                                )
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
                                    .testTag("option-$option"),
                                horizontalArrangement = Arrangement.spacedBy(12.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                if (multiple)
                                    Checkbox(selected, onCheckedChange = null, enabled = !sending)
                                else RadioButton(selected, onClick = null, enabled = !sending)
                                Text(option, style = MaterialTheme.typography.bodyMedium)
                            }
                        }
                    }
                }
                if (!docked || questions.size > 1) {
                    val label =
                        stringResource(
                            if (options.isEmpty()) R.string.question_input
                            else R.string.question_write_answer
                        )
                    BasicTextField(
                        value = answer.text,
                        onValueChange = {
                            drafts.set(hostId, item, question.id, Answer(answer.selected, it))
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
                                Modifier.fillMaxWidth().heightIn(min = RiverPilotMetrics.touchTarget),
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
        FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            val last = shown == questions.lastIndex
            if (host?.questionBatches == true) {
                TextButton(
                    onClick = {
                        drafts.set(hostId, item, question.id, Answer(skipped = true))
                        val next =
                            questions.indexOfFirst { it.id != question.id && !settled(it.id) }
                        if (next < 0) drafts.answer(hostId, item) else step = next
                    },
                    enabled = online && !sending,
                    modifier = Modifier.testTag("skip"),
                ) {
                    Text(stringResource(R.string.question_skip))
                }
            }
            if (host?.questionDismiss == true) {
                TextButton(
                    onClick = { drafts.dismiss(hostId, item) },
                    enabled = online && !sending,
                    modifier = Modifier.testTag("dismiss"),
                ) {
                    Text(stringResource(R.string.question_dismiss))
                }
            }
            Button(
                onClick = { if (last) drafts.answer(hostId, item) else step++ },
                enabled = online && !sending && (if (last) complete else settled(question.id)),
                modifier = Modifier.widthIn(min = 112.dp).testTag(if (last) "answer" else "next"),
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
fun ApprovalCard(item: Item, hostId: String, store: ThreadStore, docked: Boolean = false) {
    val hostState by
        remember(store, hostId) { store.observeHost(hostId) }
            .collectAsStateWithLifecycle(store.host(hostId))
    val host = hostState
    val connection by store.connection.collectAsStateWithLifecycle()
    val key = ApprovalKey.from(hostId, item)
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
    val sending = stringResource(R.string.request_sending)
    val allow = stringResource(R.string.approval_allow)
    val deny = stringResource(R.string.approval_deny)
    val shape = RoundedCornerShape(22.dp)
    val card = RiverPilotPalette.card
    Column(
        Modifier.fillMaxWidth()
            .clip(shape)
            .background(if (docked) lerp(card, RiverPilotPalette.needsYou, 0.14f) else card)
            .border(0.5.dp, RiverPilotPalette.border, shape)
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Row(
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (docked) StateMark(ThreadMark.Waiting)
            Text(
                stringResource(R.string.approval_heading),
                Modifier.semantics { heading() },
                style =
                    if (docked) MaterialTheme.typography.titleSmall
                    else MaterialTheme.typography.bodyMedium,
                color = if (docked) RiverPilotPalette.primaryText else RiverPilotPalette.muted,
            )
        }
        // The computer it would run on, always: two computers can hold the same request.
        Text(
            stringResource(R.string.approval_on_computer, host?.name ?: hostId),
            Modifier.testTag("approval-computer-${item.id}"),
            style = MaterialTheme.typography.bodySmall,
            color = RiverPilotPalette.muted,
        )
        SelectionContainer {
            Text(
                item.text,
                Modifier.fillMaxWidth()
                    .background(RiverPilotPalette.inset, RoundedCornerShape(10.dp))
                    .padding(12.dp),
                style = MaterialTheme.typography.bodySmall,
                fontFamily = FontFamily.Monospace,
                color = RiverPilotPalette.primaryText,
            )
        }
        if (wait != null) ApprovalWaitNote(wait, item, hostId, store)
        feedback.helpResource?.let { Note(stringResource(it)) }
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            OutlinedButton(
                onClick = { store.approvals.respond(key, false) },
                enabled = online && feedback.canSubmit,
                modifier = Modifier.weight(1f).testTag("deny"),
            ) {
                Text(if (decision?.allow == false) feedback.title(deny, sending) else deny)
            }
            Button(
                onClick = { store.approvals.respond(key, true) },
                enabled = online && feedback.canSubmit && wait == null,
                modifier = Modifier.weight(1f).testTag("approve"),
            ) {
                Text(if (decision?.allow == true) feedback.title(allow, sending) else allow)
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
                if (store.host(hostId)?.turns == true) store.readCutTexts(key, asked = item.id)
                else store.refresh(key)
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
