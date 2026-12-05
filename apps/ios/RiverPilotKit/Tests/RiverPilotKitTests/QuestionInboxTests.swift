import Foundation
import Testing

@testable import RiverPilotKit

struct QuestionInboxTests {
    @Test func inboxIncludesEveryHostAndRetiredThreadsButOnlyPendingRequests() {
        let question = Item(id: "q", threadId: "t", kind: .question, text: "Which?", state: .pending)
        let approval = Item(id: "a", threadId: "t", kind: .approval, text: "Allow?", state: .pending)
        let resolved = Item(id: "old", threadId: "t", kind: .question, text: "Answered", state: .resolved)
        let absent = Item(id: "gone", threadId: "deleted", kind: .question, text: "Gone", state: .pending)
        let snapshot = Snapshot(threads: [RiverPilotThread(id: "t", title: "Retired", placement: .retired)], items: [question, approval, resolved, absent])
        let hosts = ["one", "two"].map {
            HostState(id: $0, name: $0, online: true, lastSeen: Date(), snapshot: snapshot, warps: [], questionBatches: true, syncGeneration: 1)
        }
        let rows = QuestionInbox.rows(hosts: hosts)
        #expect(rows.count == 4)
        #expect(Set(rows.map(\.id)).count == 4)
        #expect(rows.allSatisfy { $0.item.isPendingRequest })
        #expect(Set(rows.map(\.threadKey.host)) == ["one", "two"])
    }

    @Test func answeringRemovesOnlyTheResolvedQuestionWithoutReorderingOthers() {
        let questions = (1...3).map { Item(id: "q\($0)", threadId: "t", kind: .question, text: "Question", state: .pending) }
        var host = HostState(id: "h", name: "Host", online: true, lastSeen: Date(), snapshot: Snapshot(threads: [RiverPilotThread(id: "t", title: "Thread")], items: questions), warps: [], questionBatches: true, syncGeneration: 1)
        host.snapshot?.items[1].state = .resolved
        #expect(QuestionInbox.rows(hosts: [host]).map(\.item.id) == ["q1", "q3"])
        host.online = false
        #expect(QuestionInbox.rows(hosts: [host]).count == 2)
    }
}
