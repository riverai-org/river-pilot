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
    private val parser: Parser =
        Parser
            .builder()
            .extensions(
                listOf(
                    AutolinkExtension.create(),
                    TablesExtension.create(),
                    StrikethroughExtension.create(),
                    TaskListItemsExtension.create(),
                ),
            ).includeSourceSpans(IncludeSourceSpans.BLOCKS_AND_INLINES)
            .build()

    private val threadLink = Regex("thread:([\\w-]+)")

    private val backslashEscape = Regex("\\\\[!-/:-@\\[-`{-~]")

    /**
     * The blocks of `text`. Bare web addresses become links, and so do GitHub pull request
     * references (`owner/repo#N`, and a bare `#N` in `repository`, the GitHub URL of the
     * thread's workspace), as on the desktop.
     */
    fun blocks(
        text: String,
        repository: String? = null,
    ): List<MarkdownBlock> = Converter(text, GitHubReferences(text, GitHubReferences.repository(repository))).blocks(parser.parse(text))

    /** The thread ID a link destination names, when it is a `thread:<id>` link. */
    fun threadReference(destination: String): String? = threadLink.matchEntire(destination)?.groupValues?.get(1)

    private fun Node.children(): Sequence<Node> = generateSequence(firstChild) { it.next }

    private class Converter(
        private val source: String,
        private val references: GitHubReferences,
    ) {
        /** The Markdown a node was parsed from, one line per source span, or null without spans. */
        private fun raw(node: Node): String? =
            node.sourceSpans.takeIf { it.isNotEmpty() }?.joinToString("\n") { span ->
                source.substring(span.inputIndex, (span.inputIndex + span.length).coerceAtMost(source.length))
            }

        /** Links the references in a text node of `container`, a paragraph or table cell. */
        private fun linker(container: Node): (Text) -> List<Inline> {
            val ambiguous = references.ambiguous(raw(container) ?: return { listOf(Inline.Plain(it.literal)) })
            return linker@{ text ->
                // The positions of escaped `#`s in the literal. Text whose source decodes to
                // something else, as an entity does, stays as written.
                val escaped = HashSet<Int>()
                var removed = 0
                val decoded =
                    raw(text)?.replace(backslashEscape) { match ->
                        if (match.value[1] == '#') escaped += match.range.first - removed
                        removed += 1
                        match.value.substring(1)
                    }
                if (decoded != text.literal) return@linker listOf(Inline.Plain(text.literal))
                references.link(text.literal, escaped, ambiguous)
            }
        }

        fun blocks(parent: Node): List<MarkdownBlock> =
            parent.children().mapNotNull { child ->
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
            }.toList()

        private fun items(list: Node): List<List<MarkdownBlock>> =
            list.children().filterIsInstance<ListItem>().map { item ->
                val marker = item.firstChild as? TaskListItemMarker
                val blocks = blocks(item)
                val first = blocks.firstOrNull()
                if (marker != null && first is MarkdownBlock.Paragraph) {
                    val box = Inline.Plain(if (marker.isChecked) "☑ " else "☐ ")
                    listOf(first.copy(inline = listOf(box) + first.inline)) + blocks.drop(1)
                } else if (marker == null && first is MarkdownBlock.Paragraph) {
                    val inProgress = inProgressTask(item, first)
                    if (inProgress != null) listOf(inProgress) + blocks.drop(1) else blocks
                } else {
                    blocks
                }
            }.toList()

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
            fun rows(section: Node?): List<List<List<Inline>>> =
                section?.children()?.filterIsInstance<TableRow>()?.map { row ->
                    row.children().filterIsInstance<TableCell>().map { inline(it, linker(it)) }.toList()
                }?.toList().orEmpty()
            val head = rows(table.children().firstOrNull { it is TableHead })
            return MarkdownBlock.Table(head.firstOrNull().orEmpty(), rows(table.children().firstOrNull { it is TableBody }))
        }

        /**
         * The inline content of a container, with soft line breaks joined. `link` links the
         * references in its prose; link text, image descriptions and HTML stay as written.
         */
        private fun inline(
            parent: Node,
            link: ((Text) -> List<Inline>)? = null,
        ): List<Inline> =
            parent.children().flatMap { child ->
                when (child) {
                    is Text ->
                        link?.invoke(child) ?: listOf(Inline.Plain(child.literal))
                    is Code -> listOf(Inline.CodeSpan(child.literal))
                    is Emphasis -> listOf(Inline.Emphasized(inline(child, link)))
                    is StrongEmphasis -> listOf(Inline.Strong(inline(child, link)))
                    is Strikethrough -> listOf(Inline.Struck(inline(child, link)))
                    is Link -> listOf(Inline.Linked(child.destination, inline(child)))
                    is Image -> listOf(Inline.Picture(child.destination.orEmpty(), plain(inline(child))))
                    is SoftLineBreak -> listOf(Inline.Plain(" "))
                    is HardLineBreak -> listOf(Inline.Plain("\n"))
                    is HtmlInline -> listOf(Inline.Plain(child.literal))
                    else -> listOf(Inline.Plain(plain(inline(child))))
                }
            }.toList()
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
