package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertSame
import kotlin.test.assertTrue

class ReducerTest {
    @Test
    fun replayingTheFixtureEventsUpdatesSnapshotMetadata() {
        var snapshot = Fixtures.snapshot()
        val events = Fixtures.runtimeEvents()

        fun thread(id: String) = snapshot.threads.firstOrNull { it.id == id }

        fun replay(index: Int) {
            snapshot = SnapshotReducer.applyMetadata(snapshot, events[index])
        }
        replay(0)
        assertEquals(ThreadStatus.Running, thread(Fixtures.SHIP)?.status)
        replay(1)
        assertFalse(snapshot.items.any { it.id == "a2" }, "assistant items stay out of the snapshot")
        replay(3)
        assertEquals(listOf("t3"), thread(Fixtures.SHIP)?.runningTools)
        replay(4)
        assertTrue(snapshot.items.any { it.id == "t3" && it.state == ItemState.Pending }, "pending tools join the snapshot")
        replay(5)
        assertFalse(snapshot.items.any { it.id == "t3" }, "completed tools leave the snapshot")
        replay(6)
        assertEquals(true, thread(Fixtures.SHIP)?.compacting)
        replay(7)
        assertEquals(false, thread(Fixtures.SHIP)?.compacting)
        replay(10)
        assertEquals(ThreadStatus.Idle, thread(Fixtures.SHIP)?.status)
        assertEquals(emptyList(), thread(Fixtures.SHIP)?.runningTools)
        replay(11)
        assertEquals(true, thread(Fixtures.SHIP)?.unread, "thread events replace the thread")
        replay(12)
        assertEquals(1, thread(Fixtures.SHIP)?.retry?.attempt)
        replay(13)
        assertNull(thread(Fixtures.SHIP)?.retry)
        replay(14)
        assertTrue(snapshot.queued.isEmpty(), "queue events replace the thread's queue")
        replay(15)
        assertEquals(ThreadStatus.Failed, thread(Fixtures.JANITOR)?.status)
        assertEquals(ItemState.Resolved, snapshot.items.first { it.id == "ap1" }.state, "a terminal status resolves pending approvals")
        replay(17)
        assertNull(thread(Fixtures.RETIRED))
        assertEquals(3, snapshot.threads.size)
    }

    @Test
    fun systemItemsCountAsAlertsUntilResolved() {
        var snapshot = Snapshot(listOf(thread("t")), emptyList(), emptyList(), emptyMap())
        val alert = item("s1", ItemKind.System, text = "boom")

        fun apply(item: Item) {
            snapshot = SnapshotReducer.applyMetadata(snapshot, RuntimeEvent(kind = "item", threadId = "t", item = item))
        }
        apply(alert)
        assertEquals(1, snapshot.alerts["t"])
        apply(alert.copy(state = ItemState.Resolved))
        assertNull(snapshot.alerts["t"])
        apply(alert.copy(text = "again"))
        assertNull(snapshot.alerts["t"], "a resolved control item stays resolved")
    }

    @Test
    fun transcriptStreamsAssistantTextAndKeepsSeqOrder() {
        val page = Fixtures.transcriptPage()
        var items = TranscriptReducer.merge(page.items + page.related.orEmpty(), emptyList())
        val events = Fixtures.runtimeEvents()

        fun replay(index: Int) {
            items = TranscriptReducer.apply(items, events[index])
        }
        replay(1)
        assertEquals("a2" to "Looking at", items.last().let { it.id to it.text })
        replay(2)
        assertEquals("Looking at the Origin check", items.last().text)
        assertEquals(1, items.count { it.id == "a2" })
        replay(4)
        replay(5)
        assertEquals("t3", items.last().id)
        assertTrue(items.last().tool?.output?.contains("19 passed") == true)
        replay(8)
        assertEquals(ItemState.Complete, items.first { it.id == "a2" }.state)
        replay(9)
        assertEquals("n1", items.last().id)
        replay(12)
        assertFalse(items.any { it.id == "a2" }, "retry discards the items it names")
        replay(10)
        assertEquals(ItemState.Running, items.first { it.id == "t2" }.state, "idle completes text, not tools")
        assertTrue(TranscriptReducer.apply(items, RuntimeEvent(kind = "threadDeleted", threadId = Fixtures.SHIP)).isEmpty())
    }

    @Test
    fun mergeKeepsCompleteOverRunningAndResolvedOverEverything() {
        val complete = item("a", seq = 1, text = "done")
        assertEquals(listOf(complete), TranscriptReducer.merge(listOf(complete), listOf(complete.copy(text = "do", state = ItemState.Running))))
        val resolved = item("q", ItemKind.Question, ItemState.Resolved, seq = 2)
        assertEquals(listOf(resolved), TranscriptReducer.merge(listOf(resolved), listOf(resolved.copy(state = ItemState.Pending))))
        val unsequenced = item("u", ItemKind.User, text = "hi")
        assertEquals(listOf("a", "u"), TranscriptReducer.merge(listOf(unsequenced), listOf(complete)).map { it.id }, "items without seq sort last")
    }

    @Test
    fun threadsGroupByWarpInDesktopOrder() {
        val snapshot = Fixtures.snapshot()
        val host = HostState(Fixtures.MAC, "Mac", online = true, lastSeen = 0, snapshot = snapshot, warps = snapshot.warps.orEmpty())
        val sections = ThreadGrouping.byWarp(listOf(host))
        assertEquals(listOf("River Pilot", "Threads"), sections.map { it.title })
        assertEquals(listOf(Fixtures.SHIP, Fixtures.REVIEW), sections[0].rows.map { it.thread.id }, "desktop positions win over attention")
        assertEquals(listOf(Attention.Running, Attention.Waiting), sections[0].rows.map { it.attention })
        assertEquals(listOf(Fixtures.JANITOR), sections[1].rows.map { it.thread.id }, "retired threads are hidden")
        assertEquals(Attention.Waiting, sections[1].rows[0].attention)
    }

    @Test
    fun familiesStayTogetherAndCyclesEmitEachRowOnce() {
        val threads =
            listOf(
                thread("root", position = 0),
                thread("other", position = 1),
                thread("child", position = 2, parent = "root"),
                thread("grandchild", position = 3, parent = "child"),
                thread("loop-a", position = 4, parent = "loop-b"),
                thread("loop-b", position = 5, parent = "loop-a"),
                thread("later", position = 0, placement = Placement.Backlog),
                thread("gone", position = 0, placement = Placement.Retired),
            )
        val host =
            HostState("h", "h", online = true, lastSeen = 0, snapshot = Snapshot(threads, emptyList(), emptyList(), emptyMap()))
        val active = ThreadGrouping.byWarp(listOf(host), placement = Placement.Active).flatMap { it.rows }.map { it.thread.id }
        assertEquals(listOf("root", "child", "grandchild", "other", "loop-a", "loop-b"), active)
        val backlog = ThreadGrouping.byWarp(listOf(host), placement = Placement.Backlog).flatMap { it.rows }.map { it.thread.id }
        assertEquals(listOf("later"), backlog)
    }

    @Test
    fun sidebarBatchesRemoveRetiredAndDeletedRows() {
        val rows = listOf("a", "b", "c").map { SidebarThread(it, "h", it, Placement.Active, 0, status = ThreadStatus.Running, unread = false, compacting = true) }
        val snapshot = Snapshot(emptyList(), emptyList(), emptyList(), emptyMap(), sidebarThreads = rows)
        val updates =
            listOf(
                SidebarUpdate("a", deleted = true),
                SidebarUpdate("b", thread = rows[1].copy(placement = Placement.Retired)),
                SidebarUpdate("c", status = ThreadStatus.Idle),
                SidebarUpdate("unknown", status = ThreadStatus.Idle),
            )
        val next = SnapshotReducer.apply(snapshot, RuntimeEvent(kind = "sidebar", threadId = "", sidebar = updates))
        assertEquals(listOf(rows[2].copy(status = ThreadStatus.Idle, compacting = false)), next.sidebarThreads)
    }

    @Test
    fun pendingSendsClearWhenEchoedOrQueued() {
        val sent = item("r1", ItemKind.User, text = "hi")
        val pending = listOf(PendingSend(sent))
        assertEquals(1, PendingSend.undelivered(pending, emptyList(), emptyList()).size)
        assertTrue(PendingSend.undelivered(pending, listOf(sent), emptyList()).isEmpty())
        assertTrue(PendingSend.undelivered(pending, emptyList(), listOf(QueuedMessage("r1", "t", "hi", "queued"))).isEmpty())
    }

    @Test
    fun silentRepliesDoNotSplitOrCountAsWorkButRealContentDoes() {
        val before = item("before", ItemKind.Reasoning)
        val after = item("after", ItemKind.Tool, ItemState.Running)
        val silent = item("blank", text = " \u2063\u200B\u200D\uFE0F\n", reply = true)
        val file = Attachment("/files/report.pdf", "report.pdf", "application/pdf")
        for (text in listOf("", " \n", silent.text, "\u00ad\u034f\uFEFF", "\uDB40\uDD00")) {
            val blank = silent.copy(text = text)
            assertTrue(TranscriptEntry.blocks(listOf(blank)).isEmpty())
            assertEquals(listOf(TranscriptEntry.Work("before", listOf("before", "after"), true)), TranscriptEntry.blocks(listOf(before, blank, after)))
        }
        for (visible in listOf(
            silent.copy(text = "\u2063你好 👩‍💻"), silent.copy(text = "\u2063."),
            silent.copy(state = ItemState.Running), silent.copy(textBytes = 4096),
            silent.copy(text = "", attachments = listOf(file)), silent.copy(answers = "prompt"),
            silent.copy(kind = ItemKind.User), silent.copy(kind = ItemKind.Approval, state = ItemState.Pending),
            silent.copy(kind = ItemKind.Question, state = ItemState.Pending),
            RiverPilotJson.decodeFromString<Item>("""{"id":"blank","threadId":"t","kind":"assistant","text":"","state":"complete","to":"peer"}"""),
            RiverPilotJson.decodeFromString<Item>("""{"id":"blank","threadId":"t","kind":"assistant","text":"","state":"complete","needs":[{"kind":"decision"}]}"""),
        )) {
            assertEquals(listOf("work-before", "blank", "work-after"), TranscriptEntry.blocks(listOf(before, visible, after)).map { it.id }, visible.toString())
        }
    }

    @Test
    fun aSilentStreamCompletionRejoinsWorkAndLaterContentSplitsItAgain() {
        val before = item("before", ItemKind.Tool)
        val after = item("after", ItemKind.Tool)
        val silent = item("blank", text = "\u2063")
        val streaming = silent.copy(state = ItemState.Running)
        val initial = TranscriptState(items = listOf(before), loaded = true)
        val original = initial.entries
        val hidden = initial.withAppendedItem(silent, listOf(before, silent))
        assertSame(original, hidden.entries)
        assertEquals(listOf(before, silent), hidden.items)
        val all = hidden.withAppendedItem(after, hidden.items + after)
        assertEquals(listOf(TranscriptEntry.Work("before", listOf("before", "after"), false)), all.entries)
        val live = TranscriptState(items = listOf(before, streaming, after), loaded = true)
        assertEquals(3, live.entries.size)
        val finished = live.withReplacedItem(1, streaming, silent, all.items)
        assertEquals(all.entries, finished.entries)
        val visible = silent.copy(text = "Update")
        val split = finished.withReplacedItem(1, silent, visible, listOf(before, visible, after))
        assertEquals(listOf("work-before", "blank", "work-after"), split.entries.map { it.id })
        assertEquals(setOf("blank"), TurnReading.conclusions(listOf(before, visible, silent.copy(id = "last")), unfinished = false))
    }

    @Test
    fun theConversationKeepsPromptsAgentProseAndPendingRequestsInTranscriptOrder() {
        val items =
            listOf(
                item("u1", ItemKind.User, seq = 1),
                item("r1", ItemKind.Reasoning, seq = 2),
                item("t1", ItemKind.Tool, ItemState.Running, seq = 3),
                item("n1", notification = true, seq = 4, text = "Progress"),
                item("trace", display = "background", seq = 5, text = "Background step"),
                item("peer", ItemKind.User, from = "other", seq = 6),
                item("timer", ItemKind.User, scheduled = true, seq = 7),
                item("progress", seq = 8, text = "Pushed; installing now."),
                item("q1", ItemKind.Question, ItemState.Pending, seq = 9),
                item("q0", ItemKind.Question, ItemState.Resolved, seq = 10),
            )
        val entries = TranscriptEntry.blocks(items)
        assertEquals(listOf("u1", "work-r1", "n1", "work-trace", "progress", "q1", "work-q0"), entries.map { it.id })
        assertEquals(TranscriptEntry.Work("r1", listOf("r1", "t1"), running = true), entries[1])
        assertEquals(TranscriptEntry.Work("trace", listOf("trace", "peer", "timer"), running = false), entries[3])
    }

    @Test
    fun progressNotesAndTheFinalAnswerShowAndTheHostsReplyMarkSurvivesUpdates() {
        val wire =
            RiverPilotJson.decodeFromString<List<Item>>(
                """
                [{"id":"a1","seq":2,"threadId":"t","kind":"assistant","state":"complete","display":"reply","text":"Fixed and pushed; installing now."},
                 {"id":"bg","seq":3,"threadId":"t","kind":"assistant","state":"complete","display":"background","text":"internal note"},
                 {"id":"a2","seq":5,"threadId":"t","kind":"assistant","state":"running","text":"The fix is"}]
                """,
            )
        val items = listOf(item("u1", ItemKind.User, seq = 1)) + wire.take(2) + item("t1", ItemKind.Tool, seq = 4) + wire[2]
        assertEquals(listOf("u1", "a1", "work-bg", "a2"), TranscriptEntry.blocks(items).map { it.id }, "an answer shows while it streams")
        assertFalse(wire[0].isDelivery)

        // The host marks the final answer when the turn ends, as `src/transcripts.ts` applies it.
        val marked = RiverPilotJson.decodeFromString<RuntimeEvent>("""{"kind":"reply","threadId":"t","human":true,"itemId":"a2","inputId":"u1"}""")
        val answered = TranscriptReducer.apply(items, marked)
        assertTrue(answered.last().isDelivery)
        assertEquals(answered, TranscriptReducer.apply(answered, marked))
        assertEquals(items, TranscriptReducer.apply(items, marked.copy(human = null)), "a reply to another thread is not the user's answer")
        assertEquals(items, TranscriptReducer.apply(items, marked.copy(itemId = "unknown")))
        val update = answered.last().copy(reply = null, text = "The fix is installed.")
        val merged = TranscriptReducer.merge(answered, listOf(update)).last()
        assertEquals(true to update.text, merged.reply to merged.text)
    }

    @Test
    fun anchorsFollowItemsAcrossWorkRegroupingAndFallBackToTheClosestItem() {
        val items = listOf(item("u1", ItemKind.User, seq = 1), item("t1", ItemKind.Tool, seq = 2), item("t2", ItemKind.Tool, seq = 3))
        val entries = TranscriptEntry.blocks(items)
        val anchor = TranscriptAnchor.capture("work-t1", "t2", items, entries)
        assertEquals(TranscriptAnchor("work-t1", "t2", 3), anchor)
        assertNull(TranscriptAnchor.capture("work-t1", "u1", items, entries), "an item outside the group is not its anchor")
        assertNull(TranscriptAnchor.capture("u9", null, items, entries))

        val regrouped = listOf(items[0], item("t0", ItemKind.Tool, seq = 2), items[2])
        assertEquals(TranscriptAnchor("work-t0", "t2", 3), anchor?.restored(regrouped, TranscriptEntry.blocks(regrouped)))
        val without = regrouped.dropLast(1) + item("pending", ItemKind.User)
        assertEquals(TranscriptAnchor("work-t0", "t0", 2), anchor?.restored(without, TranscriptEntry.blocks(without)))
        assertNull(anchor?.restored(listOf(item("pending", ItemKind.User)), emptyList()), "unsequenced rows get no anchor")
    }

    @Test
    fun questionInboxListsPendingRequestsOfKnownThreadsOldestFirst() {
        val snapshot = Fixtures.snapshot()
        val host = HostState(Fixtures.MAC, "Mac", online = true, lastSeen = 0, snapshot = snapshot)
        val rows = QuestionInbox.rows(listOf(host))
        assertEquals(snapshot.items.count { it.isPendingRequest }, rows.size)
        assertEquals(rows.map { it.item.at ?: "" }.sorted(), rows.map { it.item.at ?: "" })
        assertTrue(rows.all { row -> snapshot.threads.any { it.id == row.item.threadId && it.title == row.threadTitle } })
        val orphaned = host.copy(snapshot = snapshot.copy(threads = emptyList()))
        assertTrue(QuestionInbox.rows(listOf(orphaned)).isEmpty())
    }

    @Test
    fun offlineNoticeWaitsEightSecondsAndIgnoresBriefGaps() {
        var notice = ConnectionNotice().update(available = false, nowMillis = 0)
        assertFalse(notice.isVisible(7_999))
        assertTrue(notice.isVisible(8_000))
        notice = notice.update(available = true, nowMillis = 9_000)
        assertFalse(notice.isVisible(60_000))
        notice = notice.update(available = false, nowMillis = 10_000)
        assertTrue(notice.isVisible(10_000), "a recovery shorter than 30 seconds does not restart the wait")
        notice = notice.update(available = true, nowMillis = 11_000).update(available = false, nowMillis = 41_000)
        assertFalse(notice.isVisible(41_000))
        assertTrue(notice.isVisible(49_000))
    }

    @Test
    fun anActionWhoseEffectIsUnknownIsNotSentAgainUntilTheHostAnswers() {
        val begun = checkNotNull(ActionSubmission().begin())
        assertNull(begun.begin(), "one submit at a time")
        val id = checkNotNull(begun.request)
        assertEquals(ActionFeedback.Unsent, begun.fail(id, RelayError.NotConnected("act", "h")).feedback)
        val unknown = begun.fail(id, RelayError.ConnectionLost("act", "h"))
        assertEquals(ActionFeedback.Unknown, unknown.feedback)
        assertNull(unknown.begin())
        assertEquals(begun, begun.fail(id + 1, RelayError.Closed()), "a stale failure changes nothing")
        assertEquals(ActionFeedback.Unconfirmed, unknown.reconcile(effectConfirmed = false).feedback)
        assertEquals(ActionFeedback.Ready, unknown.reconcile(effectConfirmed = true).feedback)
        assertEquals(ActionFeedback.Pending, begun.reconcile(effectConfirmed = false).feedback)
    }

    @Test
    fun markdownSplitsBlocksAndParsesInlineContent() {
        val blocks =
            MarkdownParser.blocks(
                """
                # Title

                Some **bold** text with `code`
                on two lines.

                ```swift
                let x = 1
                ```

                - one
                - [x] two

                | a | b |
                |---|---|
                | 1 | 2 |
                """.trimIndent(),
            )
        assertEquals(5, blocks.size, "$blocks")
        assertEquals(MarkdownBlock.Heading(1, listOf(Inline.Plain("Title"))), blocks[0])
        val paragraph = (blocks[1] as MarkdownBlock.Paragraph).inline
        assertEquals("Some bold text with code on two lines.", MarkdownParser.plain(paragraph))
        assertTrue(Inline.Strong(listOf(Inline.Plain("bold"))) in paragraph && Inline.CodeSpan("code") in paragraph)
        assertEquals(MarkdownBlock.Code("swift", "let x = 1"), blocks[2])
        val list = blocks[3] as MarkdownBlock.Listing
        assertFalse(list.ordered)
        assertEquals(2, list.items.size)
        assertEquals("☑ two", MarkdownParser.plain((list.items[1][0] as MarkdownBlock.Paragraph).inline))
        val table = blocks[4] as MarkdownBlock.Table
        assertEquals(listOf("a", "b"), table.header.map(MarkdownParser::plain))
        assertEquals(listOf(listOf("1", "2")), table.rows.map { row -> row.map(MarkdownParser::plain) })
    }

    @Test
    fun aPullPastTheNewestMessageAsksForOneRefreshPerGesture() {
        val pull = PullUpRefresh(threshold = 100f)
        assertFalse(pull.dragged(60f))
        assertFalse(pull.dragged(0f), "a step with nothing left over adds nothing")
        assertTrue(pull.dragged(40f), "the distance adds up across steps")
        assertFalse(pull.dragged(500f), "the same gesture does not ask twice")

        pull.scrolled()
        assertFalse(pull.dragged(500f), "scrolling away and back in the same gesture does not ask again")
        assertFalse(pull.dragged(-10f))
        assertFalse(pull.dragged(500f), "nor does moving down and up again")

        pull.released()
        assertFalse(pull.dragged(99f), "a new gesture starts from nothing")
        pull.released()
        assertFalse(pull.dragged(99f))
        assertTrue(pull.dragged(1f))
    }

    @Test
    fun aReportedMoveBackOrScrollStartsThePullAgain() {
        val reversed = PullUpRefresh(threshold = 72f)
        assertFalse(reversed.dragged(40f))
        assertFalse(reversed.dragged(-40f), "the finger moved back down, as on a list too short to scroll")
        assertFalse(reversed.dragged(32f), "up 40, down 40, up 32 is not a pull of 72")
        assertTrue(reversed.dragged(40f))

        val scrolled = PullUpRefresh(threshold = 72f)
        assertFalse(scrolled.dragged(40f))
        scrolled.scrolled()
        assertFalse(scrolled.dragged(40f), "the list scrolled in between")
        assertTrue(scrolled.dragged(32f))
    }

    @Test
    fun queuedMessageDecodesSteerAndComputesIsSteering() {
        val steered =
            RiverPilotJson.decodeFromString<QueuedMessage>(
                """{"id":"q1","threadId":"t","prompt":"Steer now","state":"queued","steer":true}""",
            )
        val editingSteer = steered.copy(state = "editing")
        val sending = steered.copy(steer = false, state = "sending")
        val afterTurn = steered.copy(steer = false, state = "queued")
        assertTrue(steered.isSteering)
        assertFalse(editingSteer.isSteering, "a steered message being edited stays in the queue")
        assertTrue(sending.isSteering)
        assertFalse(afterTurn.isSteering)
    }

    @Test
    fun openSystemAlertsDoNotFoldIntoAWorkEntry() {
        val items =
            listOf(
                item("u1", ItemKind.User, seq = 1),
                item("a1", ItemKind.Assistant, seq = 2, text = "Reply"),
                item("s1", ItemKind.System, ItemState.Complete, seq = 3),
                item("s2", ItemKind.System, ItemState.Resolved, seq = 4),
            )
        val entries = TranscriptEntry.blocks(items)
        // Open alert s1 is rendered separately as AlertCard and must not create a work group;
        // resolved system item s2 remains background work.
        assertEquals(listOf("u1", "a1", "work-s2"), entries.map { it.id })
    }
}
