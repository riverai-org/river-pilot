import Testing

@testable import RiverPilotKit

struct ApprovalWaitTests {
    private let whole = Item(
        id: "ap", threadId: Fixtures.ship, kind: .approval, text: "bash\n{\n  \"command\": \"rm -rf build\"\n}", state: .pending)
    private var cut: Item {
        var item = whole
        item.text = "bash\n{\n  \"comm…"
        item.textBytes = 2048
        return item
    }

    @Test func aRequestShownInFullCanBeAllowedWhileAnAnswerCanBeSent() {
        #expect(ApprovalWait.of(whole, transcript: TranscriptState()) == nil)
        #expect(ApprovalWait.allows(whole, canSubmit: true, transcript: TranscriptState()))
        #expect(!ApprovalWait.allows(whole, canSubmit: false, transcript: TranscriptState()))
    }

    @Test func aCutRequestCannotBeAllowedWhateverItsTranscriptHolds() {
        var loading = TranscriptState()
        loading.loading = true
        var failed = TranscriptState()
        failed.error = "The computer is offline."
        var loaded = TranscriptState()
        loaded.loaded = true
        #expect(ApprovalWait.of(cut, transcript: TranscriptState()) == .loading)
        #expect(ApprovalWait.of(cut, transcript: loading) == .loading)
        #expect(ApprovalWait.of(cut, transcript: failed) == .failed)
        #expect(ApprovalWait.of(cut, transcript: loaded) == .partial)
        for transcript in [TranscriptState(), loading, failed, loaded] {
            #expect(!ApprovalWait.allows(cut, canSubmit: true, transcript: transcript))
        }
    }
}
