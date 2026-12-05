import Foundation

/// What happens next to a pull request: the desktop's groups. Only Ready
/// asks anything of the user.
public enum PullRequestStage: Int, CaseIterable, Comparable, Sendable {
    /// Checks passed and nothing waits on review.
    case ready
    /// Checks failed, changes were requested, or the merge queue removed it.
    case blocked
    /// A draft, checks or review still running, queued, or set to merge itself.
    case inFlight

    public static func < (lhs: Self, rhs: Self) -> Bool { lhs.rawValue < rhs.rawValue }
}

/// One fact about a pull request, drawn as a pill.
public struct PullRequestBadge: Hashable, Sendable {
    public enum Tone: Sendable { case good, bad, running, plain }

    public let tone: Tone
    public let text: String
}

extension DashboardPR {
    /// The checks' result: the host's word (`Pr::checks_word`), or the one
    /// its PR index fixtures and the fake host use for the same result.
    private var checksResult: String? {
        switch checks {
        case "passing": "passed"
        case "failing": "failed"
        default: checks
        }
    }

    /// From the checks' result, GitHub's review decision and the merge-queue state.
    public var stage: PullRequestStage {
        if mergeQueue == "queued" || autoMerge { return .inFlight }
        if checksResult == "failed" || checksResult == "cancelled" || reviewDecision == "CHANGES_REQUESTED" || mergeQueue == "ejected" {
            return .blocked
        }
        if isDraft == true || checksResult == "pending" || reviewDecision == "REVIEW_REQUIRED" { return .inFlight }
        return .ready
    }

    public var badges: [PullRequestBadge] {
        var badges: [PullRequestBadge] = []
        if isDraft == true { badges.append(PullRequestBadge(tone: .plain, text: "Draft")) }
        switch checksResult {
        case "passed": badges.append(PullRequestBadge(tone: .good, text: "Checks passed"))
        case "failed": badges.append(PullRequestBadge(tone: .bad, text: "Checks failed"))
        case "cancelled": badges.append(PullRequestBadge(tone: .bad, text: "Checks cancelled"))
        case "pending": badges.append(PullRequestBadge(tone: .running, text: "Checks running"))
        default: break
        }
        switch reviewDecision {
        case "APPROVED": badges.append(PullRequestBadge(tone: .good, text: "Approved"))
        case "CHANGES_REQUESTED": badges.append(PullRequestBadge(tone: .bad, text: "Changes requested"))
        case "REVIEW_REQUIRED": badges.append(PullRequestBadge(tone: .plain, text: "Review required"))
        default: break
        }
        switch mergeQueue {
        case "queued": badges.append(PullRequestBadge(tone: .plain, text: "In merge queue"))
        case "ejected": badges.append(PullRequestBadge(tone: .bad, text: "Removed from merge queue"))
        default: break
        }
        if autoMerge { badges.append(PullRequestBadge(tone: .plain, text: "Auto-merge on")) }
        return badges
    }
}
