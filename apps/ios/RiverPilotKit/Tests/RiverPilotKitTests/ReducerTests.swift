import Foundation
import Testing

@testable import RiverPilotKit

struct ReducerTests {
    /// A `notification` event, as a host sends it, leaves the agent's message and the priority
    /// it asked for with the thread; an item that is no such message leaves nothing.
    @Test func aNotificationEventLeavesTheAgentsMessageWithItsThread() throws {
        func event(_ json: String) throws -> RuntimeEvent { try JSONDecoder().decode(RuntimeEvent.self, from: Data(json.utf8)) }
        let item = #"{"id":"n1","threadId":"t","kind":"assistant","text":"  The build is green.\n","state":"complete","notification":true,"display":"reply"}"#
        var snapshot = Snapshot(threads: [RiverPilotThread(id: "t", title: "Build")])
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: try event(#"{"kind":"item","threadId":"t","item":\#(item)}"#))
        #expect(snapshot.notices == nil, "a reply is not a message to the user")
        snapshot = SnapshotReducer.apply(
            snapshot, metadataEvent: try event(#"{"kind":"notification","threadId":"t","inputId":"i","priority":"fyi","item":\#(item)}"#))
        #expect(snapshot.notices?["t"] == ThreadNotice(item: "n1", text: "The build is green.", priority: "fyi"))
        #expect(snapshot.notices?["t"]?.alerts == false)
        #expect(snapshot.items.isEmpty, "the message itself stays out of the snapshot")

        let long = ThreadNotice(item: "n2", text: String(repeating: "x", count: ThreadNotice.textLimit + 9))
        #expect(long.text.count == ThreadNotice.textLimit)
        #expect(long.alerts, "a host that names no priority asks for an alert")
        #expect(ThreadNotice(item: "n3", text: "Down", priority: "urgent").alerts)

        let host = HostState(id: "mac", name: "Studio Mac", online: true, lastSeen: Date(timeIntervalSince1970: 0), snapshot: snapshot)
        #expect(Fleet.ownedThreads(hosts: [host]).first?.notice?.item == "n1")
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: RuntimeEvent(kind: "threadDeleted", threadId: "t", deleted: true))
        #expect(snapshot.notices?["t"] == nil)
    }

    @Test func replayingTheFixtureEventsUpdatesSnapshotMetadata() throws {
        var snapshot = try Fixtures.snapshot()
        let events = try Fixtures.runtimeEvents()
        let ship = Fixtures.ship
        func thread(_ id: String) -> RiverPilotThread? { snapshot.threads.first { $0.id == id } }

        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[0])
        #expect(thread(ship)?.status == .running)
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[1])
        #expect(!snapshot.items.contains { $0.id == "a2" }, "assistant items stay out of the snapshot")
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[3])
        #expect(thread(ship)?.runningTools == ["t3"])
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[4])
        #expect(snapshot.items.contains { $0.id == "t3" && $0.state == .pending }, "pending tools join the snapshot")
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[5])
        #expect(!snapshot.items.contains { $0.id == "t3" }, "completed tools leave the snapshot")
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[6])
        #expect(thread(ship)?.compacting == true)
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[7])
        #expect(thread(ship)?.compacting == false)
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[10])
        #expect(thread(ship)?.status == .idle)
        #expect(thread(ship)?.runningTools == [])
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[11])
        #expect(thread(ship)?.unread == true, "thread events replace the thread")
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[12])
        #expect(thread(ship)?.retry?.attempt == 1)
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[13])
        #expect(thread(ship)?.retry == nil)
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[14])
        #expect(snapshot.queued.isEmpty, "queue events replace the thread's queue")
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[15])
        #expect(thread(Fixtures.janitor)?.status == .failed)
        #expect(snapshot.items.first { $0.id == "ap1" }?.state == .resolved, "a terminal status resolves pending approvals")
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: events[17])
        #expect(thread(Fixtures.retired) == nil)
        #expect(snapshot.threads.count == 3)
    }

    @Test func systemItemsCountAsAlertsUntilResolved() {
        var snapshot = Snapshot(threads: [RiverPilotThread(id: "t", title: "T")])
        let alert = Item(id: "s1", threadId: "t", kind: .system, text: "boom", state: .complete)
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: RuntimeEvent(kind: "item", threadId: "t", item: alert))
        #expect(snapshot.alerts["t"] == 1)
        var resolved = alert
        resolved.state = .resolved
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: RuntimeEvent(kind: "item", threadId: "t", item: resolved))
        #expect(snapshot.alerts["t"] == nil)
        var reopened = alert
        reopened.text = "again"
        snapshot = SnapshotReducer.apply(snapshot, metadataEvent: RuntimeEvent(kind: "item", threadId: "t", item: reopened))
        #expect(snapshot.alerts["t"] == nil, "a resolved control item stays resolved")
    }

    @Test func transcriptStreamsAssistantTextAndKeepsSeqOrder() throws {
        let page = try Fixtures.transcriptPage()
        var items = TranscriptReducer.merge(page.items + (page.related ?? []), [])
        let events = try Fixtures.runtimeEvents()
        items = TranscriptReducer.apply(items, event: events[1])
        #expect(items.last?.id == "a2" && items.last?.text == "Looking at")
        items = TranscriptReducer.apply(items, event: events[2])
        #expect(items.last?.text == "Looking at the Origin check")
        #expect(items.filter { $0.id == "a2" }.count == 1)
        items = TranscriptReducer.apply(items, event: events[4])
        items = TranscriptReducer.apply(items, event: events[5])
        #expect(items.last?.id == "t3" && items.last?.tool?.output?.contains("19 passed") == true)
        items = TranscriptReducer.apply(items, event: events[8])
        #expect(items.first { $0.id == "a2" }?.state == .complete)
        items = TranscriptReducer.apply(items, event: events[9])
        #expect(items.last?.id == "n1")
        items = TranscriptReducer.apply(items, event: events[12])
        #expect(!items.contains { $0.id == "a2" }, "retry discards the items it names")
        let running = items.first { $0.id == "t2" }
        #expect(running?.state == .running)
        items = TranscriptReducer.apply(items, event: events[10])
        #expect(items.first { $0.id == "t2" }?.state == .running, "idle completes text, not tools")
        #expect(TranscriptReducer.apply(items, event: RuntimeEvent(kind: "threadDeleted", threadId: Fixtures.ship)).isEmpty)
    }

    @Test func mergeKeepsCompleteOverRunningAndResolvedOverEverything() {
        let complete = Item(id: "a", seq: 1, threadId: "t", kind: .assistant, text: "done", state: .complete)
        let running = Item(id: "a", seq: 1, threadId: "t", kind: .assistant, text: "do", state: .running)
        #expect(TranscriptReducer.merge([complete], [running]) == [complete])
        let resolved = Item(id: "q", seq: 2, threadId: "t", kind: .question, text: "?", state: .resolved)
        let pending = Item(id: "q", seq: 2, threadId: "t", kind: .question, text: "?", state: .pending)
        #expect(TranscriptReducer.merge([resolved], [pending]) == [resolved])
        let unsequenced = Item(id: "u", threadId: "t", kind: .user, text: "hi", state: .complete)
        #expect(TranscriptReducer.merge([unsequenced], [complete]).map(\.id) == ["a", "u"], "items without seq sort last")
    }

    @Test func threadsGroupByWarpInDesktopOrder() throws {
        let snapshot = try Fixtures.snapshot()
        let host = HostState(
            id: Fixtures.mac, name: "Mac", online: true, lastSeen: Date(), snapshot: snapshot,
            warps: snapshot.warps ?? [], questionBatches: true, error: nil, syncGeneration: 1)
        let sections = ThreadGrouping.byWarp(hosts: [host])
        #expect(sections.map(\.title) == ["River Pilot", "Threads"])
        let riverPilot = sections[0]
        #expect(riverPilot.rows.map(\.thread.id) == [Fixtures.ship, Fixtures.review], "desktop positions win over attention")
        #expect(riverPilot.rows.map(\.attention) == [.running, .waiting])
        #expect(sections[1].rows.map(\.thread.id) == [Fixtures.janitor], "retired threads are hidden")
        #expect(sections[1].rows[0].attention == .waiting)
    }

    @Test func pendingSendsClearWhenEchoedOrQueued() {
        let item = Item(id: "r1", threadId: "t", kind: .user, text: "hi", state: .complete)
        let pending = [PendingSend(item: item)]
        #expect(PendingSend.undelivered(pending, items: [], queued: []).count == 1)
        #expect(PendingSend.undelivered(pending, items: [item], queued: []).isEmpty)
        let queued = QueuedMessage(id: "r1", threadId: "t", prompt: "hi", state: "queued", from: nil)
        #expect(PendingSend.undelivered(pending, items: [], queued: [queued]).isEmpty)
    }

    @Test func markdownInListsAndQuotesKeepsNoMarksOfTheirs() {
        let blocks = MarkdownParser.blocks("- One **bold** thing\n  - Under it\n\n1. First\n\n> Said `so`")
        guard blocks.count == 3, case .list(_, false, let bullets) = blocks[0], case .list(_, true, let numbers) = blocks[1],
            case .quote(_, let quoted) = blocks[2]
        else { Issue.record("unexpected blocks: \(blocks)"); return }
        func inline(_ block: MarkdownBlock?) -> String? {
            if case .paragraph(_, let inline) = block { inline } else { nil }
        }
        #expect(inline(bullets[0].first) == "One **bold** thing")
        guard case .list(_, _, let nested) = bullets[0].last else { Issue.record("no nested list"); return }
        #expect(inline(nested[0].first) == "Under it")
        #expect(inline(numbers[0].first) == "First")
        #expect(inline(quoted.first) == "Said `so`")
    }

    @Test func markdownSplitsBlocksAndKeepsInlineSource() {
        let blocks = MarkdownParser.blocks("""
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
            """)
        guard blocks.count == 5 else {
            Issue.record("expected 5 blocks, got \(blocks)")
            return
        }
        guard case .heading(_, 1, "Title") = blocks[0] else { Issue.record("heading"); return }
        guard case .paragraph(_, let inline) = blocks[1] else { Issue.record("paragraph"); return }
        #expect(inline == "Some **bold** text with `code` on two lines.")
        guard case .code(_, "swift", "let x = 1") = blocks[2] else { Issue.record("code \(blocks[2])"); return }
        guard case .list(_, false, let items) = blocks[3], items.count == 2 else { Issue.record("list"); return }
        guard case .paragraph(_, let checked) = items[1][0] else { Issue.record("checkbox"); return }
        #expect(checked.hasPrefix("☑ "))
        guard case .table(_, ["a", "b"], [["1", "2"]]) = blocks[4] else { Issue.record("table \(blocks[4])"); return }
    }

    @Test(arguments: [UInt64](0..<20))
    func liveItemsLandWhereTheFullMergePutsThem(seed: UInt64) throws {
        var random = SplitMix(state: seed)
        let states: [ItemState] = [.running, .complete, .pending, .resolved]
        func item(_ id: String, seq: Int?) -> Item {
            Item(id: id, seq: seq, threadId: "t", kind: .assistant, text: id, state: states.randomElement(using: &random)!)
        }
        var newest = 100
        let page = (0..<Int.random(in: 0...20, using: &random)).map { index in
            item("page-\(index)", seq: Int.random(in: 0..<10, using: &random) == 0 ? nil : Int.random(in: 0...newest, using: &random))
        }
        var fast = TranscriptReducer.merge([], page)
        var full = fast
        for step in 0..<300 {
            var incoming: Item
            let roll = Int.random(in: 0..<100, using: &random)
            if roll < 30, let existing = full.randomElement(using: &random) {
                incoming = existing
                incoming.state = states.randomElement(using: &random)!
                incoming.text = "edit \(step)"
                if Bool.random(using: &random) { incoming.seq = Int.random(in: 0...newest, using: &random) }
            } else {
                newest += Int.random(in: 0...2, using: &random)
                let seq = roll < 45 ? Int.random(in: 0...newest, using: &random) : roll < 50 ? nil : newest
                incoming = item("live-\(step)", seq: seq)
            }
            let event = RuntimeEvent(kind: Bool.random(using: &random) ? "item" : "notification", threadId: "t", item: incoming)
            fast = TranscriptReducer.apply(fast, event: event)
            full = TranscriptReducer.merge(full, [incoming])
            try #require(fast == full, "seed \(seed), step \(step): \(incoming.id) at seq \(String(describing: incoming.seq))")
        }
    }

    @Test func everyTranscriptMutationChangesItsRevision() {
        let item = Item(id: "a", seq: 1, threadId: "t", kind: .assistant, text: "a", state: .complete)
        let mutations: [(String, (inout TranscriptState) -> Void)] = [
            ("items", { $0.items = [item] }),
            ("items", { $0.items[0].text = "edited" }),
            ("loaded", { $0.loaded = true }),
            ("loading", { $0.loading = true }),
            ("before", { $0.before = 5 }),
            ("error", { $0.error = "failed" }),
            ("generation", { $0.generation = 3 }),
            ("hubCopy", { $0.hubCopy = true }),
            ("scrollAnchor", { $0.scrollAnchor = TranscriptAnchor(entryID: "a", itemID: "a", seq: 1) }),
        ]
        let fields = Set(Mirror(reflecting: TranscriptState()).children.compactMap(\.label))
        #expect(fields == Set(mutations.map(\.0) + ["entries", "entrySeqs", "shown", "floor", "revision", "renderRevision"]), "a new field needs a mutation here")
        #expect(TranscriptState() == TranscriptState())
        var state = TranscriptState()
        state.items = [item]
        for (name, mutate) in mutations {
            let copy = state
            var changed = state
            mutate(&changed)
            var sibling = state
            mutate(&sibling)
            #expect(copy == state)
            #expect(changed != copy, "setting \(name) changes the revision")
            #expect(sibling != changed, "two edits of one state never share a revision")
            state = changed
        }
    }
}

private struct SplitMix: RandomNumberGenerator {
    var state: UInt64

    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var mixed = state
        mixed = (mixed ^ (mixed >> 30)) &* 0xBF58_476D_1CE4_E5B9
        mixed = (mixed ^ (mixed >> 27)) &* 0x94D0_49BB_1331_11EB
        return mixed ^ (mixed >> 31)
    }
}
