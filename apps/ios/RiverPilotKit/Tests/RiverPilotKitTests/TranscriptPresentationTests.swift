import Testing

@testable import RiverPilotKit

struct TranscriptPresentationTests {
    private func item(_ id: String, _ kind: ItemKind, state: ItemState = .complete) -> Item {
        Item(id: id, threadId: "thread", kind: kind, text: id, state: state)
    }

    @Test func updatesStayInTheConversationAndTheRestIsWork() {
        let prompt = item("prompt", .user)
        let progress = item("progress", .assistant, state: .running)
        var notification = item("notice", .assistant)
        notification.notification = true
        var background = item("background", .assistant)
        background.display = "background"
        var silent = item("silent", .assistant)
        silent.text = " \n"
        let final = item("final", .assistant)
        var peerPrompt = item("peer-prompt", .user)
        peerPrompt.from = "other-thread"
        let system = item("system", .system)
        let error = item("error", .error)
        let question = item("question", .question, state: .pending)
        let approval = item("approval", .approval, state: .pending)
        let answered = item("answered", .question, state: .resolved)
        let approved = item("approved", .approval, state: .resolved)
        let items = [
            prompt, item("thinking", .reasoning), progress, item("tool", .tool), notification, background, silent, final,
            item("peer", .peer), peerPrompt, system, error, item("compaction", .compaction), question, approval, answered, approved,
        ]
        #expect(TranscriptEntry.blocks(items) == [
            .item(prompt), .work(id: "thinking", itemIDs: ["thinking"], running: false), .item(progress),
            .work(id: "tool", itemIDs: ["tool"], running: false), .item(notification),
            .work(id: "background", itemIDs: ["background"], running: false), .item(final),
            .work(id: "peer", itemIDs: ["peer", "peer-prompt"], running: false), .item(system), .item(error),
            .work(id: "compaction", itemIDs: ["compaction"], running: false),
            .item(question), .item(approval), .item(answered), .item(approved),
        ])
    }

    @Test func completedInvisibleRepliesAreNeitherBoundariesNorWorkSteps() throws {
        var first = item("first", .tool)
        first.at = "2026-01-01T00:00:00Z"
        var last = item("last", .tool)
        last.doneAt = "2026-01-01T00:00:27Z"
        let gaps = ["", " \n", "\u{2063}", "\t\u{200b}\u{200d}\u{fe0f}\u{e0100}\u{3000}"].enumerated().map { index, text in
            Item(id: "gap-\(index)", threadId: "thread", kind: .assistant, text: text, state: .complete, display: "reply")
        }
        #expect(TranscriptEntry.blocks(gaps).isEmpty)
        let items = [first] + gaps + [last]
        var transcript = TranscriptState()
        transcript.items = try JSONValue(encoding: items).decode()
        #expect(transcript.items == items)
        #expect(transcript.shown == [.work(id: first.id, itemIDs: [first.id, last.id], running: false)])
        guard case .work(_, let ids, _) = transcript.shown.first else { return }
        let work = transcript.items.filter { ids.contains($0.id) }
        #expect(WorkStep.steps(work).map(\.id) == [first.id, last.id])
        #expect(WorkSummary(items: work).duration == 27)
    }

    @Test func visibleOrStructuredRepliesStayInTheConversation() throws {
        let base: [String: JSONValue] = [
            "id": "a", "threadId": "t", "kind": "assistant", "state": "complete", "text": "\u{2063}",
        ]
        let variants: [[String: JSONValue]] = [
            ["text": "\u{2063}你好 👩‍💻"], ["text": "\u{0301}"], ["textBytes": 4096],
            ["attachments": [["name": "chart", "path": "chart.png", "mediaType": "image/png"]]],
            ["needs": [["kind": "decision", "url": "thread:t", "title": "Review"]]],
            ["answers": "prompt"], ["to": "caller"], ["from": "source"], ["state": "pending"],
        ]
        for fields in variants {
            let wire = JSONValue.object(base.merging(fields) { _, value in value })
            let reply = try wire.decode(Item.self)
            #expect(TranscriptEntry.blocks([reply]) == [.item(reply)], "\(fields)")
            #expect(try JSONValue(encoding: reply) == wire)
        }
    }

    @Test func aLiveReplyAddressRestoresTheSameRowAsAnAddressedHistoryItem() throws {
        let blank = Item(id: "a", threadId: "thread", kind: .assistant, text: "\u{2063}", state: .complete)
        let event: JSONValue = ["kind": "reply", "threadId": "thread", "itemId": "a", "to": "caller"]
        var transcript = TranscriptState()
        transcript.items = [blank]
        #expect(transcript.shown.isEmpty)
        transcript.items = TranscriptReducer.apply(transcript.items, event: try event.decode())
        var addressed = blank
        addressed.to = "caller"
        #expect(transcript.shown == [.item(addressed)])
        transcript.items = TranscriptReducer.merge(transcript.items, [blank])
        #expect(transcript.shown == [.item(addressed)])
    }

    @Test func inPlaceTransitionsRegroupSilentRepliesEvenInsideBackgroundWork() {
        let first = item("first", .tool)
        let last = item("last", .tool, state: .running)
        var reply = Item(id: "a", threadId: "thread", kind: .assistant, text: "\u{2063}", state: .running)
        var transcript = TranscriptState()
        transcript.items = [first, reply, last]
        #expect(transcript.entries.map(\.id) == ["work-first", "a", "work-last"])
        reply.state = .complete
        transcript.items = TranscriptReducer.apply(transcript.items, event: RuntimeEvent(kind: "item", threadId: "thread", item: reply))
        #expect(transcript.shown == [.work(id: "first", itemIDs: ["first", "last"], running: true)])
        transcript.items[1].display = "background"
        transcript.items[1].text += "Checking"
        #expect(transcript.shown == [.work(id: "first", itemIDs: ["first", "a", "last"], running: true)])
        transcript.items[1].text = "\u{2063}"
        #expect(transcript.shown == [.work(id: "first", itemIDs: ["first", "last"], running: true)])
        transcript.items[1].display = "reply"
        transcript.items[1].text += "Done"
        #expect(transcript.entries.map(\.id) == ["work-first", "a", "work-last"])
    }

    @Test func aPersistentThreadShowsEveryReplyOutsideWorking() throws {
        let tool: JSONValue = ["name": "bash", "arguments": ["command": "rg reply"]]
        let rows: [[String: JSONValue]] = [
            ["id": "prompt-1", "kind": "user", "text": "Fix the transcript", "display": "reply"],
            ["id": "think-1", "kind": "reasoning", "text": "Reading the view"],
            ["id": "bash-1", "kind": "tool", "text": "", "tool": tool],
            ["id": "reply-1", "kind": "assistant", "text": "Found the cause.", "display": "reply", "reply": true],
            ["id": "tick", "kind": "user", "text": "Reminder: check CI", "scheduled": true],
            ["id": "peer-1", "kind": "peer", "text": "CI settled"],
            ["id": "notify", "kind": "assistant", "text": "The PR is ready.", "display": "reply", "notification": true],
            ["id": "aside", "kind": "assistant", "text": "Checking the queue", "display": "background"],
            ["id": "reply-2", "kind": "assistant", "text": "CI is green.", "display": "reply"],
            ["id": "peer-request", "kind": "user", "text": "Review this branch", "from": "other-thread"],
            ["id": "bash-2", "kind": "tool", "text": "", "tool": tool],
            ["id": "reply-3", "kind": "assistant", "text": "Reviewed.", "display": "reply"],
            ["id": "prompt-2", "kind": "user", "text": "Ship it", "display": "reply"],
            ["id": "think-2", "kind": "reasoning", "text": "Opening the PR"],
            ["id": "reply-4", "kind": "assistant", "text": "Opened.", "display": "reply"],
        ]
        let items = try rows.enumerated().map { index, fields in
            let base: [String: JSONValue] = ["threadId": "thread", "state": "complete", "seq": .number(Double(index + 1))]
            return try JSONValue.object(base.merging(fields) { _, new in new }).decode(Item.self)
        }
        let entries = TranscriptEntry.blocks(items)
        let shown = entries.compactMap { entry -> String? in
            if case .item(let item) = entry { return item.id }
            return nil
        }
        let work = entries.flatMap { entry -> [String] in
            if case .work(_, let ids, _) = entry { return ids }
            return []
        }
        #expect(items.filter { $0.display == "reply" && $0.kind == .assistant }.allSatisfy { entries.contains(.item($0)) })
        #expect(shown == ["prompt-1", "reply-1", "notify", "reply-2", "reply-3", "prompt-2", "reply-4"])
        #expect(work == ["think-1", "bash-1", "tick", "peer-1", "aside", "peer-request", "bash-2", "think-2"])
        #expect(shown.filter { $0 == "notify" }.count == 1)
    }

    @Test func aHumanReplyEventPromotesBackgroundProseInPlace() {
        var prose = item("prose", .assistant)
        prose.display = "background"
        let call = item("call", .tool, state: .running)
        #expect(TranscriptEntry.blocks([prose, call]) == [.work(id: "prose", itemIDs: ["prose", "call"], running: true)])
        let promoted = TranscriptReducer.apply(
            [prose, call], event: RuntimeEvent(kind: "reply", threadId: "thread", itemId: "prose", human: true))
        #expect(promoted.map(\.id) == ["prose", "call"])
        #expect(promoted.first?.display == "reply")
        #expect(TranscriptEntry.blocks(promoted) == [.item(promoted[0]), .work(id: "call", itemIDs: ["call"], running: true)])
        let peer = TranscriptReducer.apply([prose, call], event: RuntimeEvent(kind: "reply", threadId: "thread", itemId: "prose"))
        #expect(peer == [prose, call])
    }

    @Test func scheduledAndPeerPromptsAreNotOwnPrompts() throws {
        let fields: [[String: JSONValue]] = [
            ["id": "legacy"],
            ["id": "own", "scheduled": false],
            ["id": "scheduled", "scheduled": true],
            ["id": "peer", "from": "other-thread"],
        ]
        let items = try fields.map { fields in
            let base: [String: JSONValue] = [
                "threadId": "thread", "kind": "user", "state": "complete", "text": "同じ内容",
            ]
            return try JSONValue.object(base.merging(fields) { _, new in new }).decode(Item.self)
        }
        let queued = try fields.map { fields in
            let base: [String: JSONValue] = [
                "threadId": "thread", "state": "queued", "prompt": "同じ内容",
            ]
            return try JSONValue.object(base.merging(fields) { _, new in new }).decode(QueuedMessage.self)
        }
        #expect(items.filter(\.isOwnPrompt).map(\.id) == ["legacy", "own"])
        #expect(queued.filter(\.isOwnPrompt).map(\.id) == ["legacy", "own"])
        #expect(items.first?.scheduled == nil)
        #expect(queued.first?.scheduled == nil)
        #expect(TranscriptEntry.blocks(items) == [
            .item(items[0]), .item(items[1]), .work(id: "scheduled", itemIDs: ["scheduled", "peer"], running: false),
        ])
        let encoded = try JSONValue(encoding: items[2])
        #expect(encoded["scheduled"] == true)
        #expect(try JSONValue(encoding: queued[2])["scheduled"] == true)
    }

    @Test func notificationIdentityComesFromTheWireNotTextOrToolName() throws {
        let legacy: JSONValue = [
            "id": "old", "threadId": "thread", "kind": "assistant", "state": "complete",
            "text": "notify_user: done", "reply": true, "display": "reply",
        ]
        let old = try legacy.decode(Item.self)
        var fields = try #require(legacy.objectValue)
        fields["id"] = "new"
        fields["notification"] = true
        fields["text"] = "結果が出ました"
        let notification = try JSONValue.object(fields).decode(Item.self)
        var tool = item("tool", .tool)
        tool.tool = ToolCall(name: "notify_user", arguments: ["message": "a call is not delivery"])
        #expect(old.notification == nil)
        #expect(notification.notification == true)
        #expect(TranscriptEntry.blocks([old, tool, notification]) == [
            .item(old), .work(id: "tool", itemIDs: ["tool"], running: false), .item(notification),
        ])
    }

    @Test func legacyUpdatesDoNotEraseKnownNotificationIdentity() {
        var notification = item("notice", .assistant)
        notification.notification = true
        var update = notification
        update.notification = nil
        update.text = "Updated delivery"
        let merged = TranscriptReducer.merge([notification], [update])
        #expect(merged.first?.notification == true)
        #expect(merged.first?.text == update.text)
        #expect(TranscriptEntry.blocks(merged) == merged.map(TranscriptEntry.item))
    }

    @Test func streamingWorkKeepsItsIdentityAndDoesNotExposeTraceText() {
        let first = item("work", .reasoning, state: .running)
        var updated = first
        updated.text = String(repeating: "long trace\n", count: 10_000)
        #expect(TranscriptEntry.blocks([first]) == TranscriptEntry.blocks([updated]))
        #expect(TranscriptEntry.blocks([updated, item("next", .tool)]).first?.id == "work-work")
    }

    @Test func anchorsFollowItemsAcrossWorkRegrouping() throws {
        let tool = Item(id: "tool", seq: 6, threadId: "thread", kind: .tool, text: "", state: .complete)
        var reply = Item(id: "reply", seq: 7, threadId: "thread", kind: .assistant, text: "", state: .running)
        let original = [tool, reply]
        let anchor = try #require(TranscriptAnchor.capture(entryID: reply.id, items: original, entries: TranscriptEntry.blocks(original)))
        reply.state = .complete
        let updated = [tool, reply]
        let restored = try #require(anchor.restored(items: updated, entries: TranscriptEntry.blocks(updated)))
        // The finished reply has no visible row or step. Follow the nearest visible item.
        #expect(restored.itemID == tool.id)
        #expect(restored.entryID == "work-tool")
        #expect(restored.seq == 6)
        let work = try #require(TranscriptAnchor.capture(entryID: restored.entryID, items: updated, entries: TranscriptEntry.blocks(updated)))
        #expect(work.itemID == tool.id)
        #expect(work.seq == 6)
    }

    @Test func aDisappearingReplySkipsAnAnswerFoldedIntoItsQuestion() throws {
        var question = item("q", .question, state: .resolved)
        question.seq = 1
        question.request = ItemRequest(id: "q", question: true, questions: [
            Question(id: "q", question: "Which caches may go?", answer: Answer(selected: ["Keep everything"])),
        ])
        var folded = try answer(to: question.id)
        folded.seq = 5
        var reply = Item(id: "reply", seq: 6, threadId: "thread", kind: .assistant, text: "\u{2063}", state: .running)
        let original = [question, folded, reply]
        let anchor = try #require(TranscriptAnchor.capture(entryID: reply.id, items: original, entries: TranscriptEntry.blocks(original)))
        reply.state = .complete
        let updated = [question, folded, reply]
        let entries = TranscriptEntry.blocks(updated)
        #expect(entries == [.item(question)])
        #expect(anchor.restored(items: updated, entries: entries)?.itemID == question.id)
    }

    @Test func workAnchorsCaptureTheVisibleDetailRatherThanTheFirstGroupItem() throws {
        let items = [
            Item(id: "snapshot-tool", seq: 1, threadId: "thread", kind: .tool, text: "", state: .running),
            Item(id: "visible", seq: 150, threadId: "thread", kind: .reasoning, text: "Visible work", state: .complete),
            Item(id: "newer", seq: 250, threadId: "thread", kind: .reasoning, text: "New work", state: .complete),
        ]
        let entries = TranscriptEntry.blocks(items)
        let entryID = try #require(entries.first?.id)
        let anchor = try #require(TranscriptAnchor.capture(entryID: entryID, itemID: "visible", items: items, entries: entries))
        #expect(anchor.seq == 150)
        #expect(anchor.itemID == "visible")
        #expect(anchor.entryID == "work-snapshot-tool")
        let changed = Array(items.dropFirst())
        let restored = try #require(anchor.restored(items: changed, entries: TranscriptEntry.blocks(changed)))
        #expect(restored.itemID == "visible")
        #expect(restored.entryID == "work-visible")
        #expect(restored.seq == 150)
        #expect(TranscriptAnchor.capture(entryID: entryID, itemID: "missing", items: items, entries: entries) == nil)
    }

    @Test func deletedAnchorsUseTheClosestActualHistoryItem() throws {
        let old = Item(id: "deleted", seq: 10, threadId: "thread", kind: .user, text: "Old prompt", state: .complete)
        let anchor = try #require(TranscriptAnchor.capture(entryID: old.id, items: [old], entries: TranscriptEntry.blocks([old])))
        let items = [
            Item(id: "nearby-work", seq: 9, threadId: "thread", kind: .tool, text: "", state: .complete),
            Item(id: "notice", seq: 11, threadId: "thread", kind: .assistant, text: "Delivered", state: .complete, notification: true),
        ]
        let restored = try #require(anchor.restored(items: items, entries: TranscriptEntry.blocks(items)))
        #expect(restored.itemID == "nearby-work")
        #expect(restored.entryID == "work-nearby-work")
        #expect(restored.seq == 9)
        #expect(anchor.restored(items: [], entries: []) == nil)
    }

    @Test func anchorsDoNotInventSequenceNumbersForUnsequencedRows() {
        let prompt = item("prompt", .user)
        #expect(TranscriptAnchor.capture(entryID: prompt.id, items: [prompt], entries: [.item(prompt)]) == nil)
        #expect(TranscriptAnchor.capture(entryID: "bottom", items: [prompt], entries: [.item(prompt)]) == nil)
    }

    @Test func resolvingARequestKeepsItInTheConversation() {
        var question = item("question", .question, state: .pending)
        #expect(TranscriptEntry.blocks([question]) == [.item(question)])
        question.state = .resolved
        #expect(TranscriptEntry.blocks([question]) == [.item(question)])
    }

    /// An answer item as the host sends it: the typed `message`, and the
    /// prompt the model reads, which is never shown.
    private func answer(to id: String) throws -> Item {
        let question: JSONValue = [
            "id": .string(id), "question": "Which caches may go?", "options": ["Nightly snapshots", "Keep everything"],
            "multiple": true, "answer": ["selected": ["Keep everything"], "text": "Ask the release team", "skipped": false],
        ]
        let item: JSONValue = [
            "id": .string("answer-\(id)"), "threadId": "thread", "kind": "user", "state": "complete",
            "text": "Answers to your questions (ID q): [{\"id\": \"q\"}]", "answerTo": .string(id),
            "message": ["type": "answer", "question": .string(id), "via": "needs_you", "questions": [question]],
        ]
        return try item.decode()
    }

    @Test func anAnswerShowsTheChosenAnswerThenTheQuestion() throws {
        let item = try answer(to: "q")
        #expect(item.answers == [AnsweredQuestion(id: "q", answer: "Keep everything · Ask the release team", question: "Which caches may go?")])
        let stored: Item = try JSONValue(encoding: item).decode()
        #expect(stored.answers == item.answers)
        #expect(self.item("prompt", .user).answers == nil)
        var skipped = try answer(to: "q")
        skipped.message = nil
        skipped.request = ItemRequest(id: "q", question: true, questions: [
            Question(id: "q", question: "Delete it?", answer: Answer(skipped: true)),
        ])
        #expect(skipped.answers == [AnsweredQuestion(id: "q", answer: "Skipped", question: "Delete it?")])
        var bare = try answer(to: "q")
        bare.message = .answer(AnswerMessage(question: "q", questions: []))
        #expect(bare.answers == [])
        bare.message = nil
        #expect(bare.answers == [])
    }

    @Test func anAnswerFoldsIntoAQuestionCardThatShowsIt() throws {
        let reply = try answer(to: "q")
        var question = item("q", .question, state: .resolved)
        #expect(TranscriptEntry.blocks([question, reply]) == [.item(question), .item(reply)])
        question.request = ItemRequest(id: "q", question: true, questions: [Question(id: "q", question: "Which caches may go?")])
        #expect(TranscriptEntry.blocks([question, reply]) == [.item(question), .item(reply)])
        question.request?.questions?[0].answer = Answer(selected: ["Keep everything"])
        #expect(TranscriptEntry.blocks([question, reply]) == [.item(question)])
        #expect(TranscriptEntry.blocks([reply]) == [.item(reply)])
    }
}
