package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.ActionFeedback
import ai.river.pilot.kit.ModelList
import ai.river.pilot.kit.Question
import ai.river.pilot.kit.QuestionDraft
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.foundation.border
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.layoutId
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.text
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp

internal object ConversationColors {
    private val dark: Boolean @Composable get() = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    val page: Color @Composable get() = RiverPilotPalette.colors.canvas
    val panel: Color @Composable get() = RiverPilotPalette.panel
    val bubble: Color @Composable get() = RiverPilotPalette.colors.selected
    val card: Color @Composable get() = RiverPilotPalette.card
    val control: Color @Composable get() = RiverPilotPalette.colors.control
    val controlBorder: Color @Composable get() = RiverPilotPalette.colors.controlBorder
    val answer: Color @Composable get() = if (dark) Color(0xFF1B2433) else Color(0xFFF5F9FF)
    val answerBorder: Color @Composable get() = RiverPilotPalette.unread.copy(alpha = if (dark) 0.35f else 0.30f)
    val code: Color @Composable get() = RiverPilotPalette.colors.code
    val send: Color @Composable get() = RiverPilotPalette.colors.accent
}

internal data class ComposerModelLabel(
    val model: String,
    val effort: String? = null,
    val window: String? = null,
) {
    val full = listOfNotNull(model, effort, window).joinToString(" · ")
}

internal fun composerModelLabel(
    model: String,
    effort: String?,
    contextWindow: Long?,
    fallback: String,
): ComposerModelLabel {
    val trimmed = model.trim()
    val shortModel = trimmed.substringAfterLast('/').trim().ifEmpty { trimmed.ifEmpty { fallback } }
    return ComposerModelLabel(
        shortModel,
        effort?.trim()?.takeIf { it.isNotEmpty() },
        contextWindow?.takeIf { it > 0 }?.let { ModelList.windowLabel(it) },
    )
}

internal interface ChatRecompositionObserver {
    fun onMessageComposed(itemId: String) = Unit
    fun onWorkComposed(entryId: String) = Unit
    fun onTranscriptViewportComposed() = Unit
    fun onComposerComposed() = Unit
    fun onRootFleetComputed() = Unit
    fun onRootTabsShellComposed() = Unit
    fun onRootTabsContentComposed() = Unit
}

internal val LocalChatRecompositionObserver =
    staticCompositionLocalOf<ChatRecompositionObserver?> { null }

@Composable
internal fun TranscriptViewport(modifier: Modifier, listModifier: Modifier, list: LazyListState, showJump: Boolean, jump: () -> Unit, scrubber: @Composable BoxScope.() -> Unit, overlay: @Composable BoxScope.() -> Unit = {}, entries: LazyListScope.() -> Unit) {
    LocalChatRecompositionObserver.current?.let { observer ->
        SideEffect { observer.onTranscriptViewportComposed() }
    }
    Box(modifier) {
        LazyColumn(listModifier.fillMaxSize(), state = list, contentPadding = PaddingValues(start = 16.dp, end = 16.dp, bottom = 10.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp), content = entries)
        scrubber()
        overlay()
        if (showJump) JumpToLatest(Modifier.align(Alignment.BottomEnd).padding(horizontal = 10.dp, vertical = 8.dp), jump)
    }
}

@Composable
private fun JumpToLatest(modifier: Modifier, onClick: () -> Unit) {
    Surface(modifier = modifier, shape = CircleShape, color = ConversationColors.card, shadowElevation = 2.dp,
        border = BorderStroke(0.5.dp, MaterialTheme.colorScheme.outlineVariant)) {
        IconButton(onClick = onClick, modifier = Modifier.size(36.dp).testTag("jump-to-latest")) {
            Icon(painterResource(R.drawable.ic_thread_arrow_up), "Jump to latest", Modifier.size(18.dp).rotate(180f), tint = MaterialTheme.colorScheme.onSurface)
        }
    }
}

// The card and its controls use the same neutral light/dark pair in both entry points.
@Composable
internal fun ComposerSurface(focused: Boolean, answering: Boolean = false, content: @Composable () -> Unit) {
    RiverPilotTheme(dark = MaterialTheme.colorScheme.surface.luminance() < 0.5f) {
        Surface(
            shape = RoundedCornerShape(if (answering) 18.dp else 24.dp),
            color = if (answering) ConversationColors.panel else ConversationColors.card,
            contentColor = MaterialTheme.colorScheme.onSurface,
            border = BorderStroke(0.5.dp, MaterialTheme.colorScheme.onSurface.copy(alpha = if (focused) 0.20f else 0.11f)),
            shadowElevation = if (answering) 0.dp else 1.dp,
            content = content,
        )
    }
}

private enum class ComposerSlot {
    Attachments,
    TextField,
    Attach,
    ModelPill,
    Trailing,
}

@Composable
internal fun AnswerComposer(
    question: Question,
    draft: QuestionDraft,
    online: Boolean,
    onChange: (String) -> Unit,
    onSend: () -> Unit,
    onFocusChange: (Boolean) -> Unit = {},
    dictation: DictationControls? = null,
    stop: ActionFeedback? = null,
    onStop: () -> Unit = {},
) {
    val text = draft.answers[question.id]?.text.orEmpty()
    ConversationComposer(
        text = text, onChange = onChange, writtenAnswer = true, editable = !draft.sending,
        hasOptions = !question.options.isNullOrEmpty(), onFocusChange = onFocusChange,
        canSend = online && !draft.sending && text.isNotBlank(), onSend = onSend,
        stop = stop, canStop = online, onStop = onStop, dictation = dictation,
    )
}

@Composable
internal fun ConversationComposer(
    text: String, onChange: (String) -> Unit, writtenAnswer: Boolean, editable: Boolean,
    canSend: Boolean, onSend: () -> Unit, stop: ActionFeedback?, canStop: Boolean, onStop: () -> Unit,
    hasOptions: Boolean = true,
    /** Null on a computer that takes no attachments, and while a question is being answered. */
    attacher: Attacher? = null, canAttach: Boolean = false,
    /** Inline model selector label; null when model selection is unavailable or while answering a question. */
    modelLabel: ComposerModelLabel? = null, canChooseModel: Boolean = false, onChooseModel: (() -> Unit)? = null,
    modelPickerOpen: Boolean = false,
    dictation: DictationControls? = null,
    sendOptionsOpen: Boolean = false,
    onQueueAfterTurn: (() -> Unit)? = null,
    composerFocus: FocusRequester = remember { FocusRequester() },
    onFocusChange: (Boolean) -> Unit = {},
    attachments: @Composable () -> Unit = {},
) {
    LocalChatRecompositionObserver.current?.let { observer ->
        SideEffect { observer.onComposerComposed() }
    }
    val session = dictation?.session
    var showedMic by remember { mutableStateOf(false) }
    dictation?.problem?.let { problem ->
        DictationProblem(problem, dictation)
    }
    val placeholder = when {
        writtenAnswer -> stringResource(if (hasOptions) R.string.question_alternative else R.string.question_input)
        onQueueAfterTurn != null -> stringResource(R.string.conversation_hold_to_queue)
        else -> "Message…"
    }
    val showModelPill = !writtenAnswer && modelLabel != null && onChooseModel != null
    var focused by remember { mutableStateOf(false) }
    val density = LocalDensity.current
    val focusManager = LocalFocusManager.current
    val ime = WindowInsets.ime
    val imeVisible by remember(ime, density) { derivedStateOf { ime.getBottom(density) > 0 } }
    var hadIme by remember { mutableStateOf(false) }
    LaunchedEffect(imeVisible, modelPickerOpen, text.isEmpty()) {
        if (imeVisible) {
            hadIme = true
        } else if (hadIme) {
            hadIme = false
            if (!modelPickerOpen && text.isEmpty()) {
                focusManager.clearFocus()
            }
        }
    }
    val inset = if (writtenAnswer) 12.dp else 14.dp
    BoxWithConstraints(Modifier.fillMaxWidth().padding(horizontal = inset, vertical = if (writtenAnswer) 8.dp else 10.dp)) {
        val paddingY = if (writtenAnswer) 0.dp else 4.dp
        val innerMaxHeight = (maxHeight - paddingY * 2).coerceAtLeast(0.dp)
        // Keep the answer and Send on one line when a short keyboard viewport needs the space.
        val canFitTwoRows = innerMaxHeight >= RiverPilotMetrics.touchTarget * 2 &&
            (!writtenAnswer || session != null || innerMaxHeight >= 400.dp * density.fontScale)
        val maxHeightPx = with(density) {
            // Large text and a tall draft still need room for the question and its actions.
            (maxHeight / if (writtenAnswer && !canFitTwoRows) 3 else 2).roundToPx()
        }
        ComposerSurface(focused, answering = writtenAnswer) {
            Layout(
                modifier = Modifier.fillMaxWidth().padding(horizontal = 6.dp, vertical = paddingY),
                content = {
                    Column(Modifier.layoutId(ComposerSlot.Attachments)) { attachments() }
                    Box(Modifier.layoutId(ComposerSlot.TextField)) {
                        if (session != null) DictationPreview(session, compact = !canFitTwoRows)
                        else ComposerTextField(
                            text = text,
                            onChange = {
                                dictation?.problem = null
                                onChange(it)
                            },
                            editable = editable,
                            placeholder = placeholder,
                            shortHint = !writtenAnswer && onQueueAfterTurn != null,
                            hintColor = if (writtenAnswer) RiverPilotPalette.subtle else MaterialTheme.colorScheme.onSurfaceVariant,
                            padding = if (canFitTwoRows) composerPadding else PaddingValues(horizontal = 4.dp, vertical = 8.dp),
                            onFocusChange = { nowFocused ->
                                val changed = nowFocused != focused
                                focused = nowFocused
                                if (changed) onFocusChange(nowFocused)
                            },
                            modifier = Modifier.fillMaxWidth().focusRequester(composerFocus),
                        )
                    }
                    if (session == null && attacher != null) {
                        ComposerAttachButton(attacher, canAttach, Modifier.layoutId(ComposerSlot.Attach))
                    }
                    if (session != null && canFitTwoRows) {
                        Box(Modifier.layoutId(ComposerSlot.ModelPill).clipToBounds()) { DictationMeter(session) }
                    } else if (showModelPill && canFitTwoRows) {
                        ComposerModelPill(
                            label = checkNotNull(modelLabel),
                            enabled = canChooseModel,
                            onClick = checkNotNull(onChooseModel),
                            modifier = Modifier.layoutId(ComposerSlot.ModelPill),
                        )
                    }
                    Box(Modifier.layoutId(ComposerSlot.Trailing)) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            if (stop != null) {
                                ComposerStopButton(stop, canStop, onStop)
                            }
                            if (dictation != null && (session != null || editable && dictation.ready)) {
                                SideEffect { showedMic = true }
                                DictationButton(dictation)
                            } else if (showedMic || dictation?.unavailable == false) {
                                // Reserve the slot during preflight and never put Stop under a second tap.
                                Spacer(Modifier.size(RiverPilotMetrics.touchTarget))
                            }
                            ComposerSendButton(
                                stringResource(if (writtenAnswer) R.string.question_send_written else R.string.common_send),
                                canSend && session == null, onSend, onQueueAfterTurn, sendOptionsOpen,
                                answering = writtenAnswer,
                            )
                        }
                    }
                },
            ) { measurables, constraints ->
                val width = constraints.maxWidth
                val minTouch = RiverPilotMetrics.touchTarget.roundToPx()
                val gap = 2.dp.roundToPx()
                // Keep at least one interactive row available above a short keyboard viewport.
                val fileBudget = if (constraints.hasBoundedHeight) (constraints.maxHeight - minTouch).coerceAtLeast(0) else Constraints.Infinity
                val files = measurables.first { it.layoutId == ComposerSlot.Attachments }
                    .measure(Constraints(maxWidth = width, maxHeight = fileBudget))
                val incomingMaxH = if (constraints.hasBoundedHeight) constraints.maxHeight - files.height else Constraints.Infinity
                val preferredMaxH = maxOf(if (canFitTwoRows) minTouch * 2 else minTouch, maxHeightPx)
                val maxCardHeight = minOf(preferredMaxH, incomingMaxH).coerceAtLeast(0)
                val loose = Constraints(maxWidth = width, maxHeight = maxCardHeight)
                val trailing = measurables.first { it.layoutId == ComposerSlot.Trailing }.measure(loose)
                val attach = measurables.firstOrNull { it.layoutId == ComposerSlot.Attach }?.measure(loose)
                val attachW = attach?.width ?: 0
                val attachH = attach?.height ?: 0
                val pillLeft = attachW + gap
                val pillMaxW = (width - pillLeft - trailing.width - gap).coerceAtLeast(0)
                val modelPill =
                    measurables
                        .firstOrNull { it.layoutId == ComposerSlot.ModelPill }
                        ?.measure(Constraints(maxWidth = pillMaxW, maxHeight = maxCardHeight))

                val bottomRowH = maxOf(attachH, trailing.height, modelPill?.height ?: 0)
                val fitsTwoRows = canFitTwoRows && incomingMaxH >= bottomRowH + minTouch
                val textW = if (fitsTwoRows) width else (width - attachW - trailing.width).coerceAtLeast(0)
                val textMaxH = if (fitsTwoRows) maxOf(minTouch, maxCardHeight - bottomRowH) else maxCardHeight
                val textField =
                    measurables
                        .first { it.layoutId == ComposerSlot.TextField }
                        .measure(Constraints(minWidth = textW, maxWidth = textW, minHeight = 0, maxHeight = textMaxH))

                val contentH = if (fitsTwoRows) textField.height + bottomRowH else maxOf(textField.height, bottomRowH)
                val totalH = contentH.coerceIn((constraints.minHeight - files.height).coerceAtLeast(0), incomingMaxH)

                layout(width, files.height + totalH) {
                    files.placeRelative(0, 0)
                    val textX = if (fitsTwoRows) 0 else attachW
                    val textY = if (fitsTwoRows) 0 else totalH - textField.height
                    textField.placeRelative(textX, files.height + textY)

                    if (modelPill != null && fitsTwoRows) {
                        val pillY = (totalH - bottomRowH + (bottomRowH - modelPill.height) / 2).coerceIn(0, (totalH - modelPill.height).coerceAtLeast(0))
                        modelPill.placeRelative(pillLeft, files.height + pillY, zIndex = 0f)
                    }
                    if (attach != null) {
                        val attachY = (totalH - bottomRowH + (bottomRowH - attachH) / 2).coerceIn(0, (totalH - attachH).coerceAtLeast(0))
                        attach.placeRelative(0, files.height + attachY, zIndex = 1f)
                    }
                    val trailingY = (totalH - bottomRowH + (bottomRowH - trailing.height) / 2).coerceIn(0, (totalH - trailing.height).coerceAtLeast(0))
                    trailing.placeRelative(width - trailing.width, files.height + trailingY, zIndex = 1f)
                }
            }
        }
    }
}

private val composerPadding = PaddingValues(start = 10.dp, end = 10.dp, top = 10.dp, bottom = 6.dp)

@Composable
internal fun ComposerTextField(
    text: String,
    onChange: (String) -> Unit,
    editable: Boolean,
    placeholder: String,
    onFocusChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
    shortHint: Boolean = false,
    hintColor: Color = MaterialTheme.colorScheme.onSurfaceVariant,
    padding: PaddingValues = composerPadding,
    tag: String = "composer",
    maxLines: Int = 6,
    alignment: Alignment = Alignment.CenterStart,
) {
    val colors = MaterialTheme.colorScheme
    // Keep the IME selection while typing. A quote or other external edit leaves the caret
    // after the inserted text, not at the old selection before it.
    var editing by remember { mutableStateOf(TextFieldValue()) }
    val value = if (editing.text == text) editing else TextFieldValue(text, TextRange(text.length))
    SideEffect { editing = value }
    BasicTextField(
        value = value,
        onValueChange = {
            editing = it
            if (it.text != text) onChange(it.text)
        },
        enabled = editable,
        maxLines = maxLines,
        modifier =
            modifier
                .heightIn(min = RiverPilotMetrics.touchTarget)
                .onFocusChanged { onFocusChange(it.isFocused) }
                .testTag(tag)
                .semantics { contentDescription = placeholder },
        cursorBrush = SolidColor(colors.onSurface),
        textStyle = MaterialTheme.typography.bodyLarge.copy(color = colors.onSurface),
        decorationBox = { field ->
            Box(Modifier.fillMaxWidth().padding(padding), contentAlignment = alignment) {
                if (text.isEmpty()) {
                    if (shortHint) {
                        SteerHint(placeholder)
                    } else {
                        Text(placeholder, color = hintColor, style = MaterialTheme.typography.bodyLarge)
                    }
                }
                field()
            }
        },
    )
}

/** Fit the hint to the actual space left by Attach, Stop, dictation and Send. */
@Composable
private fun SteerHint(full: String) {
    Layout(
        content = {
            for (hint in listOf(full, stringResource(R.string.conversation_steer_hint))) {
                Text(
                    hint,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    style = MaterialTheme.typography.bodyLarge,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    ) { hints, constraints ->
        val fits = hints.first().maxIntrinsicWidth(constraints.maxHeight) <= constraints.maxWidth
        val hint = (if (fits) hints.first() else hints.last()).measure(constraints)
        layout(hint.width, hint.height) { hint.placeRelative(0, 0) }
    }
}

@Composable
internal fun ComposerAttachButton(
    attacher: Attacher,
    canAttach: Boolean,
    modifier: Modifier = Modifier,
    tag: String = "attach",
) {
    val colors = MaterialTheme.colorScheme
    val attachTint = if (canAttach) colors.onSurface else colors.onSurface.copy(alpha = 0.38f)
    var expanded by remember(attacher.target, canAttach) { mutableStateOf(canAttach && attacher.initiallyOpen) }
    var showPaste by remember { mutableStateOf(expanded && attacher.hasImage()) }
    fun select(source: AttachmentSource) {
        if (!expanded) return
        expanded = false
        attacher.choose(source)
    }
    Box(modifier) {
        PilotMenu(expanded, onDismissRequest = { expanded = false }, width = 208.dp, source = MenuButton.Attach, button = {
            Box(
                Modifier.size(RiverPilotMetrics.touchTarget)
                    .clip(CircleShape)
                    .clickable(enabled = canAttach, role = Role.Button) {
                        showPaste = attacher.hasImage()
                        expanded = true
                    }
                    .testTag(tag),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    Icons.Filled.Add,
                    stringResource(R.string.conversation_attach_files),
                    Modifier.size(38.dp).background(ConversationColors.control, CircleShape).padding(6.dp),
                    tint = attachTint,
                )
            }
        }) {
            PilotMenuItem(ThreadGlyph.Photo, stringResource(R.string.attach_photos), Modifier.testTag("attach-photos")) {
                select(AttachmentSource.Photos)
            }
            PilotMenuItem(ThreadGlyph.Folder, stringResource(R.string.attach_files), Modifier.testTag("attach-files")) {
                select(AttachmentSource.Files)
            }
            if (showPaste) {
                PilotMenuItem(ThreadGlyph.Copy, stringResource(R.string.attach_paste_image), Modifier.testTag("paste-image")) {
                    select(AttachmentSource.Paste)
                }
            }
        }
    }
}

@Composable
internal fun ComposerModelPill(
    label: ComposerModelLabel,
    enabled: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    tag: String = "composer-model",
) {
    val colors = MaterialTheme.colorScheme
    val control = ConversationColors.control
    val pillFill = if (enabled) control else control.copy(alpha = 0.55f)
    val pillContent = if (enabled) colors.onSurface else colors.onSurfaceVariant
    Box(
        modifier =
            modifier
                .heightIn(min = RiverPilotMetrics.touchTarget)
                .widthIn(min = RiverPilotMetrics.touchTarget)
                .clip(CircleShape)
                .clickable(
                    enabled = enabled,
                    role = Role.Button,
                    onClickLabel = stringResource(R.string.conversation_choose_model),
                    onClick = onClick,
                )
                .testTag(tag),
        contentAlignment = Alignment.CenterStart,
    ) {
        Surface(shape = CircleShape, color = pillFill) {
            ModelPillText(label, pillContent)
        }
    }
}

/** Keep a whole effort label ahead of the optional context window when space is tight. */
@Composable
private fun ModelPillText(label: ComposerModelLabel, color: Color) {
    Layout(
        modifier =
            Modifier.heightIn(min = 38.dp)
                .padding(horizontal = 14.dp, vertical = 6.dp)
                .clearAndSetSemantics { text = AnnotatedString(label.full) },
        content = {
            for ((index, part) in
                listOfNotNull(label.model, label.effort, label.window).withIndex()) {
                Text(
                    part,
                    style = MaterialTheme.typography.bodyMedium,
                    fontWeight = FontWeight.Normal,
                    fontSize = 13.sp,
                    letterSpacing = 0.sp,
                    color = if (index == 0) color else MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        },
    ) { children, constraints ->
        val gap = 4.dp.roundToPx()
        val loose = constraints.copy(minWidth = 0, minHeight = 0)
        var remaining = constraints.maxWidth
        val suffix =
            children
                .drop(1)
                .map { it.measure(loose) }
                .takeWhile { part ->
                    val fits = part.width + gap + 24.dp.roundToPx() <= remaining
                    if (fits) remaining -= part.width + gap
                    fits
                }
        val model = children.first().measure(loose.copy(maxWidth = remaining))
        val parts = listOf(model) + suffix
        val height = maxOf(constraints.minHeight, parts.maxOf { it.height })
        val width = parts.sumOf { it.width } + gap * (parts.size - 1)
        layout(maxOf(constraints.minWidth, width), height) {
            var x = 0
            for (part in parts) {
                part.placeRelative(x, (height - part.height) / 2)
                x += part.width + gap
            }
        }
    }
}

@Composable
private fun ComposerStopButton(
    stop: ActionFeedback,
    canStop: Boolean,
    onStop: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val enabled = canStop && stop.canSubmit
    val stopTint = colors.onSurface.copy(alpha = if (enabled || !stop.canSubmit) 1f else 0.38f)
    Box(
        modifier =
            Modifier
                .size(RiverPilotMetrics.touchTarget)
                .clip(CircleShape)
                .clickable(enabled = enabled, role = Role.Button, onClick = onStop)
                .testTag("stop")
                .semantics { contentDescription = stop.title("Stop", pending = "Stopping…") },
        contentAlignment = Alignment.Center,
    ) {
        Box(Modifier.size(38.dp).background(ConversationColors.control, CircleShape), contentAlignment = Alignment.Center) {
            if (stop.canSubmit) {
                Box(Modifier.size(13.dp).border(1.5.dp, stopTint, RoundedCornerShape(3.dp)))
            } else {
                CircularProgressIndicator(Modifier.size(18.dp), color = stopTint, strokeWidth = 2.dp)
            }
        }
    }
}

@Composable
internal fun ComposerSendButton(
    sendLabel: String,
    canSend: Boolean,
    onSend: () -> Unit,
    onQueueAfterTurn: (() -> Unit)? = null,
    initiallyOpen: Boolean = false,
    tag: String = "send",
    starting: Boolean = false,
    answering: Boolean = false,
) {
    val colors = MaterialTheme.colorScheme
    Box {
        val offersQueue = canSend && onQueueAfterTurn != null
        var menu by remember { mutableStateOf(initiallyOpen) }
        LaunchedEffect(offersQueue) { if (!offersQueue) menu = false }
        val sendModifier =
            Modifier.size(RiverPilotMetrics.touchTarget)
                .clip(CircleShape)
                .combinedClickable(
                    enabled = canSend,
                    role = Role.Button,
                    onLongClickLabel = if (offersQueue) stringResource(R.string.conversation_send_options) else null,
                    onLongClick = if (offersQueue) ({ menu = true }) else null,
                    onClickLabel = sendLabel,
                    onClick = onSend,
                )
                .testTag(tag)
                .semantics { contentDescription = sendLabel }
        Box(sendModifier, contentAlignment = Alignment.Center) {
            val quiet = answering && !canSend
            val fill = if (quiet) RiverPilotPalette.inset else ConversationColors.send.copy(alpha = if (canSend) 1f else 0.48f)
            Box(
                Modifier.size(if (answering) 34.dp else 40.dp).background(fill, CircleShape),
                contentAlignment = Alignment.Center,
            ) {
                if (starting) CircularProgressIndicator(Modifier.size(18.dp), color = colors.onPrimary, strokeWidth = 2.dp)
                else Icon(painterResource(R.drawable.ic_thread_arrow_up), null, Modifier.size(20.dp), tint = if (quiet) RiverPilotPalette.subtle else colors.onPrimary)
            }
        }
        if (onQueueAfterTurn != null && canSend) {
            PilotMenu(menu, { menu = false }) {
                PilotMenuItem(
                    ThreadGlyph.Clock, stringResource(R.string.conversation_send_after_turn),
                    onClick = { menu = false; onQueueAfterTurn() },
                    modifier = Modifier.testTag("send-after-turn"),
                )
                PilotMenuItem(
                    ThreadGlyph.Up, stringResource(R.string.conversation_steer_now),
                    onClick = { menu = false; onSend() },
                    modifier = Modifier.testTag("send-steer-now"),
                )
            }
        }
    }
}
