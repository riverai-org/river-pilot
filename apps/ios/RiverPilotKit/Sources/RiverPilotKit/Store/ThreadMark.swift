import Foundation

/// The desktop's threadShape.ts. Needs you counts requests separately: a
/// question or approval can arrive without stopping a turn.
public struct ThreadMark: Hashable, Sendable {
    public enum Shape: Sendable { case arc, diamond, dashedRing, dot, ring, square }
    public enum Tone: Sendable { case text, unread, needsYou, error, muted, subtle }
    public enum State: Sendable {
        case running, waiting, delegating, unread, idle, stopped, failed, disconnected, cached
        case armed, cooldown, paused, silent, sleeping, openTask, blocked, ready, review, draft, workLeft
    }

    public let state: State
    private let unread: Bool

    public var shape: Shape {
        switch state {
        case .running: .arc
        case .waiting: .diamond
        case .unread: .dot
        case .idle, .draft, .cached: .ring
        case .failed, .disconnected, .stopped, .paused: .square
        case .delegating, .armed, .cooldown, .silent, .sleeping, .openTask, .blocked, .ready, .review, .workLeft: .dashedRing
        }
    }

    public var tone: Tone {
        switch state {
        case .running: .text
        case .waiting, .silent, .openTask, .blocked: .needsYou
        case .unread: .unread
        case .failed, .disconnected: .error
        case .idle, .draft, .paused, .stopped, .cached: .subtle
        case .delegating, .armed, .cooldown, .sleeping, .ready, .review, .workLeft: .muted
        }
    }

    public var unreadBadge: Bool { unread && shape != .dot && shape != .arc }
    public var unreadCentre: Bool { unread && shape == .arc }

    public init(status: ThreadStatus, unread: Bool) {
        self.unread = unread
        state = switch status {
        case .running: .running
        case .waiting: .waiting
        case .delegating: .delegating
        case .idle: unread ? .unread : .idle
        case .failed: .failed
        case .disconnected: .disconnected
        case .killed: .stopped
        }
    }

    public init(_ thread: RiverPilotThread, alerts: Int = 0, children: ChildWork? = nil, silent: Bool = false, live: Bool = true) {
        unread = thread.unread
        let flag = thread.indicator
        let asleep = flag?.sleepUntil != nil && flag?.pending != true
        let idle = thread.status == .idle
        let parent = idle || thread.status == .delegating
        if asleep && thread.isPersistent && flag?.tick == true {
            state = thread.status == .failed && flag?.cooldown == true ? .cooldown : .armed
        } else if idle && thread.isPersistent && flag?.queuePaused == true && flag?.sleepUntil == nil {
            state = .paused
        } else if thread.status == .running && silent {
            state = .silent
        } else if asleep {
            state = .sleeping
        } else if idle && alerts > 0 {
            state = .waiting
        } else if idle && flag?.openTask == true && flag?.waitingFor == nil {
            state = .openTask
        } else if parent && children == .blocked {
            state = .blocked
        } else if parent && children == .ready {
            state = .ready
        } else if !live && (thread.status.isBusy || (idle && children == .working)) {
            // A cached turn is not proof that the computer is still working.
            state = .cached
        } else if idle && children == .working {
            state = .delegating
        } else if idle && thread.delegation == "result_ready" && flag?.acknowledged == false {
            state = .review
        } else if idle && flag?.waitingFor != nil {
            state = .workLeft
        } else if idle && !unread && thread.parent == nil && thread.role?.author == nil && flag?.hasDraft == true {
            state = .draft
        } else {
            state = ThreadMark(status: thread.status, unread: unread).state
        }
    }
}

public enum ChildWork: Int, Sendable { case ready, working, blocked }

extension RiverPilotThread {
    public var isPersistent: Bool { persistent != nil || indicator?.persistent == true }

    fileprivate var workForParent: ChildWork? {
        if delegation == "finished" || placement == .retired { return nil }
        // A top-level reviewer has nothing to accept; a child reviewer is counted as any child.
        let reviewer = role?.kind == "reviewer" && parent == nil
        if !reviewer && indicator?.conversation == true { return nil }
        if status.isBusy { return .working }
        if status != .idle { return .blocked }
        if reviewer { return nil }
        // Older hosts don't distinguish team conversations or accepted results.
        if delegation == nil && indicator?.conversation == nil { return nil }
        if delegation == "result_ready" { return indicator?.acknowledged.map { $0 ? .working : .ready } }
        return delegation == "working" ? .working : .ready
    }
}

extension Array where Element == ThreadRow {
    /// Parents come first in each family. Walk backwards once to include
    /// descendants even when an intermediate child has already finished.
    func withChildWork() -> Self {
        guard count > 1 else { return self }
        var family = self
        var work: [ThreadKey: ChildWork] = [:]
        for i in indices.reversed() {
            let row = self[i]
            family[i].childWork = work[row.key]
            if let parent = row.resolvedParentKey ?? nil {
                let own = row.thread.workForParent
                work[parent] = [work[parent], work[row.key], own == .working && !row.live ? nil : own]
                    .compactMap { $0 }.max { $0.rawValue < $1.rawValue }
            }
        }
        return family
    }
}

extension ThreadRow {
    public var mark: ThreadMark { ThreadMark(thread, alerts: alerts, children: childWork) }
}

extension FleetThread {
    public var mark: ThreadMark { ThreadMark(thread, alerts: alerts, children: childWork) }
}
