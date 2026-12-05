import RiverPilotFixtureHost
import Foundation
import Testing

@testable import RiverPilotKit

/// The fake host arranges warps as the desktop does, so a UI test that
/// moves or renames one sees the list the desktop would show.
struct FixtureArrangementTests {
    private let warp = "a1b2c3d4-0001-4000-8000-000000000001"
    private let review = "22222222-2222-4222-8222-222222222222"
    private let janitor = "33333333-3333-4333-8333-333333333333"

    private func host(_ snapshot: JSONValue) throws -> HostState {
        HostState(
            id: Fixtures.mac, name: "Mac", online: true, lastSeen: Date(), snapshot: try snapshot.decode(Snapshot.self), warps: [],
            questionBatches: true, error: nil, syncGeneration: 1)
    }

    @Test func aMovedWarpMovesTheSidebarTheListIsOrderedBy() throws {
        let served = try Fixtures.json("result_snapshot.json")["result"]!
        #expect(SidebarOrdering.threads(on: try host(served)).map(\.id) == [Fixtures.ship, review, janitor])
        let change = try #require(
            FixtureArrangement.apply(["action": "move_warp", "warp": .string(warp), "placement": "active", "before": .null], to: served, of: Fixtures.mac))
        let moved = try host(change.snapshot)
        #expect(moved.snapshot?.sidebarThreads?.isEmpty == false, "the fixture orders the list by its sidebar rows")
        #expect(SidebarOrdering.threads(on: moved).map(\.id) == [janitor, Fixtures.ship, review], "the warp moved last")

        // A phone that got the events instead of a new snapshot shows the same order.
        var live = try served.decode(Snapshot.self)
        for (event, payload) in change.events where event == "river-pilot-event" {
            let runtime = try payload.decode(RuntimeEvent.self)
            if runtime.kind == "sidebar" { live = SidebarReducer.apply(live, event: runtime) }
        }
        var shown = try host(served)
        shown.snapshot = live
        #expect(SidebarOrdering.threads(on: shown).map(\.id) == [janitor, Fixtures.ship, review])
    }

    @Test func aRenamedWarpIsServedAndSent() throws {
        let served = try Fixtures.json("result_snapshot.json")["result"]!
        let change = try #require(FixtureArrangement.apply(["action": "update_warp", "warp": .string(warp), "name": "Billing"], to: served, of: Fixtures.mac))
        #expect(try change.snapshot.decode(Snapshot.self).warps?.first { $0.id == warp }?.name == "Billing")
        #expect(change.events.map(\.event) == ["river-pilot-warps"])
        #expect(FixtureArrangement.apply(["action": "send", "warp": .string(warp)], to: served, of: Fixtures.mac) == nil)
    }
}
