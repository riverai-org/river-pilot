package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.Answer
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.AnswerLink
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.MarkdownParser
import ai.river.pilot.kit.MessageAge
import ai.river.pilot.kit.Question
import ai.river.pilot.kit.QuestionDrafts
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStore
import android.text.format.DateFormat
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import java.time.OffsetDateTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

@Composable
internal fun TurnFooter(label: String) {
    Row(
        Modifier.padding(top = 4.dp).testTag("turn-totals").clearAndSetSemantics {
            contentDescription = "This turn took $label"
        },
        horizontalArrangement = Arrangement.spacedBy(5.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Icon(painterResource(R.drawable.ic_clock), null, Modifier.size(13.dp), tint = RiverPilotPalette.subtle)
        Text(
            label,
            style = MaterialTheme.typography.labelSmall.copy(fontFeatureSettings = "tnum"),
            color = RiverPilotPalette.subtle,
        )
    }
}

@Composable
internal fun Note(
    text: String,
    modifier: Modifier = Modifier,
) {
    Text(text, modifier, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
}

/** When set, display relative ages at this instant and don't start refresh timers. */
internal val LocalDisplayTime = staticCompositionLocalOf<Long?> { null }

private val sidebarFormatters = ConcurrentHashMap<Pair<Locale, String>, DateTimeFormatter>()

private fun sidebarFormatter(locale: Locale, skeleton: String): DateTimeFormatter =
    sidebarFormatters.computeIfAbsent(locale to skeleton) { (loc, skel) ->
        DateTimeFormatter.ofPattern(DateFormat.getBestDateTimePattern(loc, skel), loc)
    }

/**
 * A message's age, read again when it changes and when the app returns to the screen: a timer does
 * not run while the phone sleeps.
 */
@Composable
internal fun messageAge(at: String?, sidebar: Boolean = false, relative: Boolean = false): String? {
    if (at == null) return null
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle

    val locale = LocalConfiguration.current.locales[0]
    val resources = LocalResources.current
    val labels = remember(resources, locale) {
        MessageAge.Labels(
            now = resources.getString(R.string.time_now),
            secondsAgo = { resources.getQuantityString(R.plurals.time_seconds_ago, it, it) },
            minutesAgo = { resources.getQuantityString(R.plurals.time_minutes_ago, it, it) },
            shortMinutes = { resources.getQuantityString(R.plurals.time_short_minutes, it, it) },
            shortHours = { resources.getQuantityString(R.plurals.time_short_hours, it, it) },
            shortDays = { resources.getQuantityString(R.plurals.time_short_days, it, it) },
            yesterday = { resources.getString(R.string.time_yesterday_clock, it) },
            dateAndTime = { date, time -> resources.getString(R.string.time_date_clock, date, time) },
        )
    }
    // The zone and the 12- or 24-hour setting can change while the app is away.
    fun label(now: Long): String? {
        val zone = ZoneId.systemDefault()
        if (relative) return MessageAge.compactAge(at, now, zone, sidebarFormatter(locale, "MMMd"), labels)
        val hour24 = DateFormat.is24HourFormat(context)
        if (!sidebar) return MessageAge.label(at, now, zone, hour24, locale, labels)
        return MessageAge.sidebarLabel(at, now, zone, sidebarFormatter(locale, if (hour24) "Hm" else "hm"), sidebarFormatter(locale, "MMMd"), labels)
    }
    LocalDisplayTime.current?.let { return label(it) }
    val initial = remember(at, context, sidebar, relative, labels) { label(System.currentTimeMillis()) }
    val label by produceState(initial, at, context, lifecycle, sidebar, relative, labels) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (true) {
                val now = System.currentTimeMillis()
                val zone = ZoneId.systemDefault()
                value = label(now)
                val wait =
                    if (relative) MessageAge.compactAgeChangesIn(at, now)
                    else MessageAge.changesIn(at, now, zone, sidebar)
                delay(wait ?: break)
            }
        }
    }
    return label
}

@Composable
fun UserBubble(
    text: String,
    note: String? = null,
    attachments: List<Attachment> = emptyList(),
) {
    Column(
        Modifier.fillMaxWidth().padding(start = 40.dp),
        horizontalAlignment = Alignment.End,
        verticalArrangement = Arrangement.spacedBy(if (attachments.isNotEmpty()) 6.dp else 4.dp),
    ) {
        MessageBody(text, attachments, received = false) { blocks ->
            Column(
                Modifier.clip(RoundedCornerShape(12.dp, 12.dp, 3.dp, 12.dp)).background(ConversationColors.bubble)
                    .padding(horizontal = 14.dp, vertical = 10.dp),
            ) {
                SelectionContainer {
                    MarkdownBody(blocks, bodyStyle = MaterialTheme.typography.bodyMedium.copy(lineHeight = 21.sp))
                }
            }
        }
        if (note != null) {
            Text(note, style = MaterialTheme.typography.labelSmall, color = RiverPilotPalette.subtle)
        }
    }
}

@Composable
private fun AssistantBody(item: Item, style: TextStyle) {
    MessageBody(item.shownText, item.attachments.orEmpty(), received = true) { blocks ->
        SelectionContainer {
            MarkdownBody(blocks, Modifier.fillMaxWidth().testTag("assistant-${item.id}"), style)
        }
    }
}

/** How a message stands in its turn, as `TurnReading` reads the conversation. */
data class TurnPlace(
    /** The reply that concludes a turn's work: it stands apart from the progress notes before it. */
    val conclusion: Boolean = false,
    /** Set on the reply to a message the user typed while the thread worked. */
    val answer: AnswerLink? = null,
    /** Set on such a message, once it is answered. */
    val answered: AnswerLink? = null,
    /** Shows the message with this id. */
    val jump: (String) -> Unit = {},
    /** Reads earlier messages until the one with this id is among them, then shows it. */
    val seek: (String) -> Unit = {},
    /** The answered question is being looked for among earlier messages. */
    val seeking: Boolean = false,
    /** The answered question is not in the thread's history. */
    val unfound: Boolean = false,
    /** What this finished turn took (duration and tool count), shown under its concluding reply. */
    val footer: String? = null,
)

/** One transcript item, in the conversation or in a work group's details. */
@Composable
fun MessageView(
    item: Item,
    hostId: String,
    store: ThreadStore,
    drafts: QuestionDrafts,
    fromTitle: String?,
    place: TurnPlace = TurnPlace(),
    showTimes: Boolean = true,
    onQuote: ((String, String) -> Unit)? = null,
    onOpenThread: (String) -> Unit,
) {
    when (item.kind) {
        ItemKind.User, ItemKind.Peer, ItemKind.Assistant ->
            TextMessage(
                item, fromTitle, place, showTimes, onQuote, onOpenThread,
                recorded = {
                    RecordedHistory(item, hostId, store) { shown, load ->
                        RecordedReply(shown.id, shown.recordedQuestions, onExpand = load)
                    }
                },
                onCut = { CutTextRetry(item, hostId, store) },
            )
        ItemKind.Question -> QuestionCard(item, hostId, store, drafts)
        ItemKind.Approval -> ApprovalCard(item, hostId, store)
        ItemKind.Error -> TranscriptError(item) { store.fullText(ThreadKey(hostId, item.threadId), item) }
        ItemKind.Compaction -> Note(stringResource(R.string.message_compacted))
        ItemKind.System, ItemKind.Reasoning, ItemKind.Tool -> Note(item.shownText)
    }
}

@Composable
internal fun TextMessage(
    item: Item,
    fromTitle: String?,
    place: TurnPlace,
    showTimes: Boolean,
    onQuote: ((String, String) -> Unit)?,
    onOpenThread: (String) -> Unit,
    recorded: @Composable () -> Unit,
    onCut: @Composable () -> Unit,
) {
            Column(Modifier.messageActions(item, fromTitle, onQuote), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                if (place.conclusion && item.kind == ItemKind.Assistant) {
                    HorizontalDivider(Modifier.padding(bottom = 6.dp), thickness = 0.5.dp, color = RiverPilotPalette.border)
                }
                val from = item.from
                val age = if (showTimes) messageAge(item.at) else null
                if (from != null) {
                    TextButton(onClick = { onOpenThread(from) }, enabled = fromTitle != null) {
                        Text(if (fromTitle == null) stringResource(R.string.message_from_unavailable) else stringResource(R.string.message_from, fromTitle), style = MaterialTheme.typography.bodySmall)
                    }
                }
                val answer = place.answer
                when {
                    item.isQuestionReply -> recorded()
                    item.kind == ItemKind.Assistant && answer != null -> AnswerCard(item, answer, place, age)
                    item.kind == ItemKind.Assistant -> AssistantBody(item, MaterialTheme.typography.bodyMedium.copy(lineHeight = 22.sp))
                    from != null || item.kind == ItemKind.Peer ->
                        MessageBody(item.shownText, item.attachments.orEmpty(), received = true) { blocks ->
                            Surface(shape = RoundedCornerShape(20.dp), color = ConversationColors.card, contentColor = MaterialTheme.colorScheme.onSurface,
                                border = androidx.compose.foundation.BorderStroke(0.5.dp, MaterialTheme.colorScheme.outlineVariant)) {
                                SelectionContainer { MarkdownBody(blocks, Modifier.padding(horizontal = 14.dp, vertical = 10.dp), bodyStyle = MaterialTheme.typography.bodyLarge) }
                            }
                        }
                    else -> {
                        val page = item.message?.page
                        if (page != null) {
                            Text(
                                stringResource(R.string.message_from, page.fileName),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            UserBubble(page.text, note = age, attachments = item.attachments.orEmpty())
                        } else {
                            UserBubble(item.shownText, note = age, attachments = item.attachments.orEmpty())
                        }
                    }
                }
                place.footer?.let { TurnFooter(it) }
                place.answered?.let { link ->
                    val at = if (showTimes) messageAge(link.answer.at) else null
                    Row(
                        Modifier.align(Alignment.End)
                            .clickable(onClickLabel = stringResource(R.string.message_show_answer), role = Role.Button) { place.jump(link.answer.id) }
                            .testTag("answered-${item.id}"),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(3.dp),
                    ) {
                        Icon(Icons.Filled.Check, null, Modifier.size(14.dp), tint = RiverPilotPalette.muted)
                        Text(
                            if (at == null) stringResource(R.string.message_answered) else stringResource(R.string.message_answered_at, at),
                            style = MaterialTheme.typography.labelSmall,
                            color = RiverPilotPalette.muted,
                        )
                    }
                }
                if (item.textBytes != null && !item.isQuestionReply) onCut()
                if (age != null && answer == null && (item.kind == ItemKind.Assistant || from != null)) Note(age, Modifier.testTag("age-${item.id}"))
            }
}

/**
 * What the computer said of a failure, since only that says what to do about it: enough to read at
 * once, and the rest on request. When `text` is only the start of it, [readAll] asks for the rest.
 */
@Composable
internal fun HostError(text: String, opened: Boolean = false, readAll: (() -> Unit)? = null) {
    var whole by rememberSaveable(text) { mutableStateOf(opened) }
    var overflows by remember(text) { mutableStateOf(false) }
    val link = TextLinkStyles(SpanStyle(color = MaterialTheme.colorScheme.primary, textDecoration = TextDecoration.Underline))
    val openWeb = LocalMarkdownLinks.current.openWeb
    val shown =
        remember(text, readAll != null, link, openWeb) {
            buildAnnotatedString {
                append(text)
                for (page in MarkdownParser.httpsPages(text)) {
                    // An address that runs to where the text is cut may be another page's.
                    if (readAll != null && text.drop(page.last + 1).none(Char::isWhitespace)) continue
                    addLink(LinkAnnotation.Url(text.substring(page), link, openWeb), page.first, page.last + 1)
                }
                if (readAll != null) append('…')
            }
        }
    SelectionContainer {
        Text(
            shown,
            Modifier.testTag("host-error"),
            style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
            maxLines = if (whole) Int.MAX_VALUE else HOST_ERROR_LINES,
            overflow = TextOverflow.Ellipsis,
            onTextLayout = { if (!whole) overflows = it.hasVisualOverflow },
        )
    }
    if (readAll != null || overflows && !whole) {
        TextButton(onClick = readAll ?: { whole = true }) { Text(stringResource(R.string.work_show_all)) }
    }
}

private const val HOST_ERROR_LINES = 8

/** A turn that stopped with an error: what the computer said, in full once asked for, and a way to copy it. */
@Composable
internal fun TranscriptError(item: Item, readFullText: suspend () -> String) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val copyLabel = stringResource(R.string.transcript_copy_error)
    val copyMessage = LocalCopyMessage.current
    val actionsLabel = stringResource(R.string.transcript_error_actions)
    var menu by remember(item.id) { mutableStateOf(false) }
    var reading by remember(item.id) { mutableStateOf(false) }
    var note by remember(item.id) { mutableStateOf<Int?>(null) }
    var full by remember(item.id) { mutableStateOf<String?>(null) }
    fun read(started: Int, failed: Int, use: (String) -> Unit) {
        menu = false
        if (reading) return
        reading = true
        note = started
        scope.launch {
            try {
                use(full ?: if (item.textBytes == null) item.text else readFullText())
                note = null
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                note = failed
            } finally {
                reading = false
            }
        }
    }
    fun copy() = read(R.string.transcript_copying_error, R.string.transcript_copy_error_failed) { copyMessage(context, copyLabel, it) }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Box {
            Row(
                Modifier.testTag("error-${item.id}")
                    .combinedClickable(enabled = !reading, onClickLabel = actionsLabel, onLongClickLabel = actionsLabel,
                        onLongClick = { menu = true }, onClick = { menu = true })
                    .semantics { if (!reading) customActions = listOf(CustomAccessibilityAction(copyLabel) { copy(); true }) },
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(painterResource(R.drawable.ic_transcript_error), null, Modifier.size(14.dp), tint = RiverPilotPalette.error)
                Text(stringResource(R.string.transcript_turn_error), style = MaterialTheme.typography.bodySmall, color = RiverPilotPalette.error)
            }
            PilotMenu(menu, { menu = false }) {
                PilotMenuItem(ThreadGlyph.Copy, copyLabel, onClick = ::copy)
            }
        }
        val text = (full ?: item.text).trim()
        val readAll = { read(R.string.work_loading, R.string.transcript_load_error_failed) { full = it } }
        if (text.isNotEmpty()) HostError(text, opened = full != null, readAll.takeIf { full == null && item.textBytes != null })
        note?.let { Note(stringResource(it), Modifier.semantics { liveRegion = LiveRegionMode.Polite }) }
    }
}

/** Keep a compact record readable immediately. Only an explicit expansion fetches the full structured item. */
@Composable
internal fun RecordedHistory(item: Item, hostId: String, store: ThreadStore, content: @Composable (Item, () -> Unit) -> Unit) {
    var full by remember(hostId, item.threadId, item.id) { mutableStateOf<Item?>(null) }
    var loading by remember(item.id) { mutableStateOf(false) }
    var failed by remember(item.id) { mutableStateOf(false) }
    val shown = if (item.recordedPreview) full ?: item else item
    val scope = rememberCoroutineScope()
    val load = {
        if (shown.recordedPreview && !loading) {
            loading = true
            failed = false
            scope.launch {
                try {
                    full = store.readRecordedAnswer(ThreadKey(hostId, item.threadId), item)
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (failure: Exception) {
                    failed = true
                    store.error.value = failure.message
                } finally {
                    loading = false
                }
            }
        }
    }
    content(shown, load)
    if (shown.recordedPreview) {
        TextButton(enabled = !loading, onClick = load) {
            Text(stringResource(when {
                loading -> R.string.work_loading
                failed -> R.string.message_load_answer_failed
                else -> R.string.message_load_answer
            }))
        }
    }
}

@Composable
internal fun Answer.localizedLabel(): String =
    if (skipped == true) stringResource(R.string.message_answer_skipped) else label

/** A historical question reply, including when its question card is on an earlier page. */
@Composable
internal fun RecordedReply(id: String, questions: List<Question>, onExpand: () -> Unit = {}) {
    var expanded by rememberSaveable(id) { mutableStateOf(false) }
    val answered = questions.filter { it.answer != null }
    Column(Modifier.fillMaxWidth().padding(start = 40.dp), horizontalAlignment = Alignment.End) {
        Column(
            Modifier.clip(RoundedCornerShape(20.dp)).background(ConversationColors.bubble)
                .clickable(enabled = answered.isNotEmpty(), role = Role.Button, onClickLabel = stringResource(if (expanded) R.string.message_shorten_questions else R.string.message_show_questions)) {
                    expanded = !expanded
                    if (expanded) onExpand()
                }
                .padding(horizontal = 14.dp, vertical = 10.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Text(stringResource(R.string.message_question_reply), style = MaterialTheme.typography.labelMedium)
            if (answered.isEmpty()) Note(stringResource(R.string.message_answer_unavailable))
            for (question in answered) {
                val answer = question.answer ?: continue
                Text(answer.localizedLabel(), style = MaterialTheme.typography.bodyLarge)
                Text(question.question, style = MaterialTheme.typography.bodySmall, maxLines = if (expanded) Int.MAX_VALUE else 2, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}

/**
 * The reply to a message the user typed while the thread worked. When other messages lie between
 * the two, it quotes the question, and a tap on the quote shows the question; a question the
 * transcript does not hold yet is offered as stringResource(R.string.message_show_question), which loads earlier messages.
 */
@Composable
private fun AnswerCard(
    item: Item,
    link: AnswerLink,
    place: TurnPlace,
    age: String?,
) {
    val shape = RoundedCornerShape(12.dp)
    Column(
        Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(ConversationColors.answer)
            .border(1.dp, ConversationColors.answerBorder, shape)
            .padding(horizontal = 14.dp, vertical = 10.dp)
            .testTag("answer-card-${item.id}"),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            Text(stringResource(R.string.message_answer_heading), style = MaterialTheme.typography.labelMedium, color = RiverPilotPalette.unread)
            if (!link.adjacent) {
                val question = link.question
                val asked = item.answers
                val label =
                    when {
                        question != null -> stringResource(R.string.message_question_quote, question.shownText.replace(Regex("\\s+"), " ").trim())
                        place.unfound -> stringResource(R.string.message_question_unavailable)
                        place.seeking -> stringResource(R.string.message_finding_question)
                        else -> stringResource(R.string.message_show_question)
                    }
                Text(
                    label,
                    Modifier
                        .weight(1f)
                        .clickable(
                            enabled = question != null || (asked != null && !place.unfound && !place.seeking),
                            onClickLabel = stringResource(R.string.message_show_question),
                            role = Role.Button,
                        ) { if (question != null) place.jump(question.id) else if (asked != null) place.seek(asked) }
                        .testTag("answer-quote-${item.id}"),
                    style = MaterialTheme.typography.labelSmall,
                    color = RiverPilotPalette.muted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        AssistantBody(item, MaterialTheme.typography.bodyLarge.copy(fontSize = 15.sp, lineHeight = 21.sp))
        val time = age ?: answerClock(item.at)
        if (time != null) {
            Text(
                time,
                Modifier.align(Alignment.End).testTag(if (age == null) "answer-time-${item.id}" else "age-${item.id}"),
                style = MaterialTheme.typography.labelSmall,
                color = RiverPilotPalette.muted,
            )
        }
    }
}

@Composable
private fun answerClock(at: String?): String? {
    if (at == null) return null
    val locale = LocalConfiguration.current.locales[0]
    val hour24 = DateFormat.is24HourFormat(LocalContext.current)
    return remember(at, locale, hour24) {
        val instant = runCatching { OffsetDateTime.parse(at).toInstant() }.getOrNull() ?: return@remember null
        sidebarFormatter(locale, if (hour24) "Hm" else "hm").format(instant.atZone(ZoneId.systemDefault()))
    }
}

/**
 * Shown under a message whose text is cut short and is not on its way: reading the rest of it
 * failed, or it is too long to read without being asked.
 */
@Composable
private fun CutTextRetry(
    item: Item,
    hostId: String,
    store: ThreadStore,
) {
    val failures by store.cutFailures.collectAsStateWithLifecycle()
    val bytes = item.textBytes ?: return
    val failed = item.id in failures
    if (!failed && bytes <= ThreadStore.AUTO_TEXT_BYTES) return
    TextButton(onClick = { store.readCutTexts(ThreadKey(hostId, item.threadId), asked = item.id) }, Modifier.testTag("cut-${item.id}")) {
        Text(
            if (failed) stringResource(R.string.message_load_rest_failed) else stringResource(R.string.message_load_whole, bytes / 1024),
            style = MaterialTheme.typography.bodySmall,
        )
    }
}
