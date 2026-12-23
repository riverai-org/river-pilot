package ai.river.pilot.kit

import org.commonmark.ext.autolink.AutolinkExtension
import org.commonmark.ext.gfm.strikethrough.Strikethrough
import org.commonmark.ext.gfm.strikethrough.StrikethroughExtension
import org.commonmark.ext.gfm.tables.TableBlock
import org.commonmark.ext.gfm.tables.TableBody
import org.commonmark.ext.gfm.tables.TableCell
import org.commonmark.ext.gfm.tables.TableHead
import org.commonmark.ext.gfm.tables.TableRow
import org.commonmark.ext.gfm.tables.TablesExtension
import org.commonmark.ext.task.list.items.TaskListItemMarker
import org.commonmark.ext.task.list.items.TaskListItemsExtension
import org.commonmark.node.BlockQuote
import org.commonmark.node.BulletList
import org.commonmark.node.Code
import org.commonmark.node.Emphasis
import org.commonmark.node.FencedCodeBlock
import org.commonmark.node.HardLineBreak
import org.commonmark.node.Heading
import org.commonmark.node.HtmlBlock
import org.commonmark.node.HtmlInline
import org.commonmark.node.Image
import org.commonmark.node.IndentedCodeBlock
import org.commonmark.node.Link
import org.commonmark.node.ListItem
import org.commonmark.node.Node
import org.commonmark.node.OrderedList
import org.commonmark.node.Paragraph
import org.commonmark.node.SoftLineBreak
import org.commonmark.node.StrongEmphasis
import org.commonmark.node.Text
import org.commonmark.node.ThematicBreak
import org.commonmark.parser.IncludeSourceSpans
import org.commonmark.parser.Parser
import org.nibor.autolink.LinkExtractor
import org.nibor.autolink.LinkType

/** Inline Markdown, parsed so the view only has to style it. */
sealed interface Inline {
    data class Plain(val text: String) : Inline

    data class CodeSpan(val text: String) : Inline

    data class Emphasized(val children: List<Inline>) : Inline

    data class Strong(val children: List<Inline>) : Inline

    data class Struck(val children: List<Inline>) : Inline

    data class Linked(val destination: String, val children: List<Inline>) : Inline

    /** An image: `destination` is a web address, or a file on the host, relative to the thread's folder. */
    data class Picture(val destination: String, val description: String) : Inline {
        /** On the web, where the app links to it; any other is read from the host. */
        val isRemote: Boolean get() = destination.startsWith("https://") || destination.startsWith("http://")

        /** What stands for it where it is not drawn. */
        val label: String get() = description.ifEmpty { destination.ifEmpty { "image" } }
    }
}

/** Block-level Markdown the transcript renders: the block set the iOS app renders. */
sealed interface MarkdownBlock {
    data class Paragraph(val inline: List<Inline>) : MarkdownBlock

    data class Heading(val level: Int, val inline: List<Inline>) : MarkdownBlock

    data class Code(val language: String?, val text: String) : MarkdownBlock

    data class Quote(val blocks: List<MarkdownBlock>) : MarkdownBlock

    data class Listing(val ordered: Boolean, val items: List<List<MarkdownBlock>>) : MarkdownBlock

    data class Table(val header: List<List<Inline>>, val rows: List<List<List<Inline>>>) : MarkdownBlock

    data object Rule : MarkdownBlock
}

object MarkdownParser {
    private val parserNoSpans: Parser = buildParser(IncludeSourceSpans.NONE)
    private val parserBlockSpans: Parser = buildParser(IncludeSourceSpans.BLOCKS)
    private val parserFullSpans: Parser = buildParser(IncludeSourceSpans.BLOCKS_AND_INLINES)

    private val threadLink = Regex("thread:([\\w-]+)")

    private fun buildParser(sourceSpans: IncludeSourceSpans): Parser =
        Parser
            .builder()
            .extensions(
                listOf(
                    AutolinkExtension.create(),
                    TablesExtension.create(),
                    StrikethroughExtension.create(),
                    TaskListItemsExtension.create(),
                ),
            ).includeSourceSpans(sourceSpans)
            .build()

    /**
     * Inline source spans are only inspected for GitHub `#N` references (to distinguish escaped
     * `\#` and HTML entities) and to distinguish escaped `\[/]` from `- [/]` in-progress tasks.
     */
    internal fun needsInlineSpans(text: String): Boolean {
        if ('#' in text) return true
        if ('\\' !in text && '&' !in text) return false
        if ('&' in text) return true
        return '[' in text && '/' in text && ']' in text
    }

    internal fun parseDocument(
        text: String,
        includeBlockSpans: Boolean,
    ): Node {
        val parser =
            when {
                needsInlineSpans(text) -> parserFullSpans
                includeBlockSpans -> parserBlockSpans
                else -> parserNoSpans
            }
        return parser.parse(text)
    }

    internal fun convertTopLevel(
        source: String,
        document: Node,
        references: GitHubReferences?,
    ): ConvertedDocument = Converter(source, references).topLevel(document)

    internal class ConvertedDocument(
        val nodes: List<Node>,
        val blocks: List<MarkdownBlock>,
        val hasSkippedTopLevelNode: Boolean,
    )

    /**
     * The blocks of `text`. Bare web addresses become links, and so do GitHub pull request
     * references (`owner/repo#N`, and a bare `#N` in `repository`, the GitHub URL of the
     * thread's workspace), as on the desktop.
     */
    fun blocks(
        text: String,
        repository: String? = null,
    ): List<MarkdownBlock> {
        if (text.isEmpty()) return emptyList()
        val references =
            if ('#' in text) {
                GitHubReferences(text, GitHubReferences.repository(repository))
            } else {
                null
            }
        return Converter(text, references).blocks(parseDocument(text, includeBlockSpans = false))
    }

    private val pageLinks = LinkExtractor.builder().linkTypes(setOf(LinkType.URL)).build()

    /**
     * The https pages plain [text] names, by where each is. An error also names files and addresses
     * that only its computer can open, which are not among them.
     */
    fun httpsPages(text: String): List<IntRange> =
        pageLinks.extractLinks(text).map { it.beginIndex until it.endIndex }.filter { text.startsWith("https://", it.first) }

    /** The thread ID a link destination names, when it is a `thread:<id>` link. */
    fun threadReference(destination: String): String? = threadLink.matchEntire(destination)?.groupValues?.get(1)

    private fun isAsciiPunctuation(c: Char): Boolean =
        (c in '!'..'/') || (c in ':'..'@') || (c in '['..'`') || (c in '{'..'~')

    private class DecodedText(
        val text: String,
        val escapedHashes: Set<Int>,
    )

    private fun decodeEscapes(rawText: String): DecodedText {
        val sb = StringBuilder(rawText.length)
        var escaped: HashSet<Int>? = null
        var i = 0
        val len = rawText.length
        while (i < len) {
            val c = rawText[i]
            if (c == '\\' && i + 1 < len && isAsciiPunctuation(rawText[i + 1])) {
                val next = rawText[i + 1]
                if (next == '#') {
                    (escaped ?: HashSet<Int>().also { escaped = it }).add(sb.length)
                }
                sb.append(next)
                i += 2
            } else {
                sb.append(c)
                i += 1
            }
        }
        return DecodedText(sb.toString(), escaped ?: emptySet())
    }

    private class Converter(
        private val source: String,
        private val references: GitHubReferences?,
    ) {
        /** The Markdown a node was parsed from, one line per source span, or null without spans. */
        private fun raw(node: Node): String? {
            val spans = node.sourceSpans
            if (spans.isEmpty()) return null
            if (spans.size == 1) {
                val span = spans[0]
                return source.substring(span.inputIndex, (span.inputIndex + span.length).coerceAtMost(source.length))
            }
            val sb = StringBuilder()
            for (index in spans.indices) {
                if (index > 0) sb.append('\n')
                val span = spans[index]
                sb.append(source, span.inputIndex, (span.inputIndex + span.length).coerceAtMost(source.length))
            }
            return sb.toString()
        }

        /** Links the references in a text node of `container`, a paragraph or table cell. */
        private fun linker(container: Node): ((Text) -> List<Inline>)? {
            val refs = references ?: return null
            if (container.sourceSpans.isEmpty()) return null
            var ambiguous: Boolean? = null
            return linker@{ text ->
                val literal = text.literal
                if ('#' !in literal) return@linker listOf(Inline.Plain(literal))
                // The positions of escaped `#`s in the literal. Text whose source decodes to
                // something else, as an entity does, stays as written.
                val rawText = raw(text) ?: return@linker listOf(Inline.Plain(literal))
                val escaped: Set<Int>
                if ('\\' !in rawText) {
                    if (rawText != literal) return@linker listOf(Inline.Plain(literal))
                    escaped = emptySet()
                } else {
                    val decoded = decodeEscapes(rawText)
                    if (decoded.text != literal) return@linker listOf(Inline.Plain(literal))
                    escaped = decoded.escapedHashes
                }
                refs.link(literal, escaped) {
                    ambiguous ?: refs.ambiguous(raw(container)!!).also { ambiguous = it }
                }
            }
        }

        private fun convertBlock(child: Node): MarkdownBlock? =
            when (child) {
                is Paragraph -> MarkdownBlock.Paragraph(inline(child, linker(child)))
                is Heading -> MarkdownBlock.Heading(child.level, inline(child))
                is FencedCodeBlock ->
                    MarkdownBlock.Code(child.info?.trim()?.substringBefore(' ')?.ifEmpty { null }, child.literal.removeSuffix("\n"))
                is IndentedCodeBlock -> MarkdownBlock.Code(null, child.literal.removeSuffix("\n"))
                is HtmlBlock -> MarkdownBlock.Code("html", child.literal)
                is BlockQuote -> MarkdownBlock.Quote(blocks(child))
                is BulletList -> MarkdownBlock.Listing(false, items(child))
                is OrderedList -> MarkdownBlock.Listing(true, items(child))
                is TableBlock -> table(child)
                is ThematicBreak -> MarkdownBlock.Rule
                else -> null
            }

        fun topLevel(parent: Node): ConvertedDocument {
            val nodes = mutableListOf<Node>()
            val out = mutableListOf<MarkdownBlock>()
            var skipped = false
            var child = parent.firstChild
            while (child != null) {
                val block = convertBlock(child)
                if (block != null) {
                    nodes += child
                    out += block
                } else {
                    skipped = true
                }
                child = child.next
            }
            return ConvertedDocument(nodes, out, skipped)
        }

        fun blocks(parent: Node): List<MarkdownBlock> {
            val out = mutableListOf<MarkdownBlock>()
            var child = parent.firstChild
            while (child != null) {
                convertBlock(child)?.let { out += it }
                child = child.next
            }
            return out
        }

        private fun items(list: Node): List<List<MarkdownBlock>> {
            val out = mutableListOf<List<MarkdownBlock>>()
            var child = list.firstChild
            while (child != null) {
                if (child is ListItem) {
                    val marker = child.firstChild as? TaskListItemMarker
                    val blocks = blocks(child)
                    val first = blocks.firstOrNull()
                    val itemBlocks =
                        if (marker != null && first is MarkdownBlock.Paragraph) {
                            val box = Inline.Plain(if (marker.isChecked) "☑ " else "☐ ")
                            listOf(first.copy(inline = listOf(box) + first.inline)) + blocks.drop(1)
                        } else if (marker == null && first is MarkdownBlock.Paragraph) {
                            val inProgress = inProgressTask(child, first)
                            if (inProgress != null) listOf(inProgress) + blocks.drop(1) else blocks
                        } else {
                            blocks
                        }
                    out += itemBlocks
                }
                child = child.next
            }
            return out
        }

        /** Recognizes River Pilot's `- [/]` in-progress task-list step unless escaped (`\[/]`). */
        private fun inProgressTask(
            item: ListItem,
            paragraph: MarkdownBlock.Paragraph,
        ): MarkdownBlock.Paragraph? {
            val firstParagraph = item.firstChild as? Paragraph ?: return null
            val firstText = firstParagraph.firstChild as? Text ?: return null
            val literal = firstText.literal
            if (literal != "[/]" && !literal.startsWith("[/] ")) return null
            val rawStart = raw(firstText)
            if (rawStart != null && !rawStart.startsWith("[/]")) return null
            val head = paragraph.inline.firstOrNull() as? Inline.Plain ?: return null
            if (head.text != "[/]" && !head.text.startsWith("[/] ")) return null
            val rest = head.text.removePrefix("[/]").removePrefix(" ")
            val updated = buildList {
                add(Inline.Plain("◐ "))
                if (rest.isNotEmpty()) add(Inline.Plain(rest))
                addAll(paragraph.inline.drop(1))
            }
            return paragraph.copy(inline = updated)
        }

        private fun table(table: TableBlock): MarkdownBlock.Table {
            fun rows(section: Node?): List<List<List<Inline>>> {
                if (section == null) return emptyList()
                val result = mutableListOf<List<List<Inline>>>()
                var row = section.firstChild
                while (row != null) {
                    if (row is TableRow) {
                        val cells = mutableListOf<List<Inline>>()
                        var cell = row.firstChild
                        while (cell != null) {
                            if (cell is TableCell) cells += inline(cell, linker(cell))
                            cell = cell.next
                        }
                        result += cells
                    }
                    row = row.next
                }
                return result
            }
            var headSection: Node? = null
            var bodySection: Node? = null
            var child = table.firstChild
            while (child != null) {
                if (headSection == null && child is TableHead) headSection = child
                if (bodySection == null && child is TableBody) bodySection = child
                child = child.next
            }
            val head = rows(headSection)
            return MarkdownBlock.Table(head.firstOrNull().orEmpty(), rows(bodySection))
        }

        /**
         * The inline content of a container, with soft line breaks joined. `link` links the
         * references in its prose; link text, image descriptions and HTML stay as written.
         */
        private fun inline(
            parent: Node,
            link: ((Text) -> List<Inline>)? = null,
        ): List<Inline> {
            val out = mutableListOf<Inline>()
            var child = parent.firstChild
            while (child != null) {
                when (child) {
                    is Text ->
                        if (link != null) {
                            out.addAll(link(child))
                        } else {
                            out.add(Inline.Plain(child.literal))
                        }
                    is Code -> out.add(Inline.CodeSpan(child.literal))
                    is Emphasis -> out.add(Inline.Emphasized(inline(child, link)))
                    is StrongEmphasis -> out.add(Inline.Strong(inline(child, link)))
                    is Strikethrough -> out.add(Inline.Struck(inline(child, link)))
                    is Link -> out.add(Inline.Linked(child.destination, inline(child)))
                    is Image -> out.add(Inline.Picture(child.destination.orEmpty(), plain(inline(child))))
                    is SoftLineBreak -> out.add(Inline.Plain(" "))
                    is HardLineBreak -> out.add(Inline.Plain("\n"))
                    is HtmlInline -> out.add(Inline.Plain(child.literal))
                    else -> out.add(Inline.Plain(plain(inline(child))))
                }
                child = child.next
            }
            return out
        }
    }

    fun plain(inline: List<Inline>): String =
        inline.joinToString("") {
            when (it) {
                is Inline.Plain -> it.text
                is Inline.CodeSpan -> it.text
                is Inline.Emphasized -> plain(it.children)
                is Inline.Strong -> plain(it.children)
                is Inline.Struck -> plain(it.children)
                is Inline.Linked -> plain(it.children)
                is Inline.Picture -> it.label
            }
        }

    /** The pictures in `inline`, in reading order, those inside a link or emphasis too. */
    fun pictures(inline: List<Inline>): List<Inline.Picture> =
        inline.flatMap {
            when (it) {
                is Inline.Picture -> listOf(it)
                is Inline.Emphasized -> pictures(it.children)
                is Inline.Strong -> pictures(it.children)
                is Inline.Struck -> pictures(it.children)
                is Inline.Linked -> pictures(it.children)
                is Inline.Plain, is Inline.CodeSpan -> emptyList()
            }
        }
}

/**
 * Incremental Markdown parser for append-only streaming replies.
 *
 * Produces an AST strictly equal to [MarkdownParser.blocks] on every call while reusing completed
 * leading [MarkdownBlock] instances by reference (`===`) across append-only deltas. Falls back
 * transparently to a full parse whenever earlier text changes, a link reference definition marker
 * appears outside code blocks, or the document's GitHub repository table changes.
 *
 * Single-threaded: keep one instance per streaming view or caller.
 */
class StreamingMarkdownParser(
    repository: String? = null,
) {
    private val workspace: GitHubReferences.Repository? = GitHubReferences.repository(repository)
    private var lastText: String = ""
    private var lastBlocks: List<MarkdownBlock> = emptyList()
    private var stablePrefixEnd: Int = 0
    private val prefixBlocks = mutableListOf<MarkdownBlock>()
    private var prefixRepoScan: GitHubReferences.RepoScan = GitHubReferences.RepoScan.EMPTY
    private var prefixRefs: GitHubReferences? = null
    private var prefixRefsScan: GitHubReferences.RepoScan = GitHubReferences.RepoScan.EMPTY
    private var prefixHasHash: Boolean = false
    private var prefixHasRefDefMarker: Boolean = false

    fun parse(text: String): List<MarkdownBlock> {
        if (text === lastText || (text.length == lastText.length && text == lastText)) return lastBlocks
        if (text.isEmpty()) {
            reset()
            return emptyList()
        }
        if (
            stablePrefixEnd > 0 &&
            !prefixHasRefDefMarker &&
            text.length >= lastText.length &&
            text.regionMatches(0, lastText, 0, lastText.length)
        ) {
            val incremental = tryParseTail(text)
            if (incremental != null) return incremental
        }
        return parseFull(text)
    }

    private fun reset() {
        lastText = ""
        lastBlocks = emptyList()
        stablePrefixEnd = 0
        prefixBlocks.clear()
        prefixRepoScan = GitHubReferences.RepoScan.EMPTY
        prefixRefs = null
        prefixRefsScan = GitHubReferences.RepoScan.EMPTY
        prefixHasHash = false
        prefixHasRefDefMarker = false
    }

    private fun tryParseTail(text: String): List<MarkdownBlock>? {
        val tail = text.substring(stablePrefixEnd)
        if ("]:" in tail) return null
        val tailScan = GitHubReferences.scan(tail)
        val fullScan = prefixRepoScan.merge(tailScan)
        val tailHasHash = '#' in tail
        val activeRefs: GitHubReferences? =
            if (prefixHasHash) {
                val existing = prefixRefs
                if (existing != null && fullScan == prefixRefsScan) {
                    existing
                } else {
                    val candidate = GitHubReferences(workspace, fullScan)
                    if (existing == null || !candidate.sameTableAs(existing)) return null
                    candidate
                }
            } else if (tailHasHash) {
                val existing = prefixRefs
                if (existing != null && fullScan == prefixRefsScan) {
                    existing
                } else {
                    GitHubReferences(workspace, fullScan)
                }
            } else {
                null
            }

        val doc = MarkdownParser.parseDocument(tail, includeBlockSpans = true)
        val converted = MarkdownParser.convertTopLevel(tail, doc, activeRefs)
        val split =
            if (!converted.hasSkippedTopLevelNode) {
                findSafeSplit(tail, converted.nodes)
            } else {
                null
            }

        val result: List<MarkdownBlock>
        if (split != null && !hasRefDefMarkerOutsideCode(tail, split.offset, converted.nodes, split.commitCount)) {
            for (i in 0 until split.commitCount) {
                prefixBlocks += converted.blocks[i]
            }
            val committedSlice = tail.substring(0, split.offset)
            prefixRepoScan = prefixRepoScan.merge(GitHubReferences.scan(committedSlice))
            val committedHasHash = '#' in committedSlice
            if (committedHasHash) prefixHasHash = true
            if (prefixHasHash) {
                prefixRefs = activeRefs ?: GitHubReferences(workspace, fullScan)
                prefixRefsScan = fullScan
            }
            stablePrefixEnd += split.offset
            val tailRemaining = converted.blocks.size - split.commitCount
            result =
                ArrayList<MarkdownBlock>(prefixBlocks.size + tailRemaining).apply {
                    addAll(prefixBlocks)
                    for (i in split.commitCount until converted.blocks.size) {
                        add(converted.blocks[i])
                    }
                }
        } else {
            result =
                ArrayList<MarkdownBlock>(prefixBlocks.size + converted.blocks.size).apply {
                    addAll(prefixBlocks)
                    addAll(converted.blocks)
                }
        }

        lastText = text
        lastBlocks = result
        return result
    }

    private fun parseFull(text: String): List<MarkdownBlock> {
        reset()
        val hasHash = '#' in text
        val fullScan = if (hasHash) GitHubReferences.scan(text) else GitHubReferences.RepoScan.EMPTY
        val fullRefs = if (hasHash) GitHubReferences(workspace, fullScan) else null
        val doc = MarkdownParser.parseDocument(text, includeBlockSpans = true)
        val converted = MarkdownParser.convertTopLevel(text, doc, fullRefs)
        val split =
            if (!converted.hasSkippedTopLevelNode) {
                findSafeSplit(text, converted.nodes)
            } else {
                null
            }
        if (split != null) {
            val refDefInPrefix = hasRefDefMarkerOutsideCode(text, split.offset, converted.nodes, split.commitCount)
            if (refDefInPrefix) {
                prefixHasRefDefMarker = true
            } else if (text.indexOf("]:", split.offset) < 0) {
                for (i in 0 until split.commitCount) {
                    prefixBlocks += converted.blocks[i]
                }
                val committedSlice = text.substring(0, split.offset)
                prefixRepoScan = GitHubReferences.scan(committedSlice)
                prefixHasHash = '#' in committedSlice
                if (prefixHasHash) {
                    prefixRefs = fullRefs
                    prefixRefsScan = fullScan
                }
                stablePrefixEnd = split.offset
            }
        }
        lastText = text
        lastBlocks = converted.blocks
        return converted.blocks
    }

    private data class SplitPoint(
        val commitCount: Int,
        val offset: Int,
    )

    companion object {
        private fun findSafeSplit(
            segment: String,
            topNodes: List<Node>,
        ): SplitPoint? {
            val count = topNodes.size
            if (count < 2) return null
            for (m in count - 1 downTo 1) {
                val prev = topNodes[m - 1]
                val next = topNodes[m]
                val prevRange = spanRange(prev) ?: continue
                val nextRange = spanRange(next) ?: continue
                val prevEnd = prevRange.second
                val nextLineStart = lineStartOffset(segment, nextRange.first)
                if (nextLineStart < prevEnd) continue
                if (!hasBlankOnlyGap(segment, prevEnd, nextLineStart)) continue
                // Lists and indented code blocks can absorb a following block across a blank line
                // while the following block's first line is still incomplete (e.g., `1. a\n\n2` + `. b`).
                if (prev is BulletList || prev is OrderedList || prev is IndentedCodeBlock) {
                    if (m == count - 1 && !hasLineBreakFrom(segment, nextLineStart)) continue
                }
                return SplitPoint(commitCount = m, offset = nextLineStart)
            }
            return null
        }

        private fun spanRange(node: Node): Pair<Int, Int>? {
            val spans = node.sourceSpans
            if (
                spans.isNotEmpty() &&
                node !is BlockQuote &&
                node !is BulletList &&
                node !is OrderedList &&
                node !is TableBlock
            ) {
                var minStart = Int.MAX_VALUE
                var maxEnd = Int.MIN_VALUE
                for (span in spans) {
                    val start = span.inputIndex
                    val end = start + span.length
                    if (start < minStart) minStart = start
                    if (end > maxEnd) maxEnd = end
                }
                return if (minStart <= maxEnd) minStart to maxEnd else null
            }
            var minStart = Int.MAX_VALUE
            var maxEnd = Int.MIN_VALUE

            fun visit(current: Node) {
                for (span in current.sourceSpans) {
                    val start = span.inputIndex
                    val end = start + span.length
                    if (start < minStart) minStart = start
                    if (end > maxEnd) maxEnd = end
                }
                var child = current.firstChild
                while (child != null) {
                    visit(child)
                    child = child.next
                }
            }

            visit(node)
            return if (minStart <= maxEnd) minStart to maxEnd else null
        }

        private fun lineStartOffset(
            text: String,
            index: Int,
        ): Int {
            var i = index.coerceIn(0, text.length)
            while (i > 0) {
                val prev = text[i - 1]
                if (prev == '\n' || prev == '\r') break
                i--
            }
            return i
        }

        private fun hasBlankOnlyGap(
            text: String,
            prevEnd: Int,
            nextLineStart: Int,
        ): Boolean {
            if (nextLineStart <= 0 || nextLineStart >= text.length) return false
            if (text[nextLineStart] == '\n' && text[nextLineStart - 1] == '\r') return false
            var i = prevEnd
            while (i < nextLineStart && (text[i] == ' ' || text[i] == '\t')) i++
            if (i >= nextLineStart) return false
            if (text[i] == '\r') {
                i++
                if (i < nextLineStart && text[i] == '\n') i++
            } else if (text[i] == '\n') {
                i++
            } else {
                return false
            }
            if (i >= nextLineStart) return false
            var blankLines = 0
            while (i < nextLineStart) {
                while (i < nextLineStart && (text[i] == ' ' || text[i] == '\t')) i++
                if (i >= nextLineStart) return false
                if (text[i] == '\r') {
                    i++
                    if (i < nextLineStart && text[i] == '\n') i++
                    blankLines++
                } else if (text[i] == '\n') {
                    i++
                    blankLines++
                } else {
                    return false
                }
            }
            return blankLines >= 1 && i == nextLineStart
        }

        private fun hasLineBreakFrom(
            text: String,
            start: Int,
        ): Boolean {
            for (i in start until text.length) {
                val c = text[i]
                if (c == '\n' || c == '\r') return true
            }
            return false
        }

        private fun hasRefDefMarkerOutsideCode(
            segment: String,
            limit: Int,
            topNodes: List<Node>,
            commitCount: Int,
        ): Boolean {
            var pos = 0
            var nodeIndex = 0
            var currentCodeStart = -1
            var currentCodeEnd = -1
            while (pos < limit) {
                val found = segment.indexOf("]:", pos)
                if (found < 0 || found >= limit) return false
                // Advance monotonically across committed code blocks, computing each range at most once.
                while (currentCodeEnd <= found && nodeIndex < commitCount) {
                    val node = topNodes[nodeIndex++]
                    if (node is FencedCodeBlock || node is IndentedCodeBlock) {
                        val range = spanRange(node) ?: continue
                        currentCodeStart = range.first
                        currentCodeEnd = range.second
                    }
                }
                if (found >= currentCodeStart && found + 2 <= currentCodeEnd) {
                    pos = currentCodeEnd
                } else {
                    return true
                }
            }
            return false
        }
    }
}
