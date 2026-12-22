package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.TranscriptEntry
import android.icu.text.Collator
import android.icu.text.RuleBasedCollator
import android.icu.text.SearchIterator
import android.icu.text.StringSearch
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Person
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.text.StringCharacterIterator
import java.util.IdentityHashMap
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext

/** Loaded, not just rendered, entries. Don't compare whole lists on each streaming update. */
internal class NavigationSource(
    val entries: List<TranscriptEntry>,
    val docked: Set<String>,
    val queued: Set<String>,
) {
    fun visible(entry: TranscriptEntry) =
        entry.id !in docked &&
            (entry !is TranscriptEntry.Message ||
                entry.item.kind != ItemKind.User ||
                entry.id !in queued)

    fun message(entry: TranscriptEntry): Item? =
        (entry as? TranscriptEntry.Message)?.takeIf(::visible)?.item

    override fun equals(other: Any?) =
        other is NavigationSource &&
            entries === other.entries &&
            docked == other.docked &&
            queued == other.queued

    override fun hashCode() = System.identityHashCode(entries)
}

internal data class LoadedRow(val id: String, val index: Int)

internal data class FindTarget(val row: LoadedRow, val query: String)

internal data class SearchSnippet(val text: String, val ranges: List<IntRange>)

internal enum class FindViewMode {
    Chat,
    List,
}

private val whitespaceRun = Regex("\\s+")
private val lineBreaks = Regex("[\\r\\n\\t]+")

/** Never search hidden diagnostic text or a recorded answer's agent prompt. */
internal fun Item.searchableText(): String =
    when {
        kind == ItemKind.Error -> ""
        isQuestionReply -> shownText
        else -> message?.page?.text ?: text
    }

/** Build a compact single-paragraph snippet centered around the first ICU match in [text]. */
internal fun buildSearchSnippet(
    text: String,
    query: String,
    search: ThreadSearch = ThreadSearch(query),
    maxChars: Int = 140,
    leadingChars: Int = 42,
): SearchSnippet {
    val trimmed = text.trim()
    if (trimmed.isEmpty()) return SearchSnippet("", emptyList())
    val compact = whitespaceRun.replace(trimmed, " ")
    var sourceText = compact
    var firstStart = SearchIterator.DONE
    var firstLength = 0
    if (query.isNotBlank()) {
        val iter = search.inText(compact)
        firstStart = iter.first()
        firstLength = if (firstStart != SearchIterator.DONE) iter.matchLength else 0
        if (firstStart == SearchIterator.DONE || firstLength <= 0) {
            val flat = lineBreaks.replace(trimmed, " ")
            if (flat != compact) {
                val flatIter = search.inText(flat)
                val flatStart = flatIter.first()
                val flatLength = if (flatStart != SearchIterator.DONE) flatIter.matchLength else 0
                if (flatStart != SearchIterator.DONE && flatLength > 0) {
                    sourceText = flat
                    firstStart = flatStart
                    firstLength = flatLength
                }
            }
        }
    }

    var windowStart: Int
    var windowEnd: Int
    if (firstStart == SearchIterator.DONE || firstLength <= 0) {
        windowStart = 0
        windowEnd = minOf(sourceText.length, maxChars)
    } else if (firstStart <= leadingChars) {
        windowStart = 0
        windowEnd = minOf(sourceText.length, maxOf(maxChars, firstStart + firstLength))
    } else {
        var start = (firstStart - leadingChars).coerceAtLeast(0)
        if (start < sourceText.length && Character.isLowSurrogate(sourceText[start])) start++
        val spaceLimit = minOf(firstStart, start + 12)
        val space = sourceText.indexOf(' ', startIndex = start)
        if (space in start until spaceLimit && space + 1 <= firstStart) {
            start = space + 1
        }
        windowStart = start
        windowEnd =
            minOf(sourceText.length, maxOf(windowStart + maxChars, firstStart + firstLength))
    }
    if (
        windowEnd in 1 until sourceText.length &&
            Character.isHighSurrogate(sourceText[windowEnd - 1])
    ) {
        windowEnd--
    }
    if (windowStart > windowEnd) windowStart = windowEnd

    val prefix = if (windowStart > 0) "…" else ""
    val suffix = if (windowEnd < sourceText.length) "…" else ""
    val snippet = prefix + sourceText.substring(windowStart, windowEnd) + suffix
    val ranges =
        if (query.isBlank() || snippet.isEmpty()) {
            emptyList()
        } else {
            buildList {
                val iter = search.inText(snippet)
                var pos = iter.first()
                while (pos != SearchIterator.DONE && iter.matchLength > 0 && size < 32) {
                    val end = (pos + iter.matchLength).coerceAtMost(snippet.length)
                    if (end > pos) add(pos until end)
                    pos = iter.next()
                }
            }
        }
    return SearchSnippet(snippet, ranges)
}

/** ICU returns offsets in the original UTF-16 text, even for accent-insensitive matches. */
internal class ThreadSearch(private val query: String) {
    private val collator =
        (Collator.getInstance() as RuleBasedCollator).apply {
            strength = Collator.PRIMARY
            // ICU StringSearch can't use a locale's numeric collation.
            numericCollation = false
            decomposition = Collator.CANONICAL_DECOMPOSITION
        }
    private var search: StringSearch? = null
    private var cache = IdentityHashMap<Item, SearchSnippet?>()

    fun inText(text: String): StringSearch {
        val target = StringCharacterIterator(text)
        return search?.apply { setTarget(target) }
            ?: StringSearch(query, target, collator).also { search = it }
    }

    private var lastPrefix: Any? = null
    private var lastResult = FindMatches()

    private fun matchSnippet(item: Item): SearchSnippet? {
        val text = item.searchableText()
        if (query.isBlank() || text.isEmpty()) return null
        val iter = inText(text)
        if (iter.first() == SearchIterator.DONE || iter.matchLength <= 0) return null
        return buildSearchSnippet(text, query, this)
    }

    suspend fun matches(source: NavigationSource, prefix: Any = source): FindMatches {
        // Streaming only revises the assistant tail. If its membership didn't change,
        // keep the existing row and position indexes without walking older messages,
        // while still refreshing the tail's snippet when its text changed.
        if (prefix === lastPrefix) {
            val tail = source.entries.lastOrNull()?.let(source::message)
            if (tail == null) return lastResult
            val tailSnippet = matchSnippet(tail)
            val tailWasMatch = lastResult.rows.lastOrNull()?.id == tail.id
            if ((tailSnippet != null) == tailWasMatch) {
                if (tailSnippet == null) return lastResult
                val lastItem = lastResult.listItems.lastOrNull()
                val updatedItem =
                    FindListItem(
                        row = lastResult.rows.last(),
                        kind = senderKind(tail),
                        from = tail.from,
                        at = tail.at,
                        snippet = tailSnippet,
                    )
                if (lastItem == updatedItem) return lastResult
                val updatedSnippets =
                    HashMap(lastResult.snippets).apply { put(tail.id, tailSnippet) }
                val updatedListItems =
                    ArrayList(lastResult.listItems).apply {
                        if (isNotEmpty()) set(lastIndex, updatedItem) else add(updatedItem)
                    }
                val updatedPeers =
                    if (updatedItem.kind == FindSenderKind.Peer && updatedItem.from != null) {
                        lastResult.matchedPeerIds + updatedItem.from
                    } else {
                        lastResult.matchedPeerIds
                    }
                lastResult =
                    FindMatches(
                        query = lastResult.query,
                        rows = lastResult.rows,
                        positions = lastResult.positions,
                        snippets = updatedSnippets,
                        listItems = updatedListItems,
                        matchedPeerIds = updatedPeers,
                    )
                return lastResult
            }
        }
        val next = IdentityHashMap<Item, SearchSnippet?>()
        val rows = ArrayList<LoadedRow>()
        val positions = HashMap<String, Int>()
        val snippets = HashMap<String, SearchSnippet>()
        val listItems = ArrayList<FindListItem>()
        val peerIds = HashSet<String>()
        source.entries.forEachIndexed { index, entry ->
            currentCoroutineContext().ensureActive()
            val item = source.message(entry) ?: return@forEachIndexed
            val snippet = if (cache.containsKey(item)) cache[item] else matchSnippet(item)
            next[item] = snippet
            if (snippet != null) {
                val row = LoadedRow(item.id, index)
                val kind = senderKind(item)
                positions[item.id] = rows.size
                rows.add(row)
                snippets[item.id] = snippet
                listItems.add(FindListItem(row, kind, item.from, item.at, snippet))
                if (kind == FindSenderKind.Peer) item.from?.let(peerIds::add)
            }
        }
        cache = next
        lastPrefix = prefix
        lastResult = FindMatches(query, rows, positions, snippets, listItems, peerIds)
        return lastResult
    }
}

internal data class FindListItem(
    val row: LoadedRow,
    val kind: FindSenderKind,
    val from: String?,
    val at: String?,
    val snippet: SearchSnippet,
)

internal class FindMatches(
    val query: String = "",
    val rows: List<LoadedRow> = emptyList(),
    val positions: Map<String, Int> = emptyMap(),
    val snippets: Map<String, SearchSnippet> = emptyMap(),
    val listItems: List<FindListItem> = emptyList(),
    val matchedPeerIds: Set<String> = emptySet(),
)

internal class FindState {
    var matches by mutableStateOf(FindMatches())
        private set

    var index by mutableIntStateOf(0)
        private set

    val current
        get() = matches.rows.getOrNull(index)

    fun take(next: FindMatches) {
        index = current?.let { next.positions[it.id] } ?: next.rows.lastIndex.coerceAtLeast(0)
        matches = next
    }

    fun step(by: Int) {
        if (matches.rows.isNotEmpty()) index = (index + by).mod(matches.rows.size)
    }

    fun select(id: String): Boolean {
        val target = matches.positions[id] ?: return false
        index = target
        return true
    }

    fun selectIndex(target: Int) {
        if (matches.rows.isNotEmpty()) index = target.coerceIn(matches.rows.indices)
    }
}

internal class ThreadFindSession(
    initial: FindMatches = FindMatches(),
    initialIndex: Int = initial.rows.lastIndex,
    initialMode: FindViewMode = FindViewMode.Chat,
) {
    val find =
        FindState().apply {
            take(initial)
            if (initial.rows.isNotEmpty()) selectIndex(initialIndex)
        }
    var text by mutableStateOf(initial.query)
    var mode by mutableStateOf(initialMode)

    val query: String
        get() = text.trim()

    val answered: Boolean
        get() = query.isNotEmpty() && find.matches.query == query

    val canStep: Boolean
        get() = answered && find.matches.rows.size > 1

    val canShowList: Boolean
        get() = query.isNotEmpty()

    fun clear() {
        text = ""
    }

    fun showList() {
        mode = FindViewMode.List
    }

    fun showChat() {
        mode = FindViewMode.Chat
    }

    fun selectFromList(rowId: String) {
        find.select(rowId)
        mode = FindViewMode.Chat
    }

    fun stepPrevious() {
        if (canStep) find.step(-1)
    }

    fun stepNext() {
        if (canStep) find.step(1)
    }

    fun handleBack(onClose: () -> Unit) {
        if (mode == FindViewMode.List) {
            mode = FindViewMode.Chat
        } else {
            onClose()
        }
    }
}

@Composable
internal fun rememberThreadFindSession(
    vararg keys: Any?,
    active: Boolean,
    initial: FindMatches = remember { FindMatches() },
    initialIndex: Int = initial.rows.lastIndex,
    initialMode: FindViewMode = FindViewMode.Chat,
): ThreadFindSession {
    var savedText by rememberSaveable(*keys) { mutableStateOf(initial.query) }
    var savedMode by rememberSaveable(*keys) { mutableStateOf(initialMode) }
    val session =
        remember(*keys, active) {
            if (!active) {
                savedText = initial.query
                savedMode = initialMode
            }
            ThreadFindSession(
                    initial = if (active && savedText == initial.query) initial else FindMatches(),
                    initialIndex = initialIndex,
                    initialMode = savedMode,
                )
                .apply { text = savedText }
        }
    LaunchedEffect(session.text, session.mode, active) {
        if (active) {
            savedText = session.text
            savedMode = session.mode
        }
    }
    return session
}

@Composable
internal fun ThreadFindEffect(
    session: ThreadFindSession,
    source: NavigationSource,
    revision: Int,
    onTarget: (FindTarget?) -> Unit,
    onDone: () -> Unit,
) {
    val query = session.query
    val prefix = remember(revision, source.docked, source.queued) { Any() }
    val latest by rememberUpdatedState(source to prefix)
    val current = session.find.current
    val answered = session.answered
    BackHandler { session.handleBack(onDone) }
    LaunchedEffect(session, query) {
        if (query.isEmpty()) {
            session.find.take(FindMatches())
            return@LaunchedEffect
        }
        if (session.find.matches.query != query) {
            delay(120)
        }
        val search = withContext(Dispatchers.Default) { ThreadSearch(query) }
        // A continuous stream must not restart the debounce forever. Search only changed
        // messages, taking the latest snapshot after each pass.
        snapshotFlow { latest }
            .collect { (input, token) ->
                session.find.take(withContext(Dispatchers.Default) { search.matches(input, token) })
                delay(120)
            }
    }
    LaunchedEffect(answered, current?.id, query, session.mode) {
        if (session.mode == FindViewMode.Chat) {
            onTarget(if (answered && current != null) FindTarget(current, query) else null)
        }
    }
}

@Composable
internal fun ThreadFindStepButtons(session: ThreadFindSession, modifier: Modifier = Modifier) {
    val enabled = session.canStep
    val iconTint =
        if (enabled) MaterialTheme.colorScheme.onSurface
        else MaterialTheme.colorScheme.onSurface.copy(alpha = 0.34f)
    Column(
        modifier = modifier,
        verticalArrangement = Arrangement.spacedBy(8.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Surface(
            shape = CircleShape,
            color = ConversationColors.card,
            shadowElevation = 3.dp,
            border = BorderStroke(0.5.dp, MaterialTheme.colorScheme.outlineVariant),
        ) {
            IconButton(
                onClick = { session.stepPrevious() },
                modifier = Modifier.size(RiverPilotMetrics.touchTarget).testTag("find-previous"),
                enabled = enabled,
            ) {
                Icon(
                    Icons.Filled.KeyboardArrowUp,
                    contentDescription = stringResource(R.string.find_previous),
                    tint = iconTint,
                )
            }
        }
        Surface(
            shape = CircleShape,
            color = ConversationColors.card,
            shadowElevation = 3.dp,
            border = BorderStroke(0.5.dp, MaterialTheme.colorScheme.outlineVariant),
        ) {
            IconButton(
                onClick = { session.stepNext() },
                modifier = Modifier.size(RiverPilotMetrics.touchTarget).testTag("find-next"),
                enabled = enabled,
            ) {
                Icon(
                    Icons.Filled.KeyboardArrowDown,
                    contentDescription = stringResource(R.string.find_next),
                    tint = iconTint,
                )
            }
        }
    }
}

@Composable
internal fun ThreadFindBottomBar(session: ThreadFindSession, modifier: Modifier = Modifier) {
    val colors = MaterialTheme.colorScheme
    val rows = session.find.matches.rows
    val current = session.find.current
    val answered = session.answered
    val isList = session.mode == FindViewMode.List
    val statusText =
        when {
            !answered -> stringResource(R.string.find_prompt)
            isList && rows.isEmpty() -> stringResource(R.string.search_no_matches)
            isList -> pluralStringResource(R.plurals.search_results, rows.size, rows.size)
            current == null -> stringResource(R.string.search_no_matches)
            else -> stringResource(R.string.find_count, session.find.index + 1, rows.size)
        }
    val actionLabel =
        stringResource(if (isList) R.string.find_show_as_chat else R.string.find_show_as_list)
    val actionEnabled = isList || session.canShowList

    Box(
        modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .imePadding()
            .padding(horizontal = 14.dp, vertical = 8.dp)
    ) {
        Surface(
            modifier = Modifier.fillMaxWidth(),
            shape = RoundedCornerShape(24.dp),
            color = ConversationColors.card,
            contentColor = colors.onSurface,
            border = BorderStroke(0.5.dp, colors.onSurface.copy(alpha = 0.11f)),
            shadowElevation = 2.dp,
        ) {
            Row(
                Modifier.fillMaxWidth()
                    .heightIn(min = RiverPilotMetrics.touchTarget)
                    .padding(start = 18.dp, end = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = statusText,
                    modifier =
                        Modifier.weight(1f).let { base ->
                            if (answered) {
                                base.testTag("find-count").semantics {
                                    liveRegion = LiveRegionMode.Polite
                                }
                            } else {
                                base
                            }
                        },
                    style = MaterialTheme.typography.titleSmall,
                    color = if (answered) colors.onSurface else colors.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                TextButton(
                    onClick = { if (isList) session.showChat() else session.showList() },
                    enabled = actionEnabled,
                    modifier =
                        Modifier.heightIn(min = RiverPilotMetrics.touchTarget)
                            .testTag("find-toggle-view"),
                    colors =
                        ButtonDefaults.textButtonColors(
                            contentColor = RiverPilotPalette.unread,
                            disabledContentColor = colors.onSurfaceVariant.copy(alpha = 0.45f),
                        ),
                ) {
                    Text(
                        text = actionLabel,
                        style =
                            MaterialTheme.typography.labelLarge.copy(
                                fontWeight = FontWeight.SemiBold
                            ),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

internal enum class FindSenderKind {
    User,
    Assistant,
    Peer,
    System,
}

internal fun senderKind(item: Item): FindSenderKind =
    when {
        item.from != null || item.kind == ItemKind.Peer -> FindSenderKind.Peer
        item.kind == ItemKind.User -> FindSenderKind.User
        item.kind == ItemKind.Assistant -> FindSenderKind.Assistant
        else -> FindSenderKind.System
    }

@Composable
private fun FindSenderAvatar(kind: FindSenderKind) {
    val dark = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    val container =
        when (kind) {
            FindSenderKind.User -> RiverPilotPalette.unread.copy(alpha = if (dark) 0.24f else 0.14f)
            FindSenderKind.Assistant -> RiverPilotPalette.colors.selected
            FindSenderKind.Peer -> RiverPilotPalette.inset
            FindSenderKind.System -> RiverPilotPalette.inset
        }
    val tint =
        when (kind) {
            FindSenderKind.User -> RiverPilotPalette.unread
            FindSenderKind.Assistant -> RiverPilotPalette.ink
            FindSenderKind.Peer -> RiverPilotPalette.muted
            FindSenderKind.System -> RiverPilotPalette.muted
        }
    Box(
        Modifier.size(44.dp).clip(CircleShape).background(container),
        contentAlignment = Alignment.Center,
    ) {
        when (kind) {
            FindSenderKind.User ->
                Icon(
                    Icons.Filled.Person,
                    contentDescription = null,
                    Modifier.size(22.dp),
                    tint = tint,
                )
            FindSenderKind.Assistant,
            FindSenderKind.System ->
                Icon(
                    painterResource(R.drawable.ic_river_pilot_mark),
                    contentDescription = null,
                    Modifier.size(20.dp),
                    tint = tint,
                )
            FindSenderKind.Peer ->
                Icon(
                    painterResource(R.drawable.ic_threads),
                    contentDescription = null,
                    Modifier.size(20.dp),
                    tint = tint,
                )
        }
    }
}

@Composable
internal fun ThreadFindList(
    session: ThreadFindSession,
    titles: Map<String, String>,
    remoteFromTitles: Map<String, String>,
    onSelect: (LoadedRow) -> Unit,
    modifier: Modifier = Modifier,
    listModifier: Modifier = Modifier,
) {
    val focusManager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    val query = session.query
    val answered = session.answered
    val items = session.find.matches.listItems
    val selectedId = session.find.current?.id
    Box(modifier) {
        when {
            query.isEmpty() -> {
                Box(
                    Modifier.fillMaxSize().padding(24.dp).testTag("find-list-empty"),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        stringResource(R.string.find_prompt),
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            !answered -> {
                Box(Modifier.fillMaxSize().testTag("find-list-pending"))
            }
            items.isEmpty() -> {
                Box(
                    Modifier.fillMaxSize().padding(24.dp).testTag("find-list-empty"),
                    contentAlignment = Alignment.Center,
                ) {
                    Text(
                        stringResource(R.string.search_no_matches),
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            else -> {
                val selectedDesc = stringResource(R.string.thread_find_selected)
                LazyColumn(
                    listModifier.fillMaxSize().testTag("find-list"),
                    contentPadding = PaddingValues(vertical = 4.dp),
                ) {
                    items(
                        count = items.size,
                        key = { idx -> items[items.lastIndex - idx].row.id },
                    ) { idx ->
                        val entry = items[items.lastIndex - idx]
                        val row = entry.row
                        val kind = entry.kind
                        val senderLabel =
                            when (kind) {
                                FindSenderKind.User -> stringResource(R.string.find_sender_you)
                                FindSenderKind.Assistant -> stringResource(R.string.quote_assistant)
                                FindSenderKind.Peer ->
                                    entry.from?.let { id -> titles[id] ?: remoteFromTitles[id] }
                                        ?: stringResource(R.string.quote_peer)
                                FindSenderKind.System -> stringResource(R.string.find_sender_system)
                            }
                        val timestamp = messageAge(entry.at, sidebar = true)
                        val snippet = entry.snippet
                        val matchColor = MaterialTheme.colorScheme.onSurface
                        val highlighted =
                            remember(snippet, matchColor) {
                                highlightFindMatches(
                                    text = snippet.text,
                                    ranges = snippet.ranges,
                                    matchTextColor = matchColor,
                                    matchFontWeight = FontWeight.SemiBold,
                                )
                            }
                        val isSelected = row.id == selectedId
                        Column(Modifier.fillMaxWidth()) {
                            Row(
                                Modifier.fillMaxWidth()
                                    .clickable(role = Role.Button) {
                                        focusManager.clearFocus()
                                        keyboard?.hide()
                                        onSelect(row)
                                    }
                                    .testTag("find-list-row-${row.id}")
                                    .semantics { if (isSelected) stateDescription = selectedDesc }
                                    .padding(horizontal = 16.dp, vertical = 12.dp),
                                verticalAlignment = Alignment.Top,
                            ) {
                                FindSenderAvatar(kind)
                                Spacer(Modifier.width(12.dp))
                                Column(
                                    Modifier.weight(1f),
                                    verticalArrangement = Arrangement.spacedBy(2.dp),
                                ) {
                                    Row(
                                        Modifier.fillMaxWidth(),
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Text(
                                            text = senderLabel,
                                            modifier = Modifier.weight(1f),
                                            style = MaterialTheme.typography.titleSmall,
                                            color = MaterialTheme.colorScheme.onSurface,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        if (timestamp != null) {
                                            Spacer(Modifier.width(8.dp))
                                            Text(
                                                text = timestamp,
                                                style = MaterialTheme.typography.labelSmall,
                                                color = RiverPilotPalette.muted,
                                                maxLines = 1,
                                            )
                                        }
                                    }
                                    Text(
                                        text = highlighted,
                                        style = MaterialTheme.typography.bodyMedium,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        maxLines = 2,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                            if (idx < items.lastIndex) {
                                HorizontalDivider(
                                    Modifier.padding(start = 72.dp, end = 16.dp),
                                    thickness = 0.5.dp,
                                    color = RiverPilotPalette.border,
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}
