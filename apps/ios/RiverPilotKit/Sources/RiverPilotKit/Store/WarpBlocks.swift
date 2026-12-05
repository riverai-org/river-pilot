import Foundation

/// One Mac's thread list in one placement as blocks: each warp, and each run
/// of threads in no warp, with the first thread that heads it. The arrange
/// sheet moves warps here and tells the Mac where each one landed in the
/// terms `move_warp` takes.
public struct WarpBlocks: Sendable, Equatable {
    public struct Block: Sendable, Equatable {
        public var warp: String?
        public var first: String

        public init(warp: String?, first: String) {
            self.warp = warp
            self.first = first
        }
    }

    public private(set) var blocks: [Block]

    public init(blocks: [Block]) {
        self.blocks = blocks
    }

    /// The sections of one host and placement, in the order the list shows them.
    public init(sections: [WarpSection]) {
        blocks = sections.compactMap { section in
            section.rows.first.map { Block(warp: section.warpId, first: $0.thread.id) }
        }
    }

    public var warps: [String] { blocks.compactMap(\.warp) }

    /// Moves `warp` to `index` among the warps and returns `move_warp`'s
    /// `before`: a thread of the next warp, which the Mac reads as that
    /// warp's first thread. Moved last, the warp goes right after the warp
    /// above it, ahead of the loose threads that followed that one, or to
    /// the end when nothing follows.
    public mutating func move(_ warp: String, toWarpIndex index: Int) -> String? {
        guard let from = blocks.firstIndex(where: { $0.warp == warp }) else { return nil }
        let moved = blocks.remove(at: from)
        let others = warps
        let at: Int
        let before: String?
        if others.indices.contains(index), let next = blocks.firstIndex(where: { $0.warp == others[index] }) {
            at = next
            before = blocks[next].first
        } else if let above = others.last, let previous = blocks.firstIndex(where: { $0.warp == above }) {
            at = previous + 1
            before = blocks.indices.contains(at) ? blocks[at].first : nil
        } else {
            at = blocks.endIndex
            before = nil
        }
        blocks.insert(moved, at: at)
        return before
    }
}
