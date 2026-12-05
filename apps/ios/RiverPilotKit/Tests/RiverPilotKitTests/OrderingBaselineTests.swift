import Foundation
import Testing

@testable import RiverPilotKit

struct OrderingBaselineTests {
    @Test func activityDoesNotMoveThreadsOrWarps() {
        let first = RiverPilotThread(id: "first", title: "First thread", position: 0, status: .idle, warp: "first-warp")
        let second = RiverPilotThread(id: "second", title: "Second thread", position: 1, status: .waiting, warp: "second-warp")
        let warps = [Warp(id: "first-warp", name: "First", color: 0), Warp(id: "second-warp", name: "Second", color: 1)]
        var host = HostState(id: "h", name: "Host", online: true, lastSeen: Date(), snapshot: Snapshot(threads: [first, second], warps: warps), warps: warps, questionBatches: true, syncGeneration: 1)
        #expect(ThreadGrouping.byWarp(hosts: [host]).map(\.title) == ["First", "Second"])
        host.snapshot?.threads[0].warp = "second-warp"
        #expect(ThreadGrouping.byWarp(hosts: [host]).flatMap(\.rows).map(\.thread.id) == ["first", "second"])
    }
}
