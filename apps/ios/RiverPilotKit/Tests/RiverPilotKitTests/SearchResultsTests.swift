import Foundation
import Testing

@testable import RiverPilotKit

struct SearchResultsTests {
    private func pr(_ id: String, checks: String? = "passed", review: String? = "APPROVED", draft: Bool = false, queue: String? = nil, autoMerge: Bool = false) -> DashboardPR {
        DashboardPR(
            id: id, url: "https://github.com/o/r/pull/\(id)", number: Int(id), threadId: "t", threadHost: nil, threadTitle: "t",
            title: "PR \(id)", state: "OPEN", isDraft: draft, checks: checks, reviewDecision: review, mergeQueue: queue,
            autoMerge: autoMerge, lastCheckedAt: nil)
    }

    private func entry(_ id: String, thread: String, at: String, text: String = "Fixed the bug.") -> HostedHistory {
        HostedHistory(hostId: "h", entry: HistoryEntry(id: id, threadId: thread, threadHost: nil, threadTitle: thread, at: at, kind: "bug", text: text))
    }

    private func fleet(_ id: String, _ status: ThreadStatus = .idle, unread: Bool = false, requests: [Item] = [], lastUsed: String? = nil) -> FleetThread {
        FleetThread(hostId: "h", hostName: "Mac", thread: RiverPilotThread(id: id, title: id, lastUsedAt: lastUsed, status: status, unread: unread), requests: requests)
    }

    @Test func aPullRequestIsReadyBlockedOrInFlight() {
        #expect(pr("1").stage == .ready)
        #expect(pr("1", checks: "none", review: nil).stage == .ready)
        #expect(pr("1", checks: "failed").stage == .blocked)
        #expect(pr("1", checks: "failing").stage == .blocked, "the fake host's word for a failure")
        #expect(pr("1", review: "CHANGES_REQUESTED").stage == .blocked)
        #expect(pr("1", queue: "ejected").stage == .blocked)
        #expect(pr("1", checks: "pending").stage == .inFlight)
        #expect(pr("1", draft: true).stage == .inFlight)
        #expect(pr("1", review: "REVIEW_REQUIRED").stage == .inFlight)
        #expect(pr("1", checks: "failed", queue: "queued").stage == .inFlight, "the queue owns it now")
        #expect(pr("1", autoMerge: true).stage == .inFlight)
        #expect(pr("1", checks: "pending", draft: true).badges.map(\.text) == ["Draft", "Checks running", "Approved"])
    }

    @Test func aClippedResultStartsAtItsFirstWholeSentence() {
        #expect(entry("e", thread: "t", at: "", text: "ple. Pull the header packet first.").entry.summary == "Pull the header packet first.")
        #expect(entry("e", thread: "t", at: "", text: "Fixed it. Then shipped.").entry.summary == "Fixed it. Then shipped.")
        #expect(entry("e", thread: "t", at: "", text: "lowercase and no sentence after").entry.summary == "lowercase and no sentence after")
        #expect(entry("e", thread: "t", at: "", text: "## Done\n- Split the **ledger**.\n2. Shipped it.").entry.summary == "Done Split the **ledger**. Shipped it.")
    }

    @Test func anEventTwoMacsListIsOneResultAndTakesOneSlotOfTheLimit() {
        let event = HistoryEntry(id: "pr:merge", threadId: "t", threadHost: "owner", threadTitle: "Ledger", at: "2026-11-20T09:00:00Z", kind: "pr_merge", text: "Merged the ledger fix.")
        let other = HistoryEntry(id: "e2", threadId: "u", threadHost: nil, threadTitle: "Ledger docs", at: "2026-11-19T09:00:00Z", kind: "result", text: "Documented the ledger.")
        let history = [
            HostedHistory(hostId: "owner", entry: event), HostedHistory(hostId: "replica", entry: event),
            HostedHistory(hostId: "owner", entry: other),
        ]
        #expect(HostedHistory.merged(history).map(\.entry.id) == ["pr:merge", "e2"])
        let results = SearchResults("ledger", threads: [], pullRequests: [], history: history, limit: 2)
        #expect(results.history.map(\.entry.id) == ["pr:merge", "e2"], "the copy takes no slot of the limit")
    }

    @Test func searchMatchesTitlesPullRequestsAndResultsIgnoringCaseAndAccents() {
        let threads = [fleet("Reconcile ledger exports"), fleet("Café menu"), fleet("Other")]
        let results = SearchResults(
            "LEDGER", threads: threads, pullRequests: [HostedPR(hostId: "h", pr: pr("481"))],
            history: [entry("e", thread: "x", at: "2026-11-20T09:00:00Z", text: "Matched the ledger to the cent.")])
        #expect(results.threads.map(\.thread.id) == ["Reconcile ledger exports"])
        #expect(results.history.count == 1)
        #expect(results.pullRequests.isEmpty)
        #expect(SearchResults("cafe", threads: threads, pullRequests: [], history: []).threads.count == 1)
        #expect(SearchResults("#481", threads: [], pullRequests: [HostedPR(hostId: "h", pr: pr("481"))], history: []).pullRequests.count == 1)
        #expect(SearchResults("   ", threads: threads, pullRequests: [], history: []).isEmpty)
    }

    @Test func aRunOfWorkFoldsToWhatItDid() throws {
        func tool(_ id: String, _ name: String, _ arguments: JSONValue, state: ItemState = .complete, at: String, done: String? = nil) -> Item {
            Item(id: id, threadId: "t", kind: .tool, text: "", state: state, tool: ToolCall(name: name, arguments: arguments, output: nil), at: at, doneAt: done)
        }
        let items = [
            tool("1", "read_file", ["path": "a.swift"], at: "2026-11-20T09:00:00Z"),
            tool("2", "read_file", ["path": "a.swift"], at: "2026-11-20T09:00:10Z"),
            tool("3", "read_file", ["path": "b.swift"], at: "2026-11-20T09:00:20Z"),
            tool("4", "edit_file", ["path": "a.swift"], at: "2026-11-20T09:01:00Z"),
            tool("5", "bash", ["command": "swift test"], at: "2026-11-20T09:02:00Z", done: "2026-11-20T09:03:00Z"),
        ]
        let summary = WorkSummary(items: items)
        #expect(summary.parts == ["read 2 files", "edited 1 file", "ran 1 command"])
        #expect(summary.duration == 180)
        #expect(!summary.running)
        #expect(summary.label().hasPrefix("Worked 3"))
        let live = WorkSummary(items: items + [tool("6", "bash", ["command": "swift build"], state: .running, at: "2026-11-20T09:03:30Z")])
        #expect(live.running)
        #expect(live.current?.tool.name == "bash")
    }
}
