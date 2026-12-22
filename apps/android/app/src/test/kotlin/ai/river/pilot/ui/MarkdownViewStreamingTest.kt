package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.kit.GitHubReferences
import ai.river.pilot.kit.MarkdownBlock
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.UsageEvent
import ai.river.pilot.kit.UsageSink
import android.app.Application
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.UriHandler
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.style.TextDecoration
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], application = Application::class, qualifiers = "w360dp")
class MarkdownViewStreamingTest {
    @get:Rule val compose = createComposeRule()

    private val repository = "https://github.com/acme/webapp"

    @Test
    fun streamingMarkdownViewMatchesFullRenderAndPreservesCompletedBlockState() {
        val fullText =
            """
            ## Summary

            Reviewed #42 with **bold** and `inline()`.

            ```kotlin
            val answer = 42
            ```

            - [x] Done
            - [/] Working
            - [ ] Next

            | Key | Value |
            | --- | --- |
            | PR | #43 |

            > Final note on https://github.com/acme/infra/pull/7.
            """
                .trimIndent()

        var streamedText by mutableStateOf("## Summary\n\nReviewed #42")
        compose.setContent {
            RiverPilotTheme {
                CompositionLocalProvider(
                    LocalMarkdownLinks provides MarkdownLinks(repository = repository)
                ) {
                    MarkdownView(streamedText)
                }
            }
        }
        compose.waitForIdle()

        // Stream through intermediate deltas up to the completed code block, tap Copy, then keep
        // streaming.
        val codeEnd = fullText.indexOf("- [x]")
        streamedText = fullText.substring(0, codeEnd + 10)
        compose.waitForIdle()
        compose.onNodeWithContentDescription("Copy").performClick()
        compose.waitForIdle()
        compose.onNodeWithContentDescription("Copied").assertIsDisplayed()

        // Continue streaming remaining tokens in small steps.
        var cursor = codeEnd + 10
        while (cursor < fullText.length) {
            cursor = (cursor + 17).coerceAtMost(fullText.length)
            streamedText = fullText.substring(0, cursor)
            compose.waitForIdle()
        }

        // Verify all rendered blocks are present and the completed code block kept its Copied
        // state.
        compose.onNodeWithText("Summary").assertIsDisplayed()
        compose.onNodeWithText("Reviewed #42 with bold and inline().").assertIsDisplayed()
        compose.onNodeWithText("val answer = 42").assertIsDisplayed()
        compose.onNodeWithContentDescription("Copied").assertIsDisplayed()
        compose.onNodeWithText("☑ Done").assertIsDisplayed()
        compose.onNodeWithText("◐ Working").assertIsDisplayed()
        compose.onNodeWithText("☐ Next").assertIsDisplayed()
        compose.onNodeWithText("#43").assertIsDisplayed()
        compose
            .onNodeWithText("Final note on https://github.com/acme/infra/pull/7.")
            .assertIsDisplayed()

        // Verify GitHub PR link URL on the streamed paragraph matches the repository.
        val linkText = extractLinks(compose.onNodeWithText("Reviewed #42 with bold and inline()."))
        assertEquals(listOf("$repository/pull/42"), linkText)
    }

    @Test
    fun productionMarkdownViewSkipsCompletedBlocksAcrossStreamingDeltas() {
        val compositionsByKind = mutableMapOf<String, Int>()
        var text by
            mutableStateOf(
                "## Title\n\nFirst completed paragraph #1.\n\n```kotlin\nval x = 1\n```\n\nTail start"
            )

        compose.setContent {
            RiverPilotTheme {
                CompositionLocalProvider(
                    LocalMarkdownLinks provides MarkdownLinks(repository = repository),
                    LocalMarkdownBlockObserver provides
                        { block ->
                            val key =
                                when (block) {
                                    is MarkdownBlock.Heading -> "heading"
                                    is MarkdownBlock.Code -> "code"
                                    is MarkdownBlock.Paragraph -> {
                                        val first =
                                            (block.inline.firstOrNull()
                                                    as? ai.river.pilot.kit.Inline.Plain)
                                                ?.text
                                                .orEmpty()
                                        if (first.startsWith("First")) "completed-paragraph"
                                        else "tail-paragraph"
                                    }
                                    else -> block::class.simpleName.orEmpty()
                                }
                            compositionsByKind[key] = (compositionsByKind[key] ?: 0) + 1
                        },
                ) {
                    MarkdownView(text)
                }
            }
        }
        compose.waitForIdle()
        assertEquals(
            mapOf("heading" to 1, "completed-paragraph" to 1, "code" to 1, "tail-paragraph" to 1),
            compositionsByKind,
        )

        // Append 25 streaming deltas to the active tail paragraph.
        repeat(25) { step ->
            text = "$text token$step"
            compose.waitForIdle()
        }

        // Completed heading, paragraph, and code block must never recompose; only the active tail
        // recomposes.
        assertEquals(1, compositionsByKind["heading"])
        assertEquals(1, compositionsByKind["completed-paragraph"])
        assertEquals(1, compositionsByKind["code"])
        assertEquals(26, compositionsByKind["tail-paragraph"])
    }

    @Test
    fun onlySuccessfulMessageLinksReportTheirKind() {
        val events = mutableListOf<UsageEvent>()
        val model =
            AppModel(
                RuntimeEnvironment.getApplication(),
                network = {},
                createUsage = { UsageSink { events.add(it) } },
            )
        val handler =
            object : UriHandler {
                override fun openUri(uri: String) {
                    require(!uri.endsWith("unhandled"))
                }
            }
        var inMessage by mutableStateOf(false)
        try {
            compose.runOnUiThread { model.foregrounded() }
            compose.setContent {
                RiverPilotTheme {
                    CompositionLocalProvider(LocalUriHandler provides handler) {
                        ThreadLinks(
                            model,
                            ThreadKey("private-host", "source"),
                            reportMessageLinks = inMessage,
                        ) {
                            MarkdownView(
                                "[site](https://example.org/private) [pr]($repository/pull/43) [files]($repository/pull/43/files?x=2#diff) [bad](https://example.org/unhandled) [task](thread:private)"
                            )
                        }
                    }
                }
            }
            fun links() =
                compose
                    .onNodeWithText("site pr files bad task")
                    .fetchSemanticsNode()
                    .config[SemanticsProperties.Text]
                    .single()
            // A document uses the same Markdown renderer but its web taps are not message events.
            val document = links()
            assertEquals(
                null,
                document.getLinkAnnotations(0, document.length).first().item.linkInteractionListener,
            )
            compose.runOnIdle { inMessage = true }
            val text = links()
            assertEquals(listOf(UsageEvent.AppOpened), events)
            compose.runOnIdle {
                for (range in text.getLinkAnnotations(0, text.length)) {
                    range.item.linkInteractionListener!!.onClick(range.item)
                }
            }
            assertEquals(
                listOf(UsageEvent.LinkKind.Web, UsageEvent.LinkKind.Pr, UsageEvent.LinkKind.Pr),
                events.filterIsInstance<UsageEvent.LinkOpened>().map { it.kind },
            )
        } finally {
            runBlocking { model.close() }
        }
    }

    @Test
    fun wrappedThreadPillKeepsItsLinkAndSelectableTextNextToCode() {
        val title = "@Design review with a long name that wraps onto another line"
        var opened: String? = null
        compose.setContent {
            RiverPilotTheme {
                CompositionLocalProvider(
                    LocalMarkdownLinks provides MarkdownLinks(openThread = { opened = it })
                ) {
                    MarkdownView("See **[$title](thread:design)** and `docs/notes`.")
                }
            }
        }
        val text = compose.onNodeWithText("See $title and docs/notes.").fetchSemanticsNode()
        val annotated = text.config[SemanticsProperties.Text].single()
        val range = annotated.getLinkAnnotations(0, annotated.length).single()
        assertEquals(title, annotated.text.substring(range.start, range.end))
        val link = range.item as LinkAnnotation.Clickable
        assertEquals(TextDecoration.None, link.styles?.style?.textDecoration)
        compose.runOnIdle { link.linkInteractionListener!!.onClick(link) }
        assertEquals("design", opened)
    }

    @Test
    fun streamingAmbiguityFlipUpdatesEarlierBlockRenderedLinks() {
        var text by mutableStateOf("Fixed tools #12.\n\nMiddle paragraph.")
        compose.setContent {
            RiverPilotTheme {
                CompositionLocalProvider(
                    LocalMarkdownLinks provides MarkdownLinks(repository = repository)
                ) {
                    MarkdownView(text)
                }
            }
        }
        compose.waitForIdle()
        assertEquals(
            listOf("$repository/pull/12"),
            extractLinks(compose.onNodeWithText("Fixed tools #12.")),
        )

        // Appending a GitHub URL for `acme/tools` flips earlier `tools #12` from workspace to
        // `acme/tools`.
        text = "$text\n\nSee https://github.com/acme/tools/pull/1."
        compose.waitForIdle()
        assertEquals(
            listOf("https://github.com/acme/tools/pull/12"),
            extractLinks(compose.onNodeWithText("Fixed tools #12.")),
        )
        assertEquals(1, compose.onAllNodesWithText("Fixed tools #12.").fetchSemanticsNodes().size)
    }

    @Test
    fun ambiguityMatchesRuntimeRegexUnicodeCaseFolding() {
        val paragraph = "Straße and #123"
        val source = "https://github.com/acme/strasse\n\n$paragraph"
        val expectedByRegex =
            Regex("(?<![\\p{L}\\p{N}_/.-])strasse(?![\\p{L}\\p{N}_/-])", RegexOption.IGNORE_CASE)
                .containsMatchIn(paragraph)
        val refs = GitHubReferences(source, GitHubReferences.repository(repository))
        assertEquals(expectedByRegex, refs.ambiguous(paragraph))

        compose.setContent {
            RiverPilotTheme {
                CompositionLocalProvider(
                    LocalMarkdownLinks provides MarkdownLinks(repository = repository)
                ) {
                    MarkdownView(source)
                }
            }
        }
        compose.waitForIdle()
        val expectedLinks = if (expectedByRegex) emptyList() else listOf("$repository/pull/123")
        assertEquals(expectedLinks, extractLinks(compose.onNodeWithText(paragraph)))
    }

    private fun extractLinks(node: SemanticsNodeInteraction): List<String> {
        val annotated = node.fetchSemanticsNode().config[SemanticsProperties.Text].single()
        return annotated.getLinkAnnotations(0, annotated.length).mapNotNull {
            (it.item as? androidx.compose.ui.text.LinkAnnotation.Url)?.url
        }
    }
}
