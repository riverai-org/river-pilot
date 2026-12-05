import Testing

@testable import RiverPilotKit

struct WarpBlocksTests {
    /// a, loose x, b, c, loose y: as a list with threads in no warp between projects.
    private var list: WarpBlocks {
        WarpBlocks(blocks: [
            .init(warp: "a", first: "a1"), .init(warp: nil, first: "x1"), .init(warp: "b", first: "b1"),
            .init(warp: "c", first: "c1"), .init(warp: nil, first: "y1"),
        ])
    }

    @Test func a_move_up_names_a_thread_of_the_warp_it_lands_above() {
        var blocks = list
        #expect(blocks.move("c", toWarpIndex: 0) == "a1")
        #expect(blocks.warps == ["c", "a", "b"])
        #expect(blocks.blocks.map(\.first) == ["c1", "a1", "x1", "b1", "y1"])
    }

    @Test func a_move_last_lands_after_the_warp_above_and_ahead_of_its_loose_threads() {
        var blocks = list
        #expect(blocks.move("a", toWarpIndex: 2) == "y1")
        #expect(blocks.blocks.map(\.first) == ["x1", "b1", "c1", "a1", "y1"])
    }

    @Test func a_move_last_with_nothing_after_goes_to_the_end() {
        var blocks = WarpBlocks(blocks: [.init(warp: "a", first: "a1"), .init(warp: "b", first: "b1")])
        #expect(blocks.move("a", toWarpIndex: 1) == nil)
        #expect(blocks.warps == ["b", "a"])
    }

    @Test func each_move_starts_from_the_order_the_last_one_left() {
        var blocks = list
        _ = blocks.move("c", toWarpIndex: 0)
        #expect(blocks.move("a", toWarpIndex: 2) == "y1")
        #expect(blocks.warps == ["c", "b", "a"])
    }
}
