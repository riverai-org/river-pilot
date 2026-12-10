import RiverPilotKit
import SwiftUI
import Testing

@testable import RiverPilot

@MainActor
struct ThreadComposerTests {
    @MainActor
    private final class DraftBox {
        var draft = ComposerDraft()
    }

    @Test func sessionScopedBindingDropsLateWritesAfterSendAndClear() {
        let box = DraftBox()
        let binding = Binding(get: { box.draft }, set: { box.draft = $0 })

        let firstSession = box.draft.generation
        let firstField = binding.text(for: firstSession)
        firstField.wrappedValue = "mid-turn steer"
        #expect(box.draft.text == "mid-turn steer")
        #expect(firstField.wrappedValue == "mid-turn steer")

        let sent = box.draft.takeForSend()
        #expect(sent == "mid-turn steer")
        #expect(box.draft.isEmpty)
        #expect(firstField.wrappedValue.isEmpty, "dismantled field binding reads empty immediately")

        // Stale UIKit teardown writebacks through the old Binding<String> must not restore text.
        firstField.wrappedValue = "mid-turn steer"
        #expect(box.draft.isEmpty)

        let secondSession = box.draft.generation
        let secondField = binding.text(for: secondSession)
        secondField.wrappedValue = "second message"
        #expect(box.draft.text == "second message")

        // Even an async write from the first session cannot clobber the second session.
        firstField.wrappedValue = "stale dictation"
        #expect(box.draft.text == "second message")
        #expect(firstField.wrappedValue.isEmpty)
    }

    @Test func sessionScopedBindingProtectsSharedQuestionSheetAfterAnswerClears() {
        let box = DraftBox()
        let binding = Binding(get: { box.draft }, set: { box.draft = $0 })

        let session = box.draft.generation
        let sharedWritten = binding.text(for: session)
        sharedWritten.wrappedValue = "keep behind flag"
        #expect(box.draft.text == "keep behind flag")

        let cleared = box.draft.clearIfUnchanged(matchingTrimmed: "keep behind flag")
        #expect(cleared)
        #expect(box.draft.isEmpty)

        // Late writeback from QuestionCard / LongQuestionSheet teardown must be ignored.
        sharedWritten.wrappedValue = "keep behind flag"
        #expect(box.draft.isEmpty)
        #expect(sharedWritten.wrappedValue.isEmpty)
    }
}
