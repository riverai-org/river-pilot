import Foundation
import Testing

@testable import RiverPilotKit

struct FleetTests {
    private func host(_ id: String, threads: [RiverPilotThread], items: [Item] = [], alerts: [String: Int] = [:], name: String = "Mac") -> HostState {
        HostState(
            id: id, name: name, online: true, lastSeen: Date(),
            snapshot: Snapshot(threads: threads, items: items, alerts: alerts), warps: [], questionBatches: true, error: nil,
            syncGeneration: 1)
    }

    private func question(_ id: String, thread: String, kind: ItemKind = .question, at: String = "2026-11-20T09:00:00Z") -> Item {
        Item(id: id, threadId: thread, kind: kind, text: "?", state: .pending, at: at)
    }

    @Test func theChiefOfStaffIsTheDelegateThreadOnTheShownMacFirst() {
        let mac = host("mac", threads: [
            RiverPilotThread(id: "worker", title: "Worker"),
            RiverPilotThread(id: "old-chief", title: "Old", placement: .retired, delegate: true),
            RiverPilotThread(id: "chief", title: "Chief of Staff", delegate: true),
        ])
        let vm = host("vm", threads: [RiverPilotThread(id: "vm-chief", title: "Chief of Staff", delegate: true)])
        #expect(Fleet.chief(hosts: [vm, mac]) == ThreadKey(host: "mac", thread: "chief"))
        #expect(Fleet.chief(hosts: [mac, vm], preferring: "vm") == ThreadKey(host: "vm", thread: "vm-chief"))
        #expect(Fleet.chief(hosts: [host("none", threads: [RiverPilotThread(id: "w", title: "W")])]) == nil)
    }

    @Test func warpMovesOptIntoDisplayedRootsAndRenamesStayUnmarked() {
        #expect(Action.moveWarp(warp: "w", placement: .active, before: "x").json
            == ["action": "move_warp", "warp": "w", "placement": "active", "before": "x", "anchor": "root"])
        #expect(Action.moveWarp(warp: "w", placement: .backlog, before: nil).json
            == ["action": "move_warp", "warp": "w", "placement": "backlog", "before": .null, "anchor": "root"])
        #expect(Action.renameWarp(warp: "w", name: "Payments").json == ["action": "update_warp", "warp": "w", "name": "Payments"])
    }

    @Test func eachThreadHasOneStateTheMostPressing() {
        #expect(FleetState(RiverPilotThread(id: "a", title: "a", status: .running, unread: true), needsYou: true) == .needsYou)
        #expect(FleetState(RiverPilotThread(id: "a", title: "a", status: .waiting), needsYou: false) == .needsYou)
        #expect(FleetState(RiverPilotThread(id: "a", title: "a", status: .failed, unread: true), needsYou: false) == .stopped)
        #expect(FleetState(RiverPilotThread(id: "a", title: "a", status: .disconnected), needsYou: false) == .stopped)
        #expect(FleetState(RiverPilotThread(id: "a", title: "a", status: .running, unread: true), needsYou: false) == .working)
        #expect(FleetState(RiverPilotThread(id: "a", title: "a", status: .delegating), needsYou: false) == .working)
        #expect(FleetState(RiverPilotThread(id: "a", title: "a", compacting: true), needsYou: false) == .working)
        #expect(FleetState(RiverPilotThread(id: "a", title: "a", unread: true), needsYou: false) == .finished)
        #expect(FleetState(RiverPilotThread(id: "a", title: "a", status: .killed, unread: false), needsYou: false) == .quiet)
        #expect(FleetState(RiverPilotThread(id: "a", title: "a"), needsYou: false) == .quiet)
    }

    @Test func countsEachActiveThreadOnceByItsOwnerAndABacklogThreadOnlyWhileItWaits() {
        let threads = [
            RiverPilotThread(id: "run", title: "run", position: 2, status: .running),
            RiverPilotThread(id: "ask", title: "ask", position: 1),
            RiverPilotThread(id: "later", title: "later", placement: .backlog),
            RiverPilotThread(id: "later-asks", title: "later asks", placement: .backlog),
            RiverPilotThread(id: "gone", title: "gone", placement: .retired, status: .failed),
            RiverPilotThread(id: "alerting", title: "alerting", position: 3),
        ]
        let items = [question("q1", thread: "ask"), question("q2", thread: "later-asks", kind: .approval)]
        let fleet = Fleet.threads(hosts: [host("h", threads: threads, items: items, alerts: ["alerting": 2])])
        #expect(fleet.map(\.thread.id) == ["ask", "run", "alerting", "later-asks"])
        let count = FleetCount(fleet)
        #expect(count[.needsYou] == 3)
        #expect(count[.working] == 1)
        #expect(count.total == 4)
        #expect(Fleet.threads(hosts: [host("h", threads: threads)], backlog: true).map(\.thread.id).contains("later"))
    }

    @Test func aParentCountsItsRunningSubthreads() {
        let threads = [
            RiverPilotThread(id: "p", title: "p", status: .delegating),
            RiverPilotThread(id: "c1", title: "c1", status: .running, parent: "p"),
            RiverPilotThread(id: "c2", title: "c2", status: .delegating, parent: "p"),
            RiverPilotThread(id: "c3", title: "c3", parent: "p"),
        ]
        let parent = Fleet.threads(hosts: [host("h", threads: threads)]).first { $0.thread.id == "p" }
        #expect(parent?.activity == .waitingOnSubthreads(2))
        #expect(parent?.activity.label == "Waiting on 2 subthreads")
    }

    @Test func aRowSaysWhatTheThreadIsDoingFromItsStatusAndTools() {
        // The host lists running tools by call ID; the names come from the thread's tool items.
        let calls = ["c1": "read_file", "c2": "bash"]
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a", status: .running, runningTools: ["c1", "c2"]), toolNames: calls) == .running(.command))
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a", status: .running, runningTools: ["c9"]), toolNames: calls) == .running(.other))
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a", status: .running)) == .running(nil))
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a", status: .running, compacting: true)) == .compacting)
        var retry = RetryState(attempt: 3, maxAttempts: 4, retryAt: "2026-12-23T06:00:10Z", reason: "HTTP 500")
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a", status: .running, retry: retry)).label == "Retrying the model")
        retry.maxAttempts = 0
        retry.unreachableSince = "2026-12-23T05:48:00Z"
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a", status: .running, retry: retry)).label == "Model service unavailable, retrying")
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a", status: .running), requests: [question("q", thread: "a", kind: .approval)]) == .approving)
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a", status: .waiting)) == .asking)
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a"), alerts: 1) == .alert)
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a", status: .failed)) == .failed)
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a", status: .killed)) == .stopped)
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a", unread: true)) == .finished)
        #expect(ThreadActivity(thread: RiverPilotThread(id: "a", title: "a")).label == nil)
        #expect(ToolKind("edit_file") == .edit)
        #expect(ToolKind("a_tool_this_phone_does_not_know") == .other)
    }

    @Test func aRunningToolIsNamedFromTheHostsToolItemsNotItsCallID() throws {
        let snapshot = try Fixtures.json("result_snapshot.json")["result"]!.decode(Snapshot.self)
        let thread = try #require(snapshot.threads.first { $0.runningTools?.isEmpty == false })
        let items = snapshot.items.filter { $0.threadId == thread.id }
        #expect(ThreadActivity(thread: thread, toolNames: ThreadActivity.toolNames(items)) == .running(.search))
        let host = HostState(
            id: "mac", name: "Mac", online: true, lastSeen: .distantPast, snapshot: snapshot, warps: [],
            questionBatches: false, error: nil, syncGeneration: 1)
        let fleet = Fleet.threads(hosts: [host])
        #expect(fleet.first { $0.thread.id == thread.id }?.activity == .running(.search))
    }

    @Test func fastISODateAndWaitingThreadCountMatchReferenceBehavior() throws {
        let samples = [
            "2026-12-19T01:15:38Z",
            "2026-12-19T01:15:38.456Z",
            "2024-02-29T23:59:59.123456Z",
            "2026-07-04T14:30:00+02:00",
            "2026-07-04T14:30:00.5-07:30",
        ]
        for raw in samples {
            let expected = (try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(raw))
                ?? (try? Date.ISO8601FormatStyle().parse(raw))
            let actual = ISODate.parse(raw)
            let exp = try #require(expected)
            let act = try #require(actual)
            #expect(abs(act.timeIntervalSince1970 - exp.timeIntervalSince1970) < 0.000_001)
        }
        #expect(ISODate.parse("2025-02-29T00:00:00Z") == nil)
        #expect(ISODate.parse("") == nil)
        #expect(ISODate.parse(nil) == nil)

        let threads = [
            RiverPilotThread(id: "run", title: "run", status: .running),
            RiverPilotThread(id: "ask", title: "ask"),
            RiverPilotThread(id: "wait-st", title: "wait-st", status: .waiting),
            RiverPilotThread(id: "later", title: "later", placement: .backlog),
            RiverPilotThread(id: "later-asks", title: "later asks", placement: .backlog),
            RiverPilotThread(id: "gone", title: "gone", placement: .retired, status: .waiting),
            RiverPilotThread(id: "alerting", title: "alerting"),
        ]
        let items = [question("q1", thread: "ask"), question("q2", thread: "later-asks", kind: .approval)]
        let h = host("h", threads: threads, items: items, alerts: ["alerting": 1])
        #expect(Fleet.waitingThreadCount(hosts: [h]) == Fleet.ownedThreads(hosts: [h]).filter { $0.state == .needsYou }.count)
        #expect(Fleet.waitingThreadCount(hosts: [h]) == 4)
    }
}
