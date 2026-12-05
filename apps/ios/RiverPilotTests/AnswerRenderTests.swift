import RiverPilotKit
import Foundation
import SwiftUI
import Testing

@testable import RiverPilot

@MainActor
struct AnswerRenderTests {
    private static func question(_ id: String) -> JSONValue {
        [
            "id": .string(id),
            "question": "The build cache is at 91% of 2 TB. The largest entries are three nightly snapshots of about 180 GB each and a folder of old benchmark traces. Which of these may go? (Pick any.)",
            "options": ["The three nightly snapshots (~540 GB)", "Benchmark traces older than a month (~60 GB)", "Keep everything"],
            "multiple": true,
            "answer": ["selected": ["Keep everything"], "text": "Those snapshots belong to the release team, ask them first.", "skipped": false],
        ]
    }

    /// An answer item as the host sends it: its `message`, and the prompt the model reads as its text.
    private static func answer(to id: String) throws -> Item {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        let questions = String(decoding: try encoder.encode([question(id)]), as: UTF8.self)
        let text = "User, via Needs you\n\nAnswers to your questions (ID \(id)):\n\n\(questions)\n\nUse this answer to continue the work that asked this question."
        let item: JSONValue = [
            "id": .string("answer-\(id)"), "seq": 3, "threadId": "t", "kind": "user", "state": "complete",
            "text": .string(text), "answerTo": .string(id),
            "message": ["type": "answer", "question": .string(id), "via": "needs_you", "questions": [question(id)]],
        ]
        return try item.decode()
    }

    private static func card(_ id: String) throws -> Item {
        let item: JSONValue = [
            "id": .string(id), "seq": 2, "threadId": "t", "kind": "question", "state": "resolved",
            "text": question(id)["question"]!,
            "request": ["id": .string(id), "question": true, "blocking": false, "questions": [question(id)]],
        ]
        return try item.decode()
    }

    private func conversation(_ items: [Item]) -> some View {
        let store = AppModel(
            keys: InMemoryDeviceKeyStore(), pairings: InMemoryDirectPairingStore(), transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore()).store
        return VStack(alignment: .leading, spacing: 12) {
            ForEach(TranscriptEntry.blocks(items)) { entry in
                if case .item(let item) = entry {
                    MessageView(item: item, hostId: "h", store: store, fromTitle: nil, onOpenThread: { _ in })
                }
            }
        }
    }

    @Test func rendersAnAnswerBesideItsQuestion() throws {
        let items = [
            Item(id: "a", seq: 1, threadId: "t", kind: .assistant, text: "I put the cleanup choices on Needs you.", state: .complete),
            try Self.card("q1"),
            try Self.answer(to: "q1"),
        ]
        try RenderPreview.write("answer-with-question") { conversation(items) }
    }

    @Test func rendersAnAnswerWhoseQuestionIsNotLoaded() throws {
        let items = [try Self.answer(to: "q2")]
        try RenderPreview.write("answer-alone") { conversation(items) }
    }

    @Test func rendersAnAnswerWithItsWholeQuestion() throws {
        let answers = try #require(try Self.answer(to: "q3").answers)
        try RenderPreview.write("answer-expanded") { AnswerBubble(answers: answers, expanded: true) }
    }
}
