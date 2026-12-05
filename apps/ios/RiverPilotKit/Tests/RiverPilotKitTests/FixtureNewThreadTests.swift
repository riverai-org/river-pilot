import RiverPilotFixtureHost
import Foundation
import Testing

@testable import RiverPilotKit

/// The fake host starts a thread as the desktop does, so a UI test that
/// starts one from New message finds it in the thread list afterwards.
struct FixtureNewThreadTests {
    private let warp = "a1b2c3d4-0001-4000-8000-000000000001"
    private let review = "22222222-2222-4222-8222-222222222222"
    private let janitor = "33333333-3333-4333-8333-333333333333"
    private let started = "55555555-5555-4555-8555-555555555555"

    private func host(_ snapshot: Snapshot) -> HostState {
        HostState(
            id: Fixtures.mac, name: "Mac", online: true, lastSeen: Date(), snapshot: snapshot, warps: [],
            questionBatches: true, error: nil, syncGeneration: 1)
    }

    @Test func aStartedThreadJoinsTheSidebarTheListIsOrderedBy() throws {
        let served = try Fixtures.json("result_snapshot.json")["result"]!
        let change = try #require(
            FixtureNewThread.start(
                ["id": .string(started), "prompt": "Check the release notes", "request": "first", "warp": .string(warp)], in: served,
                of: Fixtures.mac, seq: 1000))
        // Last in its warp: after Review, so the thread with no warp moves down.
        let order = [Fixtures.ship, review, started, janitor]
        #expect(try SidebarOrdering.threads(on: host(change.snapshot.decode(Snapshot.self))).map(\.id) == order)

        // A phone that got the events instead of a new snapshot shows the same list.
        var live = try served.decode(Snapshot.self)
        for (event, payload) in change.events where event == "river-pilot-event" {
            let runtime = try payload.decode(RuntimeEvent.self)
            if runtime.kind == "sidebar" { live = SidebarReducer.apply(live, event: runtime) }
        }
        #expect(SidebarOrdering.threads(on: host(live)).map(\.id) == order)
        #expect(change.item["seq"]?.numberValue == 1000)
        #expect(FixtureNewThread.start(["id": .string(Fixtures.ship), "prompt": "Again", "request": "again"], in: served, of: Fixtures.mac, seq: 1001) == nil)
    }

    @Test func aStartedThreadsRowNamesItsHostWhenTheSidebarIsEmpty() throws {
        guard case .object(var snapshot) = try Fixtures.json("result_snapshot.json")["result"]! else { throw CocoaError(.coderReadCorrupt) }
        snapshot["sidebarThreads"] = []
        let change = try #require(
            FixtureNewThread.start(["id": .string(started), "prompt": "Check the release notes", "request": "first"], in: .object(snapshot), of: Fixtures.mac, seq: 1000))
        let served = try change.snapshot.decode(Snapshot.self)
        #expect(served.sidebarThreads?.map(\.id) == [started])
        #expect(served.sidebarThreads?.first?.host == Fixtures.mac)
        let sidebar = try #require(change.events.last { $0.payload["kind"]?.stringValue == "sidebar" }?.payload.decode(RuntimeEvent.self).sidebar)
        #expect(sidebar.map(\.thread?.host) == [Fixtures.mac])
    }

    /// The fixture with its retired thread moved into the warp and listed
    /// last, the warp's active threads out of order, and a backlog thread
    /// with no warp at the position a thread started in the warp takes.
    private func scrambled() throws -> (snapshot: JSONValue, retired: String, backlog: String) {
        guard case .object(var snapshot) = try Fixtures.json("result_snapshot.json")["result"]!,
            var threads = snapshot["threads"]?.arrayValue,
            let retiredIndex = threads.firstIndex(where: { $0["placement"]?.stringValue == "retired" }),
            case .object(var retired) = threads.remove(at: retiredIndex),
            case .object(var backlog) = threads.first(where: { $0["id"]?.stringValue == janitor })
        else { throw CocoaError(.coderReadCorrupt) }
        threads.sort { ($0["position"]?.numberValue ?? 0) > ($1["position"]?.numberValue ?? 0) }
        retired["warp"] = .string(warp)
        backlog["id"] = "66666666-6666-4666-8666-666666666666"
        backlog["placement"] = "backlog"
        backlog["position"] = 2
        threads += [.object(backlog), .object(retired)]
        snapshot["threads"] = .array(threads)
        return (.object(snapshot), retired["id"]!.stringValue!, backlog["id"]!.stringValue!)
    }

    @Test func aStartedThreadGoesAfterItsWarpsLastActiveThread() throws {
        let (snapshot, retired, backlog) = try scrambled()
        let change = try #require(
            FixtureNewThread.start(
                ["id": .string(started), "prompt": "Check the release notes", "request": "first", "warp": .string(warp)], in: snapshot,
                of: Fixtures.mac, seq: 1000))
        let served = try change.snapshot.decode(Snapshot.self)
        #expect(SidebarOrdering.threads(on: host(served)).filter { $0.placement == .active }.map(\.id) == [Fixtures.ship, review, started, janitor])
        let positions = Dictionary(uniqueKeysWithValues: served.threads.map { ($0.id, $0.position) })
        #expect(positions[started] == 2 && positions[janitor] == 3, "after the warp's last active thread, as the desktop places it")
        #expect(positions[retired] == 0 && positions[backlog] == 2, "only active threads move down")

        // A phone with no sidebar rows follows the moved thread's own event.
        let moved = try change.events.compactMap { try $0.payload.decode(RuntimeEvent.self).thread }
        #expect(moved.first { $0.id == janitor }?.position == 3)
    }

    @Test func aStartedThreadWithNoWarpOrNoActiveWarpThreadGoesLast() throws {
        let (snapshot, _, _) = try scrambled()
        for warp: JSONValue in [.null, "a1b2c3d4-0009-4000-8000-000000000009"] {
            let change = try #require(
                FixtureNewThread.start(["id": .string(started), "prompt": "Check", "request": "first", "warp": warp], in: snapshot, of: Fixtures.mac, seq: 1000))
            let served = try change.snapshot.decode(Snapshot.self)
            let positions = Dictionary(uniqueKeysWithValues: served.threads.map { ($0.id, $0.position) })
            #expect(positions[started] == 3 && positions[janitor] == 2, "after every thread, moving none")
        }
    }
}
