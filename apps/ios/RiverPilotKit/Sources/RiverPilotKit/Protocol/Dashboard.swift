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
        let threads = Dictionary(uniqueKeysWithValues: store.hosts.compactMap { host in
            host.syncGeneration > 0 ? host.snapshot.map { (host.id, Set($0.titles.keys)) } : nil
        })
        func removed(_ id: String, _ host: String?) -> Bool {
            store.isDeleted(id) || threads[host ?? sourceHost].map { !$0.contains(id) } == true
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

    public var statusLabel: String {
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

public struct HostedPR: Identifiable, Sendable {
    public let hostId: String
    public let pr: DashboardPR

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
