import RiverPilotKit
import Testing

@testable import RiverPilot

@MainActor
struct TranscriptBaselineTests {
    @Test func assistantRepliesShowOutsideWorking() {
        let items = [
            Item(id: "u", threadId: "t", kind: .user, text: "Do the work", state: .complete),
            Item(id: "r", threadId: "t", kind: .reasoning, text: "Details", state: .complete),
            Item(id: "a", threadId: "t", kind: .assistant, text: "Routine progress", state: .complete),
        ]
        #expect(TranscriptEntry.blocks(items).count == 3)
    }
}
