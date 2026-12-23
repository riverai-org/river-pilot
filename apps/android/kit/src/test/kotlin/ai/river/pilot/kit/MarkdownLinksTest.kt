package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

/** Which text in a reply becomes a link, as the desktop links it. */
class MarkdownLinksTest {
    private val repository = "https://github.com/acme/webapp"


    private fun links(
        text: String,
        repository: String? = this.repository,
    ): List<Pair<String, String>> {
        val found = mutableListOf<Pair<String, String>>()

        fun walk(inline: List<Inline>) {
            for (part in inline) {
                when (part) {
                    is Inline.Linked -> found += MarkdownParser.plain(part.children) to part.destination
                    is Inline.Emphasized -> walk(part.children)
                    is Inline.Strong -> walk(part.children)
                    is Inline.Struck -> walk(part.children)
                    is Inline.Plain, is Inline.CodeSpan, is Inline.Picture -> {}
                }
            }
        }

        fun blocks(blocks: List<MarkdownBlock>) {
            for (block in blocks) {
                when (block) {
                    is MarkdownBlock.Paragraph -> walk(block.inline)
                    is MarkdownBlock.Heading -> walk(block.inline)
                    is MarkdownBlock.Quote -> blocks(block.blocks)
                    is MarkdownBlock.Listing -> block.items.forEach(::blocks)
                    is MarkdownBlock.Table -> (listOf(block.header) + block.rows).flatten().forEach(::walk)
                    is MarkdownBlock.Code, MarkdownBlock.Rule -> {}
                }
            }
        }
        blocks(MarkdownParser.blocks(text, repository))
        return found
    }

    @Test
    fun bareWebAddressesBecomeLinks() {
        assertEquals(
            listOf(
                "https://github.com/acme/webapp/pull/19354" to "https://github.com/acme/webapp/pull/19354",
                "#7" to "$repository/pull/7",
            ),
            links("Opened https://github.com/acme/webapp/pull/19354, then #7."),
        )
    }

    // The cases below are the desktop's `tests/pr-links.test.tsx`, so both clients link alike.

    @Test
    fun bareReferencesLinkInProseEmphasisListsAndQuotations() {
        assertEquals(
            listOf("1234", "55", "76", "88", "999", "3").map { "#$it" to "$repository/pull/$it" },
            links("Ready #1234, **#55** and *#76*.\n\n- (#88)\n\n> 見て #999\n\n| PR |\n|---|\n| #3 |"),
        )
    }

    @Test
    fun codeHeadingsLinksImagesAndEscapedReferencesStayAsWritten() {
        val text =
            listOf(
                "# Heading #101",
                "Setext #102\n---",
                "`#103`",
                "```\n#104\n```",
                "    #105",
                "[#106](https://example.com) and [#107][ref]",
                "[ref]: https://example.org",
                "![#108](image.png)",
                "\\#109 and #110",
                "<div>#111</div>",
            ).joinToString("\n\n")
        assertEquals(
            listOf("#106" to "https://example.com", "#107" to "https://example.org", "#110" to "$repository/pull/110"),
            links(text),
        )
        for (malformed in listOf("#0 #0123 #123abc word#123 ##123 /#123 #123/path #123-branch #9007199254740992", "&#35;123 &num;456 \\#789")) {
            assertEquals(emptyList(), links(malformed), malformed)
        }
    }

    @Test
    fun aMissingOrUnsafeWorkspaceLinksNoBareNumber() {
        for (workspace in listOf(null, "https://evil.example/org/repo", "https://user@github.com/org/repo", "https://github.com/org/repo/pull/1", "https://github.com/org/..")) {
            assertEquals(emptyList(), links("Ready #1234", workspace), "$workspace")
        }
        assertEquals(listOf("acme/tools#12" to "https://github.com/acme/tools/pull/12"), links("See acme/tools#12.", repository = null))
    }

    @Test
    fun crossRepositoryReferencesLinkToTheirRepository() {
        val infra = "https://github.com/acme/infra"
        assertEquals(
            listOf(
                "#42" to "$infra/pull/42",
                "infra #43" to "$infra/pull/43",
                "#109" to "$repository/pull/109",
                "acme/charts#7" to "https://github.com/acme/charts/pull/7",
                "other-org/webapp #8" to "https://github.com/other-org/webapp/pull/8",
            ),
            links(
                listOf(
                    "Merged infra [#42]($infra/pull/42) and #108.",
                    "- On hold: infra #43 and #44.",
                    "- Next: #109.",
                    "- See acme/charts#7 and other-org/webapp #8.",
                ).joinToString("\n\n"),
            ),
        )
        assertEquals(listOf("tools" to "https://github.com/acme/tools", "tools #12" to "https://github.com/acme/tools/pull/12"), links("[tools](https://github.com/acme/tools)\n\nFixed tools #12"))
        assertEquals(emptyList(), links("Fixed #13 ![logo](https://github.com/acme/tools)"))
    }

    @Test
    fun repositoryNamesMayEndInAHyphenOrPeriod() {
        assertEquals(
            listOf("#12" to "https://github.com/acme/service-/pull/12", "acme/tools-#3" to "https://github.com/acme/tools-/pull/3"),
            links("Ready #12.\n\nSee acme/tools-#3.", "https://github.com/acme/service-"),
        )
        assertEquals(listOf("#12" to "https://github.com/acme/service./pull/12"), links("Ready #12", "https://github.com/acme/service."))
        assertEquals(
            listOf("https://github.com/acme/service-" to "https://github.com/acme/service-", "service- #4" to "https://github.com/acme/service-/pull/4"),
            links("See https://github.com/acme/service-. Then service- #4 and #5."),
        )
    }

    @Test
    fun aQualifiedReferenceMakesAShortNameAmbiguous() {
        assertEquals(listOf("other-org/webapp#7" to "https://github.com/other-org/webapp/pull/7"), links("other-org/webapp#7 and webapp#8"))
        assertEquals(emptyList(), links("Working in other-org/webapp: webapp#8 is ready."))
        assertEquals(emptyList(), links("Working in other-org/webapp: webapp #8 is ready."))
        assertEquals(listOf("#9" to "$repository/pull/9"), links("Working in other-org/webapp: #8 is ready.\n\nNext: #9."))
        // A path-like `owner/repo` never becomes a link target; its name stays ambiguous.
        assertEquals(emptyList(), links("Edited apps/river-pilot, see river-pilot #9."))
    }

    @Test
    fun threadMentionsAreThreadReferences() {
        val mentioned = links("Ask [@Review relay](thread:22222222-2222-4222-8222-222222222222).")
        assertEquals(listOf("@Review relay" to "thread:22222222-2222-4222-8222-222222222222"), mentioned)
        assertEquals("22222222-2222-4222-8222-222222222222", MarkdownParser.threadReference(mentioned[0].second))
        assertNull(MarkdownParser.threadReference("https://example.com/thread:1"))
        assertNull(MarkdownParser.threadReference("thread:a b"))
    }

    @Test
    fun taskListsRenderPendingInProgressAndCompletedMarkers() {
        val blocks = MarkdownParser.blocks("- [x] Done\n- [/] Working on it\n- [ ] Later\n- \\[/] Escaped")
        val listing = blocks.single() as MarkdownBlock.Listing
        val lines = listing.items.map { MarkdownParser.plain((it.single() as MarkdownBlock.Paragraph).inline) }
        assertEquals(listOf("☑ Done", "◐ Working on it", "☐ Later", "[/] Escaped"), lines)
    }

    @Test
    fun plainTextLinksOnlyTheHttpsPagesItNames() {
        val text =
            """
            Your Example account is blocked. Submit an appeal: https://svc.example/appeal
            See src/main.rs:12 and http://127.0.0.1:8080/x, or thread:abc (https://svc.example/help).
            """.trimIndent()
        val pages = MarkdownParser.httpsPages(text).map(text::substring)
        assertEquals(listOf("https://svc.example/appeal", "https://svc.example/help"), pages)
        assertEquals(emptyList(), MarkdownParser.httpsPages(""))
    }
}
