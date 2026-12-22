package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.Inline
import ai.river.pilot.kit.MarkdownBlock
import ai.river.pilot.kit.MarkdownParser
import android.icu.text.SearchIterator
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import java.util.IdentityHashMap
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext

/** Keep the first hit visible once, not every time the user scrolls past it again. */
internal class FindHighlight(val target: FindTarget, val list: LazyListState) {
    var row by mutableStateOf<LayoutCoordinates?>(null)
    var revealed = false
}

internal val LocalFindHighlight = compositionLocalOf<FindHighlight?> { null }
internal val FindHighlightColor = Color(0xFFE4A318)

internal fun highlightFindMatches(
    text: String,
    ranges: List<IntRange>,
    matchTextColor: Color = Color.Unspecified,
    matchFontWeight: FontWeight? = null,
): AnnotatedString {
    if (ranges.isEmpty()) return AnnotatedString(text)
    return buildAnnotatedString {
        append(text)
        val fill =
            SpanStyle(
                background = FindHighlightColor.copy(alpha = 0.52f),
                color = matchTextColor,
                fontWeight = matchFontWeight,
            )
        for (range in ranges) {
            if (range.first >= 0 && range.last < text.length) {
                addStyle(fill, range.first, range.last + 1)
            }
        }
    }
}

@Composable
internal fun FoundMessage(highlight: FindHighlight?, content: @Composable () -> Unit) {
    CompositionLocalProvider(LocalFindHighlight provides highlight) {
        val modifier =
            if (highlight == null) Modifier
            else {
                val selected = stringResource(R.string.thread_find_selected)
                Modifier.testTag("find-match")
                    .semantics { stateDescription = selected }
                    .onGloballyPositioned { highlight.row = it }
                    .drawBehind {
                        val x =
                            if (layoutDirection == LayoutDirection.Ltr) -8.dp.toPx()
                            else size.width + 8.dp.toPx()
                        drawLine(
                            FindHighlightColor,
                            Offset(x, 0f),
                            Offset(x, size.height),
                            3.dp.toPx(),
                        )
                    }
            }
        Box(modifier) { content() }
    }
}

// Identity keys distinguish two identical paragraphs. Only the selected message is examined.
private class Marks(val highlight: FindHighlight) {
    val ranges = IdentityHashMap<Any, List<IntRange>>()
    var first: Any? = null
    private var remaining = 512
    private val search = ThreadSearch(highlight.target.query)

    private fun mark(key: Any, text: String) {
        if (text.isEmpty() || remaining == 0) return
        val matches = search.inText(text)
        var start = matches.first()
        if (start == SearchIterator.DONE) return
        if (first == null) first = key
        ranges[key] = buildList {
            while (start != SearchIterator.DONE && matches.matchLength > 0 && remaining > 0) {
                add(start until start + matches.matchLength)
                remaining--
                start = matches.next()
            }
        }
    }

    private fun mark(inline: List<Inline>) = mark(inline, MarkdownParser.plain(inline))

    suspend fun collect(blocks: List<MarkdownBlock>) {
        for (block in blocks) {
            if (remaining == 0) return
            currentCoroutineContext().ensureActive()
            when (block) {
                is MarkdownBlock.Paragraph -> mark(block.inline)
                is MarkdownBlock.Heading -> mark(block.inline)
                is MarkdownBlock.Code -> mark(block, block.text)
                is MarkdownBlock.Quote -> collect(block.blocks)
                is MarkdownBlock.Listing -> block.items.forEach { collect(it) }
                is MarkdownBlock.Table -> {
                    block.header.forEach { mark(it) }
                    block.rows.forEach { row -> row.forEach { mark(it) } }
                }
                MarkdownBlock.Rule -> Unit
            }
        }
    }
}

private val LocalMarks = compositionLocalOf<Marks?> { null }

@Composable
internal fun WithFindMarks(blocks: List<MarkdownBlock>, content: @Composable () -> Unit) {
    val highlight = LocalFindHighlight.current
    if (highlight == null) {
        content()
        return
    }
    var marks by remember(highlight) { mutableStateOf<Marks?>(null) }
    LaunchedEffect(highlight, blocks) {
        marks = withContext(Dispatchers.Default) { Marks(highlight).apply { collect(blocks) } }
    }
    CompositionLocalProvider(LocalMarks provides marks, content = content)
}

@Composable
internal fun MarkableText(
    key: Any,
    text: AnnotatedString,
    style: TextStyle,
    modifier: Modifier = Modifier,
    onTextLayout: (TextLayoutResult) -> Unit = {},
) {
    val marks = LocalMarks.current
    val ranges = marks?.ranges?.get(key)
    if (marks == null || ranges.isNullOrEmpty()) {
        Text(text, modifier, style = style, onTextLayout = onTextLayout)
        return
    }
    val marked =
        remember(text, ranges) {
            buildAnnotatedString {
                append(text)
                val fill = SpanStyle(background = FindHighlightColor.copy(alpha = 0.52f))
                for (range in ranges) if (range.last < text.length)
                    addStyle(fill, range.first, range.last + 1)
            }
        }
    if (key !== marks.first || ranges.first().first >= text.length) {
        Text(marked, modifier, style = style, onTextLayout = onTextLayout)
        return
    }
    val requester = remember { BringIntoViewRequester() }
    var bounds by remember(marked) { mutableStateOf<Rect?>(null) }
    var block by remember { mutableStateOf<LayoutCoordinates?>(null) }
    Text(
        marked,
        modifier.bringIntoViewRequester(requester).onGloballyPositioned { block = it },
        style = style,
        onTextLayout = {
            onTextLayout(it)
            bounds = it.getBoundingBox(ranges.first().first)
        },
    )
    val highlight = marks.highlight
    LaunchedEffect(highlight, highlight.row, block, bounds) {
        if (highlight.revealed) return@LaunchedEffect
        val row = highlight.row?.takeIf { it.isAttached } ?: return@LaunchedEffect
        val child = block?.takeIf { it.isAttached } ?: return@LaunchedEffect
        val hit = bounds ?: return@LaunchedEffect
        val list = highlight.list
        val layout = list.layoutInfo
        val item =
            layout.visibleItemsInfo.firstOrNull { it.key == highlight.target.row.id }
                ?: return@LaunchedEffect
        highlight.revealed = true
        // A horizontal code or table scroller clips the request before it reaches the lazy
        // list. Center the line vertically there first, then reveal the column within it.
        val y = row.localPositionOf(child, hit.center).y.toInt()
        list.scrollToItem(item.index, y - layout.viewportSize.height / 2)
        requester.bringIntoView(hit)
    }
}
