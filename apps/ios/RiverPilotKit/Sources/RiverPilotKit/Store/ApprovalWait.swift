/// Why a pending approval's Allow waits: its text shows only in part, so
/// allowing it would allow more than the card shows. Deny never waits.
public enum ApprovalWait: Equatable, Sendable {
    /// The thread's transcript, which holds the whole text, is still loading.
    case loading
    /// Loading the thread's transcript failed.
    case failed
    /// The transcript loaded and still holds only the start of the text.
    case partial

    /// Nil when `item` shows in full.
    public static func of(_ item: Item, transcript: TranscriptState) -> ApprovalWait? {
        guard item.textBytes != nil else { return nil }
        if transcript.error != nil { return .failed }
        return transcript.loaded ? .partial : .loading
    }

    /// Allow is offered only for a request shown in full, and only while an
    /// answer can be sent.
    public static func allows(_ item: Item, canSubmit: Bool, transcript: TranscriptState) -> Bool {
        canSubmit && of(item, transcript: transcript) == nil
    }
}
