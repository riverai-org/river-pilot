import Foundation
import Observation

/// Lives with the thread, not the view that started an upload.
@MainActor @Observable
public final class ComposerSession {
    public var draft = ComposerDraft() {
        didSet {
            // The list observes presence, not every keystroke.
            if oldValue.isEmpty != draft.isEmpty { hasDraft = !draft.isEmpty }
            if oldValue.attachmentGeneration != draft.attachmentGeneration { uploadError = nil }
        }
    }
    private var hasDraft = false
    public private(set) var isUploading = false
    public var uploadError: String?
    public private(set) var answers: [String: [String: Answer]] = [:]
    private var hasAnswers = false
    /// Per-request written-answer drafts for single-question docked requests,
    /// kept isolated from the normal message `draft` and from other pending
    /// requests so stepping or collapsing never transfers text across targets.
    public private(set) var questionDrafts: [String: ComposerDraft] = [:]
    private var hasQuestionDrafts = false
    /// Resolved/pruned request IDs whose editing sessions are retired so stale
    /// UIKit or dictation writebacks cannot recreate a hidden draft.
    private var retiredQuestionDrafts: Set<String> = []
    /// Active question index within a multi-question batch, keyed by item ID.
    public private(set) var questionSteps: [String: Int] = [:]
    /// Per-request submission state for pending questions and approvals.
    public private(set) var submissions: [String: RequestSubmission] = [:]
    /// Whether the thread's docked decision/approval panel is collapsed into
    /// its one-line pill. Kept per thread across navigation; UI state only,
    /// not unsent user work.
    public var isDockedCollapsed = false
    /// Which pending request is focused in the docked panel when several wait
    /// at once; `nil` shows the oldest pending request.
    public var selectedDockedRequestID: String?
    public var hasUnsentWork: Bool { hasDraft || hasQuestionDrafts || isUploading || hasAnswers }

    public var recoveryText: String {
        var parts = [draft.text] + draft.attachments.map(\.path)
        for qDraft in questionDrafts.values where !qDraft.text.isEmpty {
            parts.append(qDraft.text)
        }
        for batch in answers.values {
            for answer in batch.values { parts += answer.selected + [answer.text] }
        }
        return parts.filter { !$0.isEmpty }.joined(separator: "\n")
    }

    public func questionDraft(for request: String) -> ComposerDraft {
        if retiredQuestionDrafts.contains(request) {
            return ComposerDraft(generation: -1)
        }
        return questionDrafts[request] ?? ComposerDraft()
    }

    public func setQuestionDraft(_ next: ComposerDraft, for request: String) {
        guard !retiredQuestionDrafts.contains(request) else { return }
        if next.isEmpty && next.generation == 0 {
            questionDrafts.removeValue(forKey: request)
        } else {
            questionDrafts[request] = next
        }
        let pending = questionDrafts.values.contains { !$0.isEmpty }
        if hasQuestionDrafts != pending { hasQuestionDrafts = pending }
    }

    @discardableResult
    public func clearQuestionDraftIfUnchanged(
        for request: String,
        session: Int,
        matchingTrimmed submitted: String
    ) -> Bool {
        guard !retiredQuestionDrafts.contains(request),
              var current = questionDrafts[request],
              current.generation == session,
              current.clearIfUnchanged(matchingTrimmed: submitted)
        else { return false }
        setQuestionDraft(current, for: request)
        return true
    }

    public func questionStep(for request: String) -> Int {
        questionSteps[request] ?? 0
    }

    public func setQuestionStep(_ step: Int, for request: String) {
        if step <= 0 {
            questionSteps.removeValue(forKey: request)
        } else {
            questionSteps[request] = step
        }
    }

    public func submission(for request: String) -> RequestSubmission {
        submissions[request] ?? RequestSubmission()
    }

    public func beginSubmission(for request: String, allow: Bool? = nil, submittedText: String? = nil) -> UUID? {
        var current = submissions[request] ?? RequestSubmission()
        guard let token = current.begin(allow: allow, submittedText: submittedText) else { return nil }
        submissions[request] = current
        return token
    }

    @discardableResult
    public func failApprovalSubmission(for request: String, token: UUID, error: any Error) -> Bool {
        var current = submissions[request] ?? RequestSubmission()
        let unknown = current.failApproval(token, error: error)
        submissions[request] = current
        return unknown
    }

    public func failQuestionSubmission(for request: String, token: UUID) {
        var current = submissions[request] ?? RequestSubmission()
        current.failQuestion(token)
        submissions[request] = current
    }

    public func reconcileSubmission(for request: String, effectConfirmed: Bool) {
        guard var current = submissions[request] else { return }
        current.reconcile(effectConfirmed: effectConfirmed)
        if current.phase == .ready && current.allow == nil && current.submittedText == nil {
            submissions.removeValue(forKey: request)
        } else {
            submissions[request] = current
        }
    }

    public func resetDockedPanel() {
        isDockedCollapsed = false
        selectedDockedRequestID = nil
    }

    public func prunePendingRequests(keeping pendingIDs: Set<String>, reconcileUnknown: Bool = false) {
        retiredQuestionDrafts.subtract(pendingIDs)
        for id in Array(answers.keys) where !pendingIDs.contains(id) {
            retiredQuestionDrafts.insert(id)
            setAnswers([:], for: id)
        }
        // Preserve any newer or unsubmitted written text before removing a resolved request's draft.
        let prunedDraftIDs = questionDrafts.keys.filter { !pendingIDs.contains($0) }.sorted()
        for id in prunedDraftIDs {
            retiredQuestionDrafts.insert(id)
            guard let qDraft = questionDrafts.removeValue(forKey: id) else { continue }
            let trimmed = qDraft.trimmedText
            let submitted = submissions[id]?.submittedText
            if !trimmed.isEmpty, trimmed != submitted {
                let merged = draft.trimmedText.isEmpty ? qDraft.text : "\(draft.text)\n\n\(qDraft.text)"
                draft.replaceText(merged)
            }
        }
        let pendingDrafts = questionDrafts.values.contains { !$0.isEmpty }
        if hasQuestionDrafts != pendingDrafts { hasQuestionDrafts = pendingDrafts }
        for id in Array(questionSteps.keys) where !pendingIDs.contains(id) {
            questionSteps.removeValue(forKey: id)
        }
        for id in Array(submissions.keys) {
            if !pendingIDs.contains(id) {
                retiredQuestionDrafts.insert(id)
                reconcileSubmission(for: id, effectConfirmed: true)
            } else if reconcileUnknown {
                reconcileSubmission(for: id, effectConfirmed: false)
            }
        }
        if pendingIDs.isEmpty {
            resetDockedPanel()
        } else if let selected = selectedDockedRequestID, !pendingIDs.contains(selected) {
            selectedDockedRequestID = nil
        }
    }

    public func setAnswers(_ batch: [String: Answer], for request: String) {
        let filled = batch.filter { !$0.value.selected.isEmpty || !$0.value.text.isEmpty || $0.value.skipped == true }
        answers[request] = filled.isEmpty ? nil : filled
        let pending = !answers.isEmpty
        if hasAnswers != pending { hasAnswers = pending }
    }

    public func beginUpload() -> (@MainActor (Attachment) -> Void)? {
        guard !isUploading else { return nil }
        let generation = draft.attachmentGeneration
        isUploading = true
        uploadError = nil
        return { [self] attachment in
            guard draft.attachmentGeneration == generation, !draft.attachments.contains(attachment) else { return }
            draft.attachments.append(attachment)
        }
    }

    public func endUpload() { isUploading = false }

    /// Clears host-specific attachments, resets upload state, and advances `attachmentGeneration`
    /// to drop any in-flight upload completion while preserving `draft.text`.
    public func clearAttachmentsPreservingText() {
        draft.clearAttachments()
        isUploading = false
        uploadError = nil
    }
}

/// The thread composer's draft text and the editing session generation that owns it.
///
/// Clearing advances `generation` so the SwiftUI `TextField` replaces its backing
/// UIKit text view (`.id(draft.generation)`) and any late `textViewDidChange`
/// callback emitted while the old field tears down — such as an autocorrect
/// commit, marked-text flush, inline prediction (`FB13727682`), or active
/// dictation buffer — is ignored instead of restoring the sent message.
public struct ComposerDraft: Equatable, Hashable, Sendable {
    public var text: String
    public var attachments: [Attachment]
    /// Monotonic token identifying the active `TextField` editing session.
    /// Increments only on programmatic clear or restore, never during typing.
    public private(set) var generation: Int
    /// Answering a question clears the text but keeps both pending and saved attachments.
    fileprivate private(set) var attachmentGeneration = 0

    public init(text: String = "", attachments: [Attachment] = [], generation: Int = 0) {
        self.text = text
        self.attachments = attachments
        self.generation = generation
    }

    public var trimmedText: String {
        text.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    public var isEmpty: Bool {
        text.isEmpty && attachments.isEmpty
    }

    public var hasSendableContent: Bool {
        !trimmedText.isEmpty || !attachments.isEmpty
    }

    /// The text visible to a `TextField` bound to `session`. A dismantled
    /// session reads empty even if new text has been entered in its successor.
    public func text(for session: Int) -> String {
        session == generation ? text : ""
    }

    /// Applies an edit from a `TextField` bound to `session`.
    /// Returns `false` and ignores the write when `session` is stale.
    @discardableResult
    public mutating func update(_ next: String, from session: Int) -> Bool {
        guard session == generation else { return false }
        text = next
        return true
    }

    /// Consumes and clears the trimmed draft for sending, advancing `generation`
    /// so the previous `TextField` instance cannot write stale text back during
    /// teardown. Returns `nil` when the draft is blank.
    public mutating func takeForSend() -> String? {
        let prompt = trimmedText
        guard !prompt.isEmpty else { return nil }
        clear()
        return prompt
    }

    /// Consumes both text and attached files for sending, permitting attachment-only messages.
    public mutating func takeSubmission() -> (prompt: String, attachments: [Attachment])? {
        let prompt = trimmedText
        let attached = attachments
        guard !prompt.isEmpty || !attached.isEmpty else { return nil }
        clear()
        return (prompt, attached)
    }

    /// Clears the draft and advances `generation` to reset the backing text view.
    public mutating func clear() {
        text = ""
        attachments = []
        attachmentGeneration &+= 1
        generation &+= 1
    }

    /// Clears host-specific `attachments` and advances `attachmentGeneration`
    /// without clearing `text` or advancing the text-view `generation`.
    public mutating func clearAttachments() {
        attachments = []
        attachmentGeneration &+= 1
    }

    /// Clears the draft text only when its trimmed text still equals `submitted`,
    /// preserving unsent `attachments` and anything typed while an asynchronous
    /// question answer was in flight. Returns `true` when cleared.
    @discardableResult
    public mutating func clearIfUnchanged(matchingTrimmed submitted: String) -> Bool {
        guard trimmedText == submitted else { return false }
        text = ""
        generation &+= 1
        return true
    }

    /// Replaces the draft text and advances the text-editing `generation`
    /// without disturbing existing attachments or in-flight uploads.
    public mutating func replaceText(_ restored: String) {
        text = restored
        generation &+= 1
    }

    /// Restores failed message text and attachments into a fresh editing session.
    public mutating func restore(_ restored: String, attachments: [Attachment] = []) {
        text = restored
        self.attachments = attachments
        attachmentGeneration &+= 1
        generation &+= 1
    }
}
