import Foundation

/// What the thread list shows: everything, or only what waits on the user.
/// The desktop's switch (`src/sidebarFocus.ts`).
public enum ThreadFocus: String, CaseIterable, Sendable {
    case all, needsYou
}

/// How much a thread asks of the user, most first: the desktop's
/// `Attention`, which orders the Needs you focus and decides what folds.
public enum Urgency: Int, Comparable, Sendable {
    case needsYou, failed, unread, working, pending, quiet

    public static func < (lhs: Self, rhs: Self) -> Bool { lhs.rawValue < rhs.rawValue }

    public init(_ thread: RiverPilotThread, needsYou: Bool) {
        if needsYou || thread.status == .waiting {
            self = .needsYou
        } else if thread.status == .failed || thread.status == .disconnected {
            self = .failed
        } else if thread.unread {
            self = .unread
        } else if thread.status.isBusy || thread.compacting == true {
            self = .working
        } else if thread.status == .killed {
            self = .pending
        } else {
            self = .quiet
        }
    }

    public init(_ row: ThreadRow) {
        self.init(row.thread, needsYou: row.attention == .waiting)
    }
}

/// A thread and the subthreads under it, depth first, as the list draws them.
public struct ThreadFamily: Identifiable, Hashable, Sendable {
    public struct Member: Hashable, Sendable {
        public let row: ThreadRow
        /// How many of its ancestors are in the family.
        public let depth: Int
    }

    public let members: [Member]

    public var id: String { members[0].row.id }
    public var root: ThreadRow { members[0].row }

    /// A family asks as much as its most pressing thread.
    public var urgency: Urgency { members.map { Urgency($0.row) }.min() ?? .quiet }

    func used(since: Date?) -> Bool {
        guard let since else { return false }
        return members.contains { ($0.row.thread.lastUsed ?? .distantPast) >= since }
    }

    func holds(_ id: String?) -> Bool {
        members.contains { $0.row.thread.id == id }
    }
}

/// One group's families in the order and number the list draws them.
public struct ArrangedFamilies: Hashable, Sendable {
    public var shown: [ThreadFamily]
    /// How many quiet families the fold row stands for, shown or folded away.
    public var quiet: Int
    /// The quiet families are out of sight behind the fold row.
    public var folded: Bool
}

public enum SidebarFocus {
    /// A group folds its quiet threads once it has more of them than this.
    public static let foldAfter = 4
    /// A quiet thread folds away only once it has gone this long unused.
    public static let foldIdle: TimeInterval = 60 * 60

    /// Splits a group's rows, in family order (`ThreadGrouping.byWarp`),
    /// into families: a row whose parent is not in the group starts one.
    public static func families(_ rows: [ThreadRow]) -> [ThreadFamily] {
        let byKey = Dictionary(rows.map { ($0.key, $0) }, uniquingKeysWith: { first, _ in first })
        let parents: ParentLookup? = rows.allSatisfy { $0.resolvedParentKey != nil } ? nil : ParentLookup(keys: byKey.keys)
        func parentKey(of row: ThreadRow) -> ThreadKey? {
            if let resolved = row.resolvedParentKey { return resolved }
            return row.thread.parent.flatMap { parents?.resolveParentKey(childHostId: row.hostId, parentId: $0) }
        }
        var families: [[ThreadFamily.Member]] = []
        for row in rows {
            var depth = 0
            var seen: Set<ThreadKey> = [row.key]
            var cur = row
            while let pk = parentKey(of: cur),
                let above = byKey[pk],
                seen.insert(above.key).inserted
            {
                depth += 1
                cur = above
            }
            let member = ThreadFamily.Member(row: row, depth: depth)
            if depth == 0 || families.isEmpty {
                families.append([member])
            } else {
                families[families.count - 1].append(member)
            }
        }
        return families.map(ThreadFamily.init)
    }

    /// The families drawn: in the desktop's order under All, the most
    /// pressing first under Needs you, where the order holds within each
    /// level. The open thread's family is always drawn.
    public static func arrange(
        _ families: [ThreadFamily], focus: ThreadFocus, unfolded: Bool, settledBefore: Date?, selected: String? = nil
    ) -> ArrangedFamilies {
        var ranked = families.enumerated().map { (index: $0.offset, family: $0.element, urgency: $0.element.urgency) }
        if focus != .all {
            ranked.sort { $0.urgency != $1.urgency ? $0.urgency < $1.urgency : $0.index < $1.index }
        }
        // A quiet thread used within the hour stays in the list.
        func folds(_ entry: (index: Int, family: ThreadFamily, urgency: Urgency)) -> Bool {
            entry.urgency == .quiet && !entry.family.used(since: settledBefore)
        }
        let quiet = ranked.filter(folds).count
        // A group of nothing but quiet threads stays open: folding it would leave it empty.
        let folded = !unfolded && quiet > foldAfter && quiet < ranked.count
        let shown = ranked.filter { entry in
            let drawn = focus == .needsYou ? entry.urgency <= .failed : !(folded && folds(entry))
            return drawn || entry.family.holds(selected)
        }
        return ArrangedFamilies(shown: shown.map(\.family), quiet: quiet, folded: focus != .needsYou && folded)
    }

    /// How many families wait on the user: what the Needs you switch counts.
    public static func needsCount(_ families: [ThreadFamily]) -> Int {
        families.filter { $0.urgency <= .failed }.count
    }
}
