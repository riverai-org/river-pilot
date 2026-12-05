import Foundation

/// The mark a thread's state is drawn as, the same six shapes as the desktop
/// sidebar (`threadShape.ts`). No two states share a shape, so a state reads
/// without colour.
public struct ThreadMark: Hashable, Sendable {
    public enum Shape: Sendable {
        /// Working.
        case arc
        /// Needs you.
        case diamond
        /// Waiting on other threads.
        case dashedRing
        /// Idle and unread.
        case dot
        /// Idle.
        case ring
        /// Stopped or failed.
        case square
    }

    /// The colour that goes with a shape, by the name of its theme colour.
    public enum Tone: Sendable {
        case text, unread, needsYou, error, muted, subtle
    }

    public var shape: Shape
    public var tone: Tone
    /// Unread shows as a corner dot when the shape is not itself the unread
    /// dot. A working arc carries it at its centre instead.
    public var unreadBadge: Bool
    public var unreadCentre: Bool

    /// `needsYou` is true for a thread that waits on the user: its status is
    /// waiting, or one of its questions or approvals is pending.
    public init(status: ThreadStatus, unread: Bool, needsYou: Bool = false, compacting: Bool = false) {
        let drawn: (Shape, Tone) =
            switch status {
            case _ where needsYou, .waiting: (.diamond, .needsYou)
            case _ where compacting, .running: (.arc, .text)
            case .delegating: (.dashedRing, .muted)
            case .idle: unread ? (.dot, .unread) : (.ring, .subtle)
            case .killed: (.square, .subtle)
            case .failed, .disconnected: (.square, .error)
            }
        (shape, tone) = drawn
        unreadBadge = unread && shape != .dot && shape != .arc
        unreadCentre = unread && shape == .arc
    }
}

extension ThreadRow {
    public var mark: ThreadMark {
        ThreadMark(status: thread.status, unread: thread.unread, needsYou: attention == .waiting, compacting: thread.compacting == true)
    }
}

extension FleetThread {
    public var mark: ThreadMark {
        ThreadMark(status: thread.status, unread: thread.unread, needsYou: state == .needsYou, compacting: thread.compacting == true)
    }
}
