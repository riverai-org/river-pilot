import Testing

@testable import RiverPilotKit

struct TranscriptWindowTests {
    private static let window = TranscriptState.window

    private func prompts(_ seqs: ClosedRange<Int>) -> [Item] {
        seqs.map { Item(id: "p\($0)", seq: $0, threadId: "t", kind: .user, text: "\($0)", state: .complete) }
    }

    private func state(_ count: Int) -> TranscriptState {
        var state = TranscriptState()
        state.items = prompts(1...count)
        return state
    }

    @Test func aLoadShowsTheNewestEntriesAndArrivalsNeverPushOneOut() {
        var transcript = state(250)
        #expect(transcript.shown.map(\.id) == (151...250).map { "p\($0)" })
        #expect(transcript.hidesEarlier)
        transcript.items += prompts(251...260)
        #expect(transcript.shown.first?.id == "p151")
        #expect(transcript.shown.last?.id == "p260")
        #expect(!state(Self.window).hidesEarlier)
        #expect(state(Self.window).shown.count == Self.window)
    }

    @Test func revealingReachesEveryLoadedEntryAndKeepsTheAnchoredRow() throws {
        var transcript = state(250)
        let top = try #require(transcript.shown.first)
        transcript.scrollAnchor = TranscriptAnchor(entryID: top.id, itemID: top.id, seq: 151)
        var counts: [Int] = []
        while transcript.hidesEarlier {
            transcript.revealEarlier()
            counts.append(transcript.shown.count)
            #expect(transcript.scrollAnchor?.entryID == top.id, "growing the window keeps the scroll anchor")
            #expect(transcript.shown.contains(top))
        }
        #expect(counts == [200, 250])
        #expect(Array(transcript.shown) == transcript.entries)
    }

    @Test func movingTheWindowChangesTheRevision() {
        var transcript = state(250)
        let loaded = transcript
        transcript.revealEarlier()
        #expect(transcript != loaded)
        let revealed = transcript
        transcript.pinToNewest()
        #expect(transcript != revealed)
    }

    @Test func aRestoredAnchorAboveTheWindowWidensIt() {
        var transcript = state(250)
        transcript.scrollAnchor = TranscriptAnchor(entryID: "p10", itemID: "p10", seq: 10)
        #expect(transcript.shown.first?.id == "p10")
        #expect(transcript.shown.last?.id == "p250")
        transcript.scrollAnchor = nil
        #expect(transcript.shown.first?.id == "p151")
    }

    @Test func followingTheNewestShrinksTheWindowBack() {
        var transcript = state(250)
        transcript.revealEarlier()
        transcript.items += prompts(251...300)
        #expect(transcript.shown.count == 200 + 50)
        transcript.pinToNewest()
        #expect(transcript.shown.map(\.id) == (201...300).map { "p\($0)" })
        var short = state(40)
        short.pinToNewest()
        #expect(short.shown.count == 40)
    }

    @Test func aWorkGroupThatBeganBeforeTheWindowButHoldsNewItemsShows() {
        var transcript = state(300)
        #expect(transcript.floor == 201)
        let stale = Item(id: "old-tool", seq: 1, threadId: "t", kind: .tool, text: "", state: .running)
        let work = (201...300).map { (seq: Int) in
            Item(id: "w\(seq)", seq: seq, threadId: "t", kind: .tool, text: "", state: .complete)
        }
        transcript.items = [stale] + work
        #expect(transcript.floor == 201)
        #expect(transcript.shown == [.work(id: "old-tool", itemIDs: ["old-tool"] + work.map(\.id), running: true)])
    }

    @Test func workGroupsAreWindowedByTheSeqOfTheirLastItem() {
        var items: [Item] = []
        for seq in stride(from: 1, through: 600, by: 3) {
            items.append(Item(id: "p\(seq)", seq: seq, threadId: "t", kind: .user, text: "go", state: .complete))
            items.append(Item(id: "r\(seq)", seq: seq + 1, threadId: "t", kind: .reasoning, text: "hm", state: .complete))
            items.append(Item(id: "t\(seq)", seq: seq + 2, threadId: "t", kind: .tool, text: "", state: .complete))
        }
        var transcript = TranscriptState()
        transcript.items = items
        #expect(transcript.shown.count == Self.window)
        #expect(transcript.shown.first == .item(items[450]))
        #expect(transcript.entries == TranscriptEntry.blocks(items))
    }

    @Test func inPlaceStreamingUpdatesAdvanceRevisionAndMatchFullRegrouping() {
        var items: [Item] = [
            Item(id: "u1", seq: 1, threadId: "t", kind: .user, text: "hello", state: .complete),
            Item(id: "t1", seq: 2, threadId: "t", kind: .tool, text: "", state: .running, tool: ToolCall(name: "bash", arguments: ["command": "ls"], output: "a")),
            Item(id: "a1", seq: 3, threadId: "t", kind: .assistant, text: "hel", state: .running),
        ]
        var transcript = TranscriptState()
        transcript.items = items

        let rev0 = transcript.revision
        items[1].tool?.output = "a\nb\nc"
        transcript.items = items
        #expect(transcript.revision > rev0)
        #expect(transcript.entries == TranscriptEntry.blocks(items))

        let rev1 = transcript.revision
        items[2].text = "hello world"
        transcript.items = items
        #expect(transcript.revision > rev1)
        #expect(transcript.entries == TranscriptEntry.blocks(items))

        items[1].state = .complete
        items[2].state = .complete
        transcript.items = items
        #expect(transcript.entries == TranscriptEntry.blocks(items))
    }
}
