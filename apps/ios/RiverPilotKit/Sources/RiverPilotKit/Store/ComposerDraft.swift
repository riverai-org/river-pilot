import Foundation

/// The thread composer's draft text and the editing session generation that owns it.
///
/// Clearing advances `generation` so the SwiftUI `TextField` replaces its backing
/// UIKit text view (`.id(draft.generation)`) and any late `textViewDidChange`
/// callback emitted while the old field tears down — such as an autocorrect
/// commit, marked-text flush, inline prediction (`FB13727682`), or active
/// dictation buffer — is ignored instead of restoring the sent message.
public struct ComposerDraft: Equatable, Hashable, Sendable {
    public var text: String
    /// Monotonic token identifying the active `TextField` editing session.
    /// Increments only on programmatic clear or restore, never during typing.
    public private(set) var generation: Int

    public init(text: String = "", generation: Int = 0) {
        self.text = text
        self.generation = generation
    }

    public var trimmedText: String {
        text.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    public var isEmpty: Bool {
        text.isEmpty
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

    /// Clears the draft and advances `generation` to reset the backing text view.
    public mutating func clear() {
        text = ""
        generation &+= 1
    }

    /// Clears the draft only when its trimmed text still equals `submitted`,
    /// preserving anything typed while an asynchronous question answer was in
    /// flight. Returns `true` when cleared.
    @discardableResult
    public mutating func clearIfUnchanged(matchingTrimmed submitted: String) -> Bool {
        guard trimmedText == submitted else { return false }
        clear()
        return true
    }

    /// Restores failed message text into a fresh editing session.
    public mutating func restore(_ restored: String) {
        text = restored
        generation &+= 1
    }
}
