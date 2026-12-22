package ai.river.pilot.ui

import ai.river.pilot.kit.Answer
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemMessage
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.Question
import ai.river.pilot.kit.TranscriptEntry
import ai.river.pilot.kit.TranscriptState
import ai.river.pilot.kit.UsageEvent
import ai.river.pilot.kit.UsageEvent.Screen
import android.app.Application
import android.icu.text.SearchIterator
import androidx.activity.ComponentActivity
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDisplayed
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performImeAction
import androidx.compose.ui.test.performKeyInput
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.pressKey
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.height
import androidx.compose.ui.unit.width
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class)
class ThreadNavigationTest {
    private fun message(
        id: String,
        text: String,
        kind: ItemKind = ItemKind.User,
        from: String? = null,
    ) =
        TranscriptEntry.Message(
            Item(
                id = id,
                threadId = "t",
                kind = kind,
                text = text,
                state = ItemState.Complete,
                from = from,
            )
        )

    @Test
    fun searchIsAccentInsensitiveAndRetainsSelectionAcrossUpdates() = runBlocking {
        val entries =
            listOf(
                message("a", "Voilà! VOILA!"),
                TranscriptEntry.Work("w", listOf("hidden"), false),
                message("b", "voila", ItemKind.Assistant),
                message("c", "Voila", ItemKind.Error),
                message("scheduled", "Voila"),
                message("docked", "Voila"),
            )
        val search = ThreadSearch("voila")
        val find = FindState()
        find.take(search.matches(NavigationSource(entries, setOf("docked"), setOf("scheduled"))))
        assertEquals(listOf("a", "b"), find.matches.rows.map { it.id })
        assertEquals("b", find.current?.id)
        find.step(1)
        assertEquals("a", find.current?.id)
        find.step(-1)
        assertEquals("b", find.current?.id)
        find.take(
            search.matches(
                NavigationSource(entries + message("later", "Voila"), emptySet(), emptySet())
            )
        )
        assertEquals("b", find.current?.id)
        find.take(
            search.matches(
                NavigationSource(listOf(message("b", "changed")), emptySet(), emptySet())
            )
        )
        find.step(1)
        assertNull(find.current)
    }

    @Test
    fun turnStopsUseOnlyOwnTurnsAndNeverPreviewRawAnswerPrompts() = runBlocking {
        val answer =
            message("answer", "agent prompt")
                .item
                .copy(
                    message =
                        ItemMessage(
                            "answer",
                            questions =
                                listOf(Question("id", "prompt", answer = Answer(text = "Option"))),
                        )
                )
        val entries =
            listOf(
                message("peer", "peer", from = "other"),
                message("agent", "response", ItemKind.Assistant),
                message("first", "\n  first line  \nsecond line"),
                message("queued", "queued"),
                TranscriptEntry.Message(answer),
                message("last", "😀".repeat(100)),
            )
        val stops = NavigationSource(entries, emptySet(), setOf("queued")).turns("Message", "File")
        assertEquals(listOf("first", "answer", "last"), stops.map { it.row.id })
        assertEquals(
            listOf("first line", "Option", "😀".repeat(90) + "…"),
            stops.map { it.preview },
        )
    }

    @Test
    fun matchesUseOriginalUnicodeOffsetsAndRejectZeroWidthHits() = runBlocking {
        fun ranges(query: String, text: String): List<IntRange> = buildList {
            val search = ThreadSearch(query).inText(text)
            var offset = search.first()
            while (offset != SearchIterator.DONE && search.matchLength > 0) {
                add(offset until offset + search.matchLength)
                offset = search.next()
            }
        }
        val text = "🥐 CAFÉ, Cafe\u0301 and café"
        assertEquals(
            listOf("CAFÉ", "Cafe\u0301", "café"),
            ranges("cafe", text).map { text.substring(it) },
        )
        assertEquals(listOf(0..1), ranges("🥐", text))
        assertEquals(listOf(1..2), ranges("東京", "在東京"))
        val source = NavigationSource(listOf(message("one", text)), emptySet(), emptySet())
        for (query in listOf("", " ", "\u0301")) assertTrue(
            ThreadSearch(query).matches(source).rows.isEmpty()
        )
    }

    @Test
    fun unchangedTailMembershipReusesResultsUntilThePrefixChanges() = runBlocking {
        val search = ThreadSearch("word")
        val prefix = Any()
        fun source(tail: String) =
            NavigationSource(
                listOf(message("first", "word"), message("reply", tail, ItemKind.Assistant)),
                emptySet(),
                emptySet(),
            )
        val first = search.matches(source("begin"), prefix)
        assertTrue(first === search.matches(source("beginning"), prefix))
        val both = search.matches(source("beginning word"), prefix)
        assertEquals(listOf("first", "reply"), both.rows.map { it.id })
        assertEquals("beginning word", both.snippets["reply"]?.text)
        val revisedTail = search.matches(source("beginning words expanded"), prefix)
        assertTrue(both.rows === revisedTail.rows)
        assertTrue(both.positions === revisedTail.positions)
        assertEquals("beginning words expanded", revisedTail.snippets["reply"]?.text)
        assertEquals("beginning words expanded", revisedTail.listItems.last().snippet.text)
        assertTrue(revisedTail === search.matches(source("beginning words expanded"), prefix))
        assertEquals(first.rows, search.matches(source("revised"), prefix).rows)
    }

    @Test
    fun quotesHandleBlankLinesExistingSpacingAndTruncation() {
        val quote = "_From Assistant:_\n> one\n>\n> two\n\n"
        for (base in listOf("draft", "draft\n", "draft\n\n")) {
            assertEquals(
                "draft\n\n$quote",
                appendQuote(base, "  one\r\n\r\ntwo\n", "_From Assistant:_"),
            )
        }
        assertEquals("draft", appendQuote("draft", "  ", ""))
        assertEquals("> " + "a".repeat(1200) + "…\n\n", appendQuote(" ", "a".repeat(1250), ""))
    }

    @Test
    fun snippetsCenterAroundMatchesPreserveUnicodeAndHighlightAllOccurrences() = runBlocking {
        val accented = buildSearchSnippet("🥐 CAFÉ, Cafe\u0301 and café", "cafe")
        assertEquals("🥐 CAFÉ, Cafe\u0301 and café", accented.text)
        assertEquals(
            listOf("CAFÉ", "Cafe\u0301", "café"),
            accented.ranges.map { accented.text.substring(it) },
        )

        val middleText =
            "Opening context words. ".repeat(12) +
                "Zebras migrate together." +
                " Closing context words.".repeat(12)
        val centered = buildSearchSnippet(middleText, "zebras", maxChars = 90, leadingChars = 24)
        assertTrue(centered.text.startsWith("…"))
        assertTrue(centered.text.endsWith("…"))
        assertEquals(listOf("Zebras"), centered.ranges.map { centered.text.substring(it) })

        val tailText = "Earlier context words. ".repeat(12) + "Final zebras hit"
        val atEnd = buildSearchSnippet(tailText, "zebras", maxChars = 80, leadingChars = 24)
        assertTrue(atEnd.text.startsWith("…"))
        assertFalse(atEnd.text.endsWith("…"))
        assertEquals(listOf("zebras"), atEnd.ranges.map { atEnd.text.substring(it) })
        // Keep trailing matches near the start of the snippet so they stay within 2 lines on
        // narrow screens, even when the full message is shorter than maxChars.
        assertTrue(atEnd.ranges.first().first <= 25)
        val mediumTail = "Earlier note words. ".repeat(5) + "trailing zebras"
        assertTrue(mediumTail.length < 140)
        val mediumSnippet = buildSearchSnippet(mediumTail, "zebras")
        assertTrue(mediumSnippet.text.startsWith("…"))
        assertTrue(mediumSnippet.ranges.first().first <= 43)

        val emojiText = "😀".repeat(60) + " target " + "😀".repeat(60)
        val emojiSnippet = buildSearchSnippet(emojiText, "target", maxChars = 40, leadingChars = 12)
        assertEquals(listOf("target"), emojiSnippet.ranges.map { emojiSnippet.text.substring(it) })
        for (i in emojiSnippet.text.indices) {
            val ch = emojiSnippet.text[i]
            if (Character.isHighSurrogate(ch)) {
                assertTrue(
                    i + 1 < emojiSnippet.text.length &&
                        Character.isLowSurrogate(emojiSnippet.text[i + 1])
                )
            } else if (Character.isLowSurrogate(ch)) {
                assertTrue(i > 0 && Character.isHighSurrogate(emojiSnippet.text[i - 1]))
            }
        }

        val answer =
            message("answer", "secret agent prompt")
                .item
                .copy(
                    message =
                        ItemMessage(
                            "answer",
                            questions =
                                listOf(Question("q1", "prompt", answer = Answer(text = "Café ok"))),
                        )
                )
        val peer =
            message("peer-old", "Café from remote peer", ItemKind.Peer)
                .item
                .copy(from = "remote-thread-42")
        val entries =
            listOf(
                message("err", "Café diagnostic", ItemKind.Error),
                TranscriptEntry.Message(answer),
                TranscriptEntry.Message(peer),
            )
        val source = NavigationSource(entries, emptySet(), emptySet())
        val matches = ThreadSearch("cafe").matches(source)
        assertEquals(listOf("answer", "peer-old"), matches.rows.map { it.id })
        assertEquals("Café ok", matches.snippets["answer"]?.text)
        assertEquals(setOf("remote-thread-42"), matches.matchedPeerIds)
        assertTrue(ThreadSearch("secret").matches(source).rows.isEmpty())
    }

    @Test
    fun findSessionTogglesModesSelectsMatchesAndHandlesBack() = runBlocking {
        val entries = listOf(message("old", "alpha"), message("new", "alpha two"))
        val initial =
            ThreadSearch("alpha").matches(NavigationSource(entries, emptySet(), emptySet()))
        val session = ThreadFindSession()
        assertEquals(FindViewMode.Chat, session.mode)
        assertFalse(session.canShowList)

        session.text = "alpha"
        session.find.take(initial)
        assertTrue(session.canShowList)
        assertEquals("new", session.find.current?.id)

        session.showList()
        assertEquals(FindViewMode.List, session.mode)
        assertFalse(session.find.select("missing"))

        var closed = 0
        session.handleBack { closed++ }
        assertEquals(FindViewMode.Chat, session.mode)
        assertEquals(0, closed)

        session.showList()
        session.selectFromList("old")
        assertEquals(FindViewMode.Chat, session.mode)
        assertEquals("old", session.find.current?.id)

        session.clear()
        assertEquals("", session.text)
        assertFalse(session.canShowList)

        session.handleBack { closed++ }
        assertEquals(1, closed)
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class ThreadNavigationJourneyTest : RiverPilotJourneyBase() {
    @Test
    fun findRevealsLoadedHistoryAndMarksRenderedWords() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "first", "assistant", "**Café** café", 1)
        for (seq in 2..110) host.publishItem(
            key.thread,
            "item-$seq",
            "assistant",
            "Other $seq",
            seq,
        )
        host.publishItem(key.thread, "last", "user", "Last CAFE", 111)
        settled { model.store.transcript(key).items.lastOrNull()?.id == "last" }
        assertTrue(model.store.transcript(key).hidesEarlier)
        val back = compose.onNodeWithTag("back").getBoundsInRoot()
        val menu = compose.onNodeWithTag("thread-menu").getBoundsInRoot()
        compose.onNodeWithTag("find-in-thread").performClick()
        val field = compose.onNodeWithTag("find-field")
        compose.onNodeWithTag("back").assertDoesNotExist()
        compose.onNodeWithTag("thread-menu").assertDoesNotExist()
        assertEquals(back.left, field.getBoundsInRoot().left)
        assertEquals(menu.right, field.getBoundsInRoot().right)
        field.assertIsFocused().performTextInput(" cafe ")
        waitFor("find-count")
        compose.onNodeWithTag("find-count").assertTextEquals("2 of 2")
        field.performImeAction()
        waitFor("assistant-first")
        compose.onNodeWithTag("find-count").assertTextEquals("1 of 2")
        compose.onNodeWithTag("find-match").assertIsDisplayed()
        settled("marks on both words") {
            val node = compose.onAllNodesWithText("Café café").fetchSemanticsNodes().singleOrNull()
            node
                ?.config
                ?.get(SemanticsProperties.Text)
                ?.single()
                ?.spanStyles
                ?.filter { it.item.background != Color.Unspecified }
                ?.map { it.start until it.end } == listOf(0..3, 5..8)
        }
        host.publishItem(key.thread, "later", "assistant", "Another cafe", 112)
        settled { compose.onAllNodesWithText("1 of 3").fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithTag("assistant-first").assertIsDisplayed()
        compose.onNodeWithTag("find-previous").performClick()
        waitFor("assistant-later")
        compose.onNodeWithTag("find-next").performClick()
        waitFor("assistant-first")
        field.performTextReplacement("not in the transcript")
        waitFor("find-count")
        compose.onNodeWithTag("find-count").assertTextEquals("No matches")
        compose.onNodeWithTag("find-next").assertIsNotEnabled()
        compose.onNodeWithTag("find-done").performClick()
        field.assertDoesNotExist()
        compose.onNodeWithTag("find-match").assertDoesNotExist()
        compose.onNodeWithTag("back").assertIsDisplayed()
        compose.onNodeWithTag("find-in-thread").performClick()
        assertEquals(
            "",
            field
                .assertIsFocused()
                .fetchSemanticsNode()
                .config[SemanticsProperties.EditableText]
                .text,
        )
        compose.onNodeWithTag("find-done").performClick()
        compose.onNodeWithTag("thread-menu").assertIsDisplayed()
    }

    @Test
    fun findBringsMatchingCodeInsideALongReplyIntoView() {
        connect()
        val key = open(host.runningThread)
        val text = "Before\n\n".repeat(50) + "```\nMarker\n```\n\n" + "After\n\n".repeat(50)
        host.publishItem(key.thread, "long", "assistant", text, 1)
        waitFor("assistant-long")
        compose.onNodeWithTag("find-in-thread").performClick()
        compose.onNodeWithTag("find-field").performTextInput("marker")
        waitFor("find-match")
        val marker = compose.onNodeWithText("Marker")
        settled("matching code is marked") {
            marker
                .fetchSemanticsNode()
                .config[SemanticsProperties.Text]
                .single()
                .spanStyles
                .isNotEmpty()
        }
        compose.waitForIdle()
        marker.assertIsDisplayed()
    }

    @Test
    fun accessibleQuoteAppendsAndLeavesCaretAtEndWithoutSending() {
        connect()
        val key = open(host.runningThread)
        val file = Attachment("a.txt", "a.txt", "text/plain")
        compose.runOnIdle { model.messageDraft(key).replace("My draft", listOf(file)) }
        host.publishItem(key.thread, "reply", "assistant", "Answer **here**", 1)
        waitFor("assistant-reply")
        val actions =
            compose
                .onNodeWithTag("message-reply")
                .fetchSemanticsNode()
                .config[SemanticsActions.CustomActions]
        compose.runOnIdle { assertTrue(actions.single { it.label == "Quote in chat" }.action()) }
        compose.onNodeWithTag("composer").assertIsFocused().performTextInput("Reply")
        val draft = model.messageDraft(key)
        assertEquals("My draft\n\n_From Assistant:_\n> Answer **here**\n\nReply", draft.text)
        assertEquals(listOf(file), draft.attachments)
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun scrubberJumpsToFirstAndLastTurnByTouchAndAccessibility() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "oldest", "user", "My oldest turn", 1)
        for (seq in 2..110) host.publishItem(
            key.thread,
            "item-$seq",
            "assistant",
            "Other $seq",
            seq,
        )
        host.publishItem(key.thread, "newest", "user", "My newest turn", 111)
        settled { model.store.transcript(key).items.lastOrNull()?.id == "newest" }
        waitFor("turn-scrubber")
        val scrubber = compose.onNodeWithTag("turn-scrubber")
        scrubber.performTouchInput { down(Offset(center.x, 1f)) }
        compose.onNodeWithTag("turn-scrubber-preview").assertIsDisplayed()
        scrubber.performTouchInput { up() }
        compose.onNodeWithTag("turn-scrubber-preview").assertDoesNotExist()
        settled { compose.onAllNodesWithText("My oldest turn").fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithText("My oldest turn").assertIsDisplayed()
        compose.onNodeWithTag("jump-to-latest").assertIsDisplayed()
        scrubber.performSemanticsAction(SemanticsActions.SetProgress) { it(1f) }
        compose.onNodeWithText("My newest turn").assertIsDisplayed()
        scrubber.performSemanticsAction(SemanticsActions.RequestFocus)
        scrubber.performKeyInput { pressKey(Key.DirectionUp) }
        compose.onNodeWithText("My oldest turn").assertIsDisplayed()
    }

    @Test
    fun tailTokensKeepTheNavigationIndexButRevisionsToOlderRowsInvalidateIt() {
        val cache = TranscriptDerivedCache()
        val prefix =
            (1..300).map {
                Item(
                    "$it",
                    threadId = "t",
                    kind = ItemKind.User,
                    text = "$it",
                    state = ItemState.Complete,
                )
            }
        val tail =
            Item(
                "reply",
                threadId = "t",
                kind = ItemKind.Assistant,
                text = "Starting",
                state = ItemState.Running,
            )
        fun revision(items: List<Item>): Int {
            cache.updateDerived(
                items,
                items.map { TranscriptEntry.Message(it) },
                emptySet(),
                emptySet(),
                true,
            )
            return cache.navigationRevision
        }
        val first = revision(prefix + tail)
        repeat(30) { assertEquals(first, revision(prefix + tail.copy(text = "Step $it"))) }
        assertTrue(
            first < revision(listOf(prefix.first().copy(text = "updated")) + prefix.drop(1) + tail)
        )
    }

    private fun earlierAndRecentHistory() {
        val last = TranscriptState.WINDOW + 10
        host.transcriptPages = { args ->
            val recent = args["before"] == null
            val items = if (recent) 2..last else 1..1
            buildJsonObject {
                put("threadId", host.runningThread)
                put(
                    "items",
                    JsonArray(
                        items.map { seq ->
                            buildJsonObject {
                                put("id", "nav-$seq")
                                put("threadId", host.runningThread)
                                put("seq", seq)
                                put("kind", if (seq == 3 || seq == 52) "user" else "assistant")
                                put("display", "reply")
                                put("state", "complete")
                                put(
                                    "text",
                                    when (seq) {
                                        1 -> "Before the window"
                                        2 -> "**Café** was here. CAFE again."
                                        last -> "```\nLatest café\n```"
                                        else -> "Conversation row $seq"
                                    },
                                )
                            }
                        }
                    ),
                )
                if (recent) put("before", 2)
            }
        }
    }

    private fun waitForMarkedText(text: String, count: Int) {
        val marked = hasText(text) and hasAnyAncestor(hasTestTag("find-match"))
        settled("expected $count marks on $text") {
            val node =
                compose
                    .onAllNodes(marked, useUnmergedTree = true)
                    .fetchSemanticsNodes()
                    .singleOrNull()
            node?.config?.getOrNull(SemanticsProperties.Text)?.singleOrNull()?.spanStyles?.count {
                it.item.background != Color.Unspecified
            } == count
        }
        compose.onNode(marked, useUnmergedTree = true).assertIsDisplayed()
    }

    @Test
    fun matchingTextArrivingInTheSameReplyRevealsTheMatchingBlock() {
        connect()
        val key = open(host.runningThread)
        val reply =
            Item(
                "long-reply",
                seq = 500,
                threadId = key.thread,
                kind = ItemKind.Assistant,
                display = "reply",
                state = ItemState.Running,
                text = "Opening paragraph. ".repeat(300),
            )
        host.publishToolHeader(reply)
        settled { model.store.transcript(key).items.lastOrNull()?.id == reply.id }
        compose.onNodeWithTag("find-in-thread").performClick()
        compose.onNodeWithTag("find-field").performTextInput("zebras")
        settled { compose.onAllNodes(hasText("No matches")).fetchSemanticsNodes().isNotEmpty() }
        host.publishToolHeader(
            reply.copy(
                text =
                    reply.text + "\n\nZebras in the middle\n\n" + "Closing paragraph. ".repeat(300)
            )
        )
        waitFor("find-match")
        settled("matching block in a long reply is visible") {
            compose.onNodeWithText("Zebras in the middle").isDisplayed()
        }
        waitForMarkedText("Zebras in the middle", 1)
        compose.onNodeWithTag("find-next").assertIsNotEnabled()
    }

    @Test
    @Config(qualifiers = "w320dp-h420dp")
    fun findFieldAndControlsRemainReachableWithLargeTextAndNoResults() {
        connect()
        compose.runOnIdle { fontScale.floatValue = 2f }
        open(host.runningThread)
        compose.onNodeWithTag("find-in-thread").assertIsDisplayed().performClick()
        val field = compose.onNodeWithTag("find-field")
        field.performTextInput("no result for this query")
        settled { compose.onAllNodes(hasText("No matches")).fetchSemanticsNodes().isNotEmpty() }
        field.assertIsDisplayed().performTextReplacement("again")
        compose.onNodeWithTag("find-previous").assertIsDisplayed()
        compose.onNodeWithTag("find-next").assertIsDisplayed()
        compose.onNodeWithTag("find-done").assertIsDisplayed().performClick()
        field.assertDoesNotExist()
    }

    @Test
    fun documentsOpenForTheThreadWithoutChangingTheSelectedTab() {
        connect(captureUsage = true)
        val key = open(host.runningThread)
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithTag("menu-documents").performClick()
        waitFor("docs-grid")
        compose.onNodeWithTag("docs-briefs").performClick()
        waitFor("brief-summary")
        compose.onNodeWithTag("brief-summary").performClick()
        waitFor("brief-detail")
        compose.onNodeWithTag("doc-back").performClick()
        waitFor("brief-summary")
        backOnTheSheet()
        waitFor("docs-grid", false)
        assertEquals(key, model.route)
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithTag("menu-documents").performClick()
        waitFor("docs-grid")
        val close = compose.onNodeWithTag("close-thread-documents")
        val bounds = close.assertIsDisplayed().getBoundsInRoot()
        assertTrue(bounds.width >= 48.dp && bounds.height >= 48.dp)
        close.performClick()
        waitFor("docs-grid", false)
        assertEquals(key, model.route)
        assertEquals(
            listOf(
                Screen.Thread,
                Screen.Docs,
                Screen.Brief,
                Screen.Docs,
                Screen.Thread,
                Screen.Docs,
                Screen.Thread,
            ),
            usageEvents
                .filterIsInstance<UsageEvent.ViewOpened>()
                .map { it.screen }
                .dropWhile { it != Screen.Thread },
        )
    }

    @Test
    fun scrubberSupportsTouchAndAccessibleStepsAndHistoryMenuLoadsOnePage() {
        connect()
        earlierAndRecentHistory()
        val key = open(host.runningThread)
        resynced(key)
        waitFor("turn-scrubber")
        val scrubber = compose.onNodeWithTag("turn-scrubber")
        scrubber.performTouchInput { click(topCenter) }
        settled {
            compose.onAllNodes(hasText("Conversation row 3")).fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithText("Conversation row 3").assertIsDisplayed()
        scrubber.performSemanticsAction(SemanticsActions.SetProgress) { assertTrue(it(1f)) }
        compose.onNodeWithText("Conversation row 52").assertIsDisplayed()
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithTag("menu-load-earlier").performClick()
        settled { !model.store.transcript(key).hidesEarlier }
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithTag("menu-load-earlier").performClick()
        settled { model.store.transcript(key).before == null }
        assertEquals("nav-1", model.store.transcript(key).entries.first().id)
        compose.onNodeWithText("Conversation row 52").assertIsDisplayed()
    }

    @Test
    fun findListViewShowsNewestFirstSnippetsAndJumpsToTappedMatch() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "oldest", "assistant", "Oldest café reply", 1)
        for (seq in 2..108) host.publishItem(
            key.thread,
            "filler-$seq",
            "assistant",
            "Filler $seq",
            seq,
        )
        host.publishItem(key.thread, "hidden-error", "error", "Café error diagnostic", 109)
        host.publishItem(key.thread, "middle", "user", "Middle CAFE question", 110)
        host.publishItem(key.thread, "newest", "assistant", "Newest Café answer", 111)
        settled { model.store.transcript(key).items.lastOrNull()?.id == "newest" }
        assertTrue(model.store.transcript(key).hidesEarlier)

        compose.onNodeWithTag("find-in-thread").performClick()
        val toggle = compose.onNodeWithTag("find-toggle-view")
        toggle.assertIsDisplayed().assertIsNotEnabled().assertTextEquals("Show as List")

        val field = compose.onNodeWithTag("find-field")
        field.performTextInput("cafe")
        waitFor("find-count")
        compose.onNodeWithTag("find-count").assertTextEquals("3 of 3")
        compose.onNodeWithTag("find-done").assertIsDisplayed()
        toggle.assertIsEnabled().performClick()

        waitFor("find-list")
        compose.onNodeWithTag("find-previous").assertDoesNotExist()
        compose.onNodeWithTag("find-next").assertDoesNotExist()
        compose.onNodeWithTag("find-count").assertTextEquals("3 results")
        toggle.assertIsEnabled().assertTextEquals("Show as Chat")

        val newestRow = compose.onNodeWithTag("find-list-row-newest").assertIsDisplayed()
        val middleRow = compose.onNodeWithTag("find-list-row-middle").assertIsDisplayed()
        val oldestRow = compose.onNodeWithTag("find-list-row-oldest").assertIsDisplayed()
        compose.onNodeWithTag("find-list-row-hidden-error").assertDoesNotExist()
        assertTrue(newestRow.getBoundsInRoot().top < middleRow.getBoundsInRoot().top)
        assertTrue(middleRow.getBoundsInRoot().top < oldestRow.getBoundsInRoot().top)

        val snippetNode =
            compose
                .onNode(
                    hasText("Middle CAFE question") and
                        hasAnyAncestor(hasTestTag("find-list-row-middle")),
                    useUnmergedTree = true,
                )
                .assertIsDisplayed()
                .fetchSemanticsNode()
        val highlightedRanges =
            snippetNode.config[SemanticsProperties.Text]
                .single()
                .spanStyles
                .filter { it.item.background != Color.Unspecified }
                .map { it.start until it.end }
        assertEquals(listOf(7..10), highlightedRanges)

        oldestRow.performClick()
        waitFor("find-list", present = false)
        waitFor("assistant-oldest")
        compose.onNodeWithTag("find-count").assertTextEquals("1 of 3")
        toggle.assertTextEquals("Show as List")
        compose.onNodeWithTag("find-match").assertIsDisplayed()

        // Tapping the already-active match in List view still returns to Chat and keeps it
        // highlighted.
        toggle.performClick()
        waitFor("find-list")
        compose.onNodeWithTag("find-list-row-oldest").performClick()
        waitFor("find-list", present = false)
        compose.onNodeWithTag("assistant-oldest").assertIsDisplayed()
        compose.onNodeWithTag("find-match").assertIsDisplayed()
    }

    @Test
    fun findBackHandlerClearAndEmptyStatesWorkAcrossChatAndListModes() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "only", "user", "Single cafe hit", 200)
        settled { model.store.transcript(key).items.any { it.id == "only" } }

        compose.onNodeWithTag("find-in-thread").performClick()
        val field = compose.onNodeWithTag("find-field")
        val toggle = compose.onNodeWithTag("find-toggle-view")
        field.performTextInput("cafe")
        waitFor("find-count")
        compose.onNodeWithTag("find-count").assertTextEquals("1 of 1")

        toggle.performClick()
        waitFor("find-list")
        compose.onNodeWithTag("find-count").assertTextEquals("1 result")
        toggle.assertTextEquals("Show as Chat")

        // System Back from List view returns to Chat search mode without leaving the thread.
        pressBack()
        waitFor("find-list", present = false)
        field.assertIsDisplayed()
        compose.onNodeWithTag("find-count").assertTextEquals("1 of 1")
        toggle.assertTextEquals("Show as List")

        // Unlike system Back, the single × closes both modes and clears the query.
        toggle.performClick()
        waitFor("find-list")
        compose.onNodeWithTag("find-done").performClick()
        waitFor("find-list", present = false)
        field.assertDoesNotExist()
        compose.onNodeWithTag("composer").assertIsDisplayed()
        compose.onNodeWithTag("find-in-thread").performClick()
        assertEquals(
            "",
            field
                .assertIsFocused()
                .fetchSemanticsNode()
                .config[SemanticsProperties.EditableText]
                .text,
        )
        toggle.assertIsNotEnabled().assertTextEquals("Show as List")
        field.performTextInput("cafe")
        waitFor("find-count")

        // Zero matches and clearing in List view render clean empty states.
        toggle.performClick()
        waitFor("find-list")
        field.performTextReplacement("no match anywhere")
        waitFor("find-list-empty")
        compose.onNodeWithTag("find-count").assertTextEquals("No matches")
        field.performTextReplacement("")
        waitFor("find-count", present = false)
        compose.onNodeWithTag("find-list-empty").assertIsDisplayed()
        toggle.assertIsEnabled().assertTextEquals("Show as Chat").performClick()

        waitFor("find-list-empty", present = false)
        toggle.assertIsNotEnabled().assertTextEquals("Show as List")

        // System Back from Chat search mode exits search and restores the composer.
        pressBack()
        waitFor("find-field", present = false)
        compose.onNodeWithTag("composer").assertIsDisplayed()
        assertEquals(key, model.route)
    }

    @Test
    fun replacingQueryInListModeHidesStaleRowsUntilNewSearchAnswers() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "alpha-row", "user", "Alpha message here", 200)
        host.publishItem(key.thread, "beta-row", "assistant", "Beta message here", 201)
        settled { model.store.transcript(key).items.any { it.id == "beta-row" } }

        compose.onNodeWithTag("find-in-thread").performClick()
        val field = compose.onNodeWithTag("find-field")
        field.performTextInput("alpha")
        waitFor("find-count")
        compose.onNodeWithTag("find-toggle-view").performClick()
        waitFor("find-list-row-alpha-row")

        // Replacing the query immediately hides stale rows while the debounced search is pending.
        compose.mainClock.autoAdvance = false
        try {
            field.performTextReplacement("beta")
            compose.mainClock.advanceTimeByFrame()
            compose.onNodeWithTag("find-list-row-alpha-row").assertDoesNotExist()
            compose.onNodeWithTag("find-list-pending").assertIsDisplayed()
        } finally {
            compose.mainClock.autoAdvance = true
        }
        waitFor("find-list-row-beta-row")
        compose.onNodeWithTag("find-list-row-alpha-row").assertDoesNotExist()
    }

    private fun pressBack() {
        compose.runOnIdle {
            val activity =
                ActivityLifecycleMonitorRegistry.getInstance()
                    .getActivitiesInStage(Stage.RESUMED)
                    .single() as ComponentActivity
            activity.onBackPressedDispatcher.onBackPressed()
        }
    }
}
