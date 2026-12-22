import Foundation

public struct MobileDashboard: Codable, Hashable, Sendable {
    public var prs: [DashboardPR]
    public var history: [HistoryEntry]
    /// The asked-about PRs this host saw leave the open state.
    public var settled: [SettledPR]?
    public var totalPRs: Int
    public var moreHistory: Bool
    public var truncated: Bool

    @MainActor
    func visible(in store: ThreadStore, sourceHost: String) -> MobileDashboard {
        if prs.isEmpty && history.isEmpty { return self }
        func removed(_ id: String, _ host: String?) -> Bool {
            store.isDeleted(id) || !store.hostContainsAnyThread(hostId: host ?? sourceHost, threadId: id)
        }
        var visible = self
        visible.prs.removeAll { removed($0.threadId, $0.threadHost) }
        visible.history.removeAll { removed($0.threadId, $0.threadHost) }
        visible.totalPRs -= prs.count - visible.prs.count
        return visible
    }
}

public struct DashboardPR: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var url: String
    public var number: Int?
    public var threadId: String
    public var threadHost: String?
    public var threadTitle: String
    public var title: String
    public var state: String
    public var isDraft: Bool?
    public var checks: String?
    public var reviewDecision: String?
    public var mergeQueue: String?
    public var autoMerge: Bool
    public var lastCheckedAt: String?
    /// A dashboard refresh can return an older GitHub observation. Match the daemon's approval lifetime.
    public var approvalExpiry: Date? {
        guard let lastCheckedAt else { return nil }
        return ISODate.parse(lastCheckedAt)?.addingTimeInterval(600) ?? .distantPast
    }
    /// Each check by name, where the host lists them.
    public var checkDetails: [PullRequestCheck]? = nil
    public var checkUnavailable: Bool?
    public var mergeable: String?

    var statusProblem: String? {
        if checkUnavailable == true { return "Status unavailable" }
        if mergeable == "CONFLICTING" { return "Conflicts" }
        return nil
    }

    public var statusLabel: String {
        if let statusProblem { return statusProblem }
        if mergeQueue == "queued" { return "Queued to merge" }
        if autoMerge { return "Auto-merge on" }
        if isDraft == true { return "Draft" }
        return checks ?? "Open"
    }
}

/// A PR one host saw merged or closed when it last checked: any copy of
/// `url` checked before `lastCheckedAt`, on any host, is stale.
public struct SettledPR: Codable, Hashable, Sendable {
    public var url: String
    public var lastCheckedAt: String?

    public init(url: String, lastCheckedAt: String?) {
        self.url = url
        self.lastCheckedAt = lastCheckedAt
    }

    public init(from decoder: Decoder) throws {
        var row = try decoder.unkeyedContainer()
        url = try row.decode(String.self)
        lastCheckedAt = try row.decodeIfPresent(String.self)
    }

    public func encode(to encoder: Encoder) throws {
        var row = encoder.unkeyedContainer()
        try row.encode(url)
        try row.encode(lastCheckedAt)
    }

    func settles(_ pr: DashboardPR) -> Bool {
        url == pr.url && (lastCheckedAt ?? "") > (pr.lastCheckedAt ?? "")
    }
}

public struct HostedPR: Identifiable, Sendable, Equatable {
    public let hostId: String
    public let pr: DashboardPR
    let sourceGeneration: Int?
    let ownerGeneration: Int?

    init(hostId: String, pr: DashboardPR, sourceGeneration: Int? = nil, ownerGeneration: Int? = nil) {
        self.hostId = hostId
        self.pr = pr
        self.sourceGeneration = sourceGeneration
        self.ownerGeneration = ownerGeneration
    }

    public var id: String { pr.url }
    public var threadKey: ThreadKey { ThreadKey(host: pr.threadHost ?? hostId, thread: pr.threadId) }
}

public struct HistoryEntry: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var threadId: String
    public var threadHost: String?
    public var threadTitle: String
    public var at: String
    public var kind: String
    public var text: String

    public var date: Date? {
        (try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(at))
            ?? (try? Date.ISO8601FormatStyle().parse(at))
    }
}

/// One check of a pull request, as the host's `checkDetails` lists it.
public struct PullRequestCheck: Codable, Hashable, Sendable {
    public enum Result: Sendable { case passed, failed, pending, skipped }

    public var name: String
    /// The host's word: `passed`, `failed`, `pending` or `skipped`.
    public var state: String
    public var link: String?
    public var required: Bool

    public init(name: String, state: String, link: String? = nil, required: Bool = false) {
        self.name = name
        self.state = state
        self.link = link
        self.required = required
    }

    private enum CodingKeys: String, CodingKey { case name, state, link, required }

    /// A check with a field missing or of another type still reads: one odd
    /// row never costs the whole dashboard.
    public init(from decoder: Decoder) throws {
        let row = try? decoder.container(keyedBy: CodingKeys.self)
        name = (try? row?.decodeIfPresent(String.self, forKey: .name)) ?? "Check"
        state = (try? row?.decodeIfPresent(String.self, forKey: .state)) ?? ""
        link = (try? row?.decodeIfPresent(String.self, forKey: .link)).flatMap { $0.isEmpty ? nil : $0 }
        required = (try? row?.decodeIfPresent(Bool.self, forKey: .required)) ?? false
    }

    public var result: Result {
        switch state.lowercased() {
        case "passed", "passing", "success": .passed
        case "failed", "failing", "failure", "error", "cancelled", "timed_out": .failed
        case "skipped", "neutral": .skipped
        default: .pending
        }
    }
}

extension DashboardPR {
    /// The repository the URL names, `owner/name` on GitHub.
    public var repository: String? {
        guard let parts = URL(string: url)?.pathComponents.filter({ $0 != "/" }),
              let pull = parts.firstIndex(where: { $0 == "pull" || $0 == "pulls" }), pull > 0
        else { return nil }
        return parts[max(0, pull - 2)..<pull].joined(separator: "/")
    }

    public var isOpen: Bool { state.uppercased() == "OPEN" }

    /// Open, Draft, Merged or Closed.
    public var stateBadge: PullRequestBadge {
        switch state.uppercased() {
        case "MERGED": PullRequestBadge(tone: .good, text: "Merged")
        case "CLOSED": PullRequestBadge(tone: .bad, text: "Closed")
        default: PullRequestBadge(tone: .plain, text: isDraft == true ? "Draft" : "Open")
        }
    }

    /// "2 passed · 1 failed · 1 pending", leaving out what counts none.
    public var checkSummary: String? {
        guard let checks = checkDetails, !checks.isEmpty else { return nil }
        func count(_ result: PullRequestCheck.Result) -> Int { checks.count { $0.result == result } }
        return [(count(.passed), "passed"), (count(.failed), "failed"), (count(.pending), "pending"), (count(.skipped), "skipped")]
            .filter { $0.0 > 0 }.map { "\($0.0) \($0.1)" }.joined(separator: " · ")
    }

    /// Why the pull request itself takes no merge now, whatever its computer can do.
    public var mergeObstacle: String? {
        if !isOpen { return stateBadge.text == "Merged" ? "Already merged." : "This pull request is closed." }
        if let statusProblem { return statusProblem }
        if isDraft == true { return "A draft cannot be merged." }
        if mergeQueue == "queued" { return "Already in the merge queue." }
        if autoMerge { return "Auto-merge is already on." }
        return nil
    }
}

/// How GitHub joins the branch (`merge_pr`'s `method`).
public enum MergeMethod: String, CaseIterable, Sendable, Identifiable {
    case squash, rebase, merge

    public var id: String { rawValue }

    public var title: String {
        switch self {
        case .squash: "Squash"
        case .rebase: "Rebase"
        case .merge: "Merge commit"
        }
    }

    public var detail: String {
        switch self {
        case .squash: "One commit with every change."
        case .rebase: "Each commit, replayed onto the base."
        case .merge: "Every commit, joined by a merge commit."
        }
    }

    public var confirmTitle: String {
        switch self {
        case .squash: "Squash and merge"
        case .rebase: "Rebase and merge"
        case .merge: "Create a merge commit"
        }
    }
}

/// What `merge_pr` did: merged now, put on the merge queue, or set to merge once checks pass.
public enum MergeOutcome: String, Sendable {
    case merged, queued, armed

    public var label: String {
        switch self {
        case .merged: "Merged"
        case .queued: "Added to the merge queue"
        case .armed: "Set to merge when checks pass"
        }
    }
}

/// `merge_pr`'s reply: `{"outcome", "summary", "pr"}`.
public struct MergeReply: Equatable, Sendable {
    public let outcome: MergeOutcome
    public let summary: String?

    public init(outcome: MergeOutcome, summary: String? = nil) {
        self.outcome = outcome
        self.summary = summary
    }

    public init(_ reply: JSONValue) throws {
        let word = reply["outcome"]?.stringValue ?? reply.stringValue
        if let word {
            guard let outcome = MergeOutcome(rawValue: word) else { throw DashboardError.unexpectedReply("The computer answered “\(word)”.") }
            self.outcome = outcome
        } else if reply["merged"]?.boolValue == true {
            outcome = .merged
        } else {
            throw DashboardError.unexpectedReply("The computer did not say whether it merged.")
        }
        summary = reply["summary"]?.stringValue.flatMap { $0.isEmpty ? nil : $0 }
    }
}

/// A failed check's log (`pr_check_log`), as lines to read and search.
public enum PullRequestCheckLog {
    /// The log in the reply: `{"check", "head", "log"}`, or the text alone.
    public static func text(from reply: JSONValue) -> String? {
        reply.stringValue ?? reply["log"]?.stringValue ?? reply["text"]?.stringValue
    }

    /// The log's lines without terminal colour codes or carriage returns.
    public static func lines(_ log: String) -> [String] {
        let plain = log.replacing(/\u{1B}\[[0-9;?]*[A-Za-z]/, with: "").replacing("\r\n", with: "\n").replacing("\r", with: "\n")
        var lines = plain.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
        while lines.last?.isEmpty == true { lines.removeLast() }
        return lines
    }

    /// The lines that hold `query`, top to bottom.
    public static func matches(_ query: String, in lines: [String]) -> [Int] {
        let query = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else { return [] }
        return lines.indices.filter { lines[$0].range(of: query, options: [.caseInsensitive, .diacriticInsensitive]) != nil }
    }

    /// The match after or before `current` among `count`, going round at either end.
    public static func step(_ current: Int, by delta: Int, count: Int) -> Int {
        guard count > 0 else { return 0 }
        return ((current + delta) % count + count) % count
    }
}

extension PullRequestBadge {
    /// A pull request this phone's merge went through for.
    public static let merged = PullRequestBadge(tone: .good, text: "Merged")
    /// A check the branch's rules ask for.
    public static let required = PullRequestBadge(tone: .plain, text: "Required")
}
