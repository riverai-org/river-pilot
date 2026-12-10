package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class MarkdownBlocksTest {
    @Test
    fun blocksParsesHeadingsCodeQuotesListsTablesRulesAndBreaks() {
        val markdown =
            listOf(
                    "## Section Title",
                    "Line one  \nLine two\nsoft join with ~~struck~~ and `code`",
                    "```kotlin extra-info\nval x = 1\n```",
                    "    indented()",
                    "> Quoted line",
                    "1. First\n2. Second",
                    "| Col A | Col B |\n| --- | --- |\n| one | two |",
                    "---",
                    "<div>raw</div>",
                )
                .joinToString("\n\n")

        val blocks = MarkdownParser.blocks(markdown)

        val heading = blocks[0] as MarkdownBlock.Heading
        assertEquals(2, heading.level)
        assertEquals("Section Title", MarkdownParser.plain(heading.inline))

        val paragraph = blocks[1] as MarkdownBlock.Paragraph
        assertEquals(
            "Line one\nLine two soft join with struck and code",
            MarkdownParser.plain(paragraph.inline),
        )
        assertTrue(paragraph.inline.any { it is Inline.Struck })
        assertTrue(paragraph.inline.any { it is Inline.CodeSpan && it.text == "code" })

        val fenced = blocks[2] as MarkdownBlock.Code
        assertEquals("kotlin", fenced.language)
        assertEquals("val x = 1", fenced.text)

        val indented = blocks[3] as MarkdownBlock.Code
        assertEquals(null, indented.language)
        assertEquals("indented()", indented.text)

        val quote = blocks[4] as MarkdownBlock.Quote
        assertEquals(
            "Quoted line",
            MarkdownParser.plain((quote.blocks.single() as MarkdownBlock.Paragraph).inline),
        )

        val ordered = blocks[5] as MarkdownBlock.Listing
        assertTrue(ordered.ordered)
        assertEquals(2, ordered.items.size)

        val table = blocks[6] as MarkdownBlock.Table
        assertEquals(listOf("Col A", "Col B"), table.header.map(MarkdownParser::plain))
        assertEquals(listOf(listOf("one", "two")), table.rows.map { it.map(MarkdownParser::plain) })

        assertEquals(MarkdownBlock.Rule, blocks[7])

        val html = blocks[8] as MarkdownBlock.Code
        assertEquals("html", html.language)
        assertTrue(html.text.contains("<div>raw</div>"))
    }

    @Test
    fun picturesExtractsInReadingOrderAndDistinguishesRemoteAndLabels() {
        val markdown =
            "Start ![Chart](out/chart.png) *![Nested](https://example.com/a.png)* " +
                "[![](pic.webp)](https://example.com) ![]( )"
        val paragraph = MarkdownParser.blocks(markdown).single() as MarkdownBlock.Paragraph
        val pictures = MarkdownParser.pictures(paragraph.inline)

        assertEquals(4, pictures.size)
        assertEquals("out/chart.png", pictures[0].destination)
        assertFalse(pictures[0].isRemote)
        assertEquals("Chart", pictures[0].label)

        assertEquals("https://example.com/a.png", pictures[1].destination)
        assertTrue(pictures[1].isRemote)
        assertEquals("Nested", pictures[1].label)

        assertEquals("pic.webp", pictures[2].destination)
        assertEquals("pic.webp", pictures[2].label)

        assertEquals("image", pictures[3].label)
    }
}
