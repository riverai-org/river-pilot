import RiverPilotKit
import Foundation
import Testing

@testable import RiverPilot

@MainActor
struct ActionFeedbackTests {
    @Test(arguments: ["Stop", "Allow", "Deny"])
    func definiteRefusalUsesAnExplicitRetryLabel(title: String) {
        let feedback = ActionFeedback.refused
        #expect(feedback.canSubmit)
        #expect(feedback.title(title, pending: "Pending…") == "Try again")
        #expect(!feedback.help.isEmpty)
    }

    @Test(arguments: ["Stop", "Allow", "Deny"])
    func unsentActionsKeepTheirOriginalLabelAndAllowAFreshSubmission(title: String) {
        let feedback = ActionFeedback(error: RelayError.notConnected(call: "act", host: "host"))
        #expect(feedback == .unsent)
        #expect(feedback.canSubmit)
        #expect(feedback.title(title, pending: "Pending…") == title)
        #expect(!feedback.help.isEmpty)
    }

    @Test(arguments: [
        RelayError.hostError(call: "act", host: "host", message: "Unattributed reply"),
        RelayError.connectionLost(call: "act", host: "host"),
        RelayError.closed,
    ])
    func unknownOutcomesKeepTheControlPending(error: RelayError) {
        let feedback = ActionFeedback(error: error)
        #expect(feedback == .unknown)
        #expect(!feedback.canSubmit)
        #expect(!feedback.help.isEmpty)
        #expect(feedback.title("Allow", pending: "Sending…") == "Sending…")
    }

    @Test(arguments: [false, true])
    func unknownSubmissionSettlesFromTheNextSnapshot(effectConfirmed: Bool) throws {
        var submission = ActionSubmission()
        let started = submission.begin()
        let request = try #require(started)
        let needsRefresh = submission.fail(request, error: RelayError.connectionLost(call: "act", host: "host"))
        #expect(needsRefresh)
        #expect(!submission.feedback.canSubmit)
        submission.reconcile(effectConfirmed: effectConfirmed)
        #expect(submission.feedback == (effectConfirmed ? .ready : .unconfirmed))
        #expect(submission.feedback.canSubmit)
        #expect(submission.feedback.title("Stop", pending: "Stopping…") == "Stop")
        #expect(submission.feedback.help.isEmpty == effectConfirmed)
    }

    @Test func aSnapshotCannotUnlockAnActionStillAwaitingItsReply() throws {
        var submission = ActionSubmission()
        let started = submission.begin()
        try #require(started != nil)
        submission.reconcile(effectConfirmed: false)
        #expect(submission.feedback == .pending)
        #expect(!submission.feedback.canSubmit)
    }

    @Test(arguments: [
        RelayError.hostError(call: "act", host: "host", message: "Delayed reply"),
        RelayError.notConnected(call: "act", host: "host"),
    ])
    func delayedFailureCannotUnlockANewerPendingSubmission(error: RelayError) throws {
        var submission = ActionSubmission()
        let startedFirst = submission.begin()
        let first = try #require(startedFirst)
        submission.reconcile(effectConfirmed: true)
        let startedSecond = submission.begin()
        let second = try #require(startedSecond)
        #expect(first != second)
        let staleNeedsRefresh = submission.fail(first, error: error)
        #expect(!staleNeedsRefresh)
        #expect(submission.feedback == .pending)
        let currentNeedsRefresh = submission.fail(second, error: RelayError.connectionLost(call: "act", host: "host"))
        #expect(currentNeedsRefresh)
        #expect(submission.feedback == .unknown)
        #expect(!submission.feedback.canSubmit)
        let duplicate = submission.begin()
        #expect(duplicate == nil)
    }

    @Test func confirmedEffectInvalidatesTheOutstandingResponse() throws {
        var submission = ActionSubmission()
        let started = submission.begin()
        let request = try #require(started)
        submission.reconcile(effectConfirmed: true)
        let needsRefresh = submission.fail(request, error: RelayError.hostError(call: "act", host: "host", message: "Delayed reply"))
        #expect(!needsRefresh)
        #expect(submission.feedback == .ready)
        #expect(submission.feedback.canSubmit)
    }
}
