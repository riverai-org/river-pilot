import Foundation
import RiverPilotKit
import Testing

@testable import RiverPilot

@MainActor
struct ThreadChatFeatureTests {
    private func plan(_ id: String, thread: String?, state: String? = "active", done: Int, total: Int, at: String) -> PlanSummary {
        PlanSummary(id: id, title: "Plan \(id)", state: state, threadId: thread, tasks: DocProgress(done: done, total: total), at: at)
    }

    @Test func theActivePlanIsTheThreadsNewestUnfinishedOne() {
        let plans = [
            plan("old", thread: "t", done: 1, total: 4, at: "2026-01-01T00:00:00Z"),
            plan("new", thread: "t", done: 2, total: 5, at: "2026-02-01T00:00:00Z"),
            plan("done", thread: "t", state: "completed", done: 3, total: 3, at: "2026-03-01T00:00:00Z"),
            plan("other", thread: "u", done: 0, total: 2, at: "2026-04-01T00:00:00Z"),
            plan("empty", thread: "t", done: 0, total: 0, at: "2026-05-01T00:00:00Z"),
        ]
        let active = ActivePlan.of(thread: "t", among: plans)
        #expect(active?.id == "new")
        #expect(active?.progress == "2/5")
        #expect(ActivePlan.of(thread: "none", among: plans) == nil)
    }

    @Test func readingThePlanNamesTheStepInHand() {
        let listed = ActivePlan(id: "p", title: "Plan", done: 0, total: 3)
        let detail = PlanDetail(
            id: "p", title: "Ship it", state: "active",
            todos: [
                PlanTask(id: "1", content: "Write", status: "completed"),
                PlanTask(id: "2", content: " Test ", status: "in_progress"),
                PlanTask(id: "3", content: "Release", status: "pending"),
            ])
        let read = listed.read(detail)
        #expect(read == ActivePlan(id: "p", title: "Ship it", done: 1, total: 3, step: "Test"))
        #expect(listed.read(PlanDetail(id: "p", state: "completed")) == nil)
    }

    @Test func thePullRequestDotFollowsChecksNotReviewDecisions() throws {
        func pr(checks: String?, review: String? = nil) throws -> DashboardPR {
            let value: JSONValue = [
                "id": "1", "url": "https://example.test/pr/1", "number": 1, "threadId": "t", "threadTitle": "T", "title": "PR",
                "state": "OPEN", "checks": checks.map(JSONValue.string) ?? .null,
                "reviewDecision": review.map(JSONValue.string) ?? .null, "autoMerge": false,
            ]
            return try value.decode()
        }
        var failed = try pr(checks: "failed", review: "APPROVED")
        let failing = try pr(checks: "failing")
        #expect(ThreadPRBadge.Checks(failing) == .failed)
        let pending = try pr(checks: "pending")
        let passed = try pr(checks: "passed", review: "CHANGES_REQUESTED")
        let unknown = try pr(checks: nil)
        #expect(ThreadPRBadge(prs: [passed, failed], live: true).checks.color == Theme.Palette.error)
        #expect(ThreadPRBadge(prs: [pending], live: true).checks.color == Theme.Palette.warning)
        #expect(ThreadPRBadge(prs: [pending, passed], live: true).checks.color == Theme.Palette.success)
        #expect(ThreadPRBadge(prs: [unknown], live: true).checks.color == Theme.Palette.subtle)
        failed.isDraft = true
        failed.lastCheckedAt = "2030-06-01T12:00:00Z"
        let draft = ThreadPRBadge(prs: [failed], live: true)
        #expect(draft.checks == .unknown)
        #expect(draft.label(stale: true) != draft.label(stale: false))
        #expect(draft.freshUntil == ISODate.parse("2030-06-01T12:02:00Z"))
        #expect(ThreadPRBadge(prs: [failed], live: false).freshUntil == .distantPast)
        failed.checkUnavailable = true
        #expect(ThreadPRBadge(prs: [failed], live: true).freshUntil == .distantPast)
    }

    @Test func headerFamilyDependsOnSidebarRowsNotTranscriptActivity() {
        let parent = RiverPilotThread(id: "t", title: "Build")
        var child = RiverPilotThread(id: "c", title: "Child", status: .running, parent: parent.id)
        func query(_ items: [Item]) -> ThreadFamilyQuery {
            let snapshot = Snapshot(threads: [parent, child], items: items)
            let host = HostState(id: "h", name: "Computer", online: true, lastSeen: Date(), snapshot: snapshot)
            return ThreadFamilyQuery(key: ThreadKey(host: "h", thread: parent.id), hosts: [host], orderingHost: nil, preferredOrderingHost: nil, liveHosts: [host.id])
        }
        let working = query([])
        #expect(working.resolve() == .working)
        #expect(working == query([Item(id: "a", threadId: "t", kind: .approval, text: "", state: .pending)]))
        child.status = .failed
        let blocked = query([])
        #expect(working != blocked && blocked.resolve() == .blocked)
    }

    @Test func collapsedWarpIncludesRequestsInFinishedBranchesOnlyWhenSelected() {
        func row(_ id: String, parent: ThreadKey? = nil) -> ThreadRow {
            ThreadRow(hostId: "h", hostName: "Computer", hostOnline: true, thread: RiverPilotThread(id: id, title: id),
                      attention: .waiting, requestCount: 1, resolvedParentKey: parent)
        }
        let parent = row("parent")
        var child = row("child", parent: parent.key)
        child.thread.delegation = "finished"
        let nested = row("nested", parent: child.key)
        let sibling = row("sibling", parent: parent.key)
        let rows = [parent, child, nested, sibling]
        #expect(WarpActivity(rows: rows).requests == 2)
        #expect(WarpActivity(rows: rows, selected: sibling.key).requests == 2)
        #expect(WarpActivity(rows: rows, selected: nested.key).requests == 4)
    }

    @Test func aThreadWithWorkLeftSaysWhatItWaitsFor() throws {
        let captain = RiverPilotThread(id: "captain", title: "Release captain")
        for (waiting, label) in [
            (#"{"prs":[35880]}"#, "Waiting to merge PR #35880"),
            (#"{"prs":[7,41]}"#, "Waiting to merge PR #7, #41"),
            (#"{"text":"the signed contract"}"#, "Waiting for the signed contract"),
            (#"{"thread":"captain"}"#, "Waiting on Release captain"),
            (#"{"thread":"unknown"}"#, "Waiting"),
            ("{}", "Waiting"),
        ] {
            var thread = RiverPilotThread(id: "t", title: "Build")
            thread.indicator = try JSONDecoder().decode(ThreadIndicator.self, from: Data(#"{"openTask":true,"waitingFor":\#(waiting)}"#.utf8))
            let status = ThreadIndicators(thread: thread, row: nil, snapshot: Snapshot(threads: [thread, captain]), silent: false)
            #expect(status.label == label)
            #expect(status.mark.shape == .dashedRing)
        }
    }

    @Test func headerAndRowSeparateWorkingFromTheRequestBadge() throws {
        var thread = RiverPilotThread(id: "t", title: "Build", status: .running)
        let item = Item(id: "a", threadId: "t", kind: .approval, text: "", state: .pending)
        let snapshot = Snapshot(threads: [thread], items: [item, item], alerts: ["t": 1])
        let host = HostState(id: "h", name: "Computer", online: true, lastSeen: Date(), snapshot: snapshot)
        let row = try #require(ThreadGrouping.byWarp(hosts: [host]).first?.rows.first)
        let counts = WarpActivity(rows: [row])
        #expect(counts.working == 1 && counts.waiting == 0 && counts.requests == 1)
        var cached = row
        cached.live = false
        #expect(WarpActivity(rows: [cached]).working == 0)
        #expect(cached.mark.state == .running)
        for source in [row, nil] {
            let status = ThreadIndicators(thread: thread, row: source, snapshot: snapshot, silent: false)
            #expect(status.mark.state == .running && status.requests == 1)
            #expect(status.accessibilityLabel.contains("working"))
            let offline = ThreadIndicators(thread: thread, row: source, snapshot: snapshot, silent: false, connection: "Computer offline")
            #expect(offline.mark.shape == .ring && offline.requests == 1)
            #expect(offline.accessibilityLabel.contains("offline"))
        }
        thread.status = .failed
        #expect(ThreadIndicators(thread: thread, row: nil, snapshot: snapshot, silent: false).mark.state == .failed)
    }
}
