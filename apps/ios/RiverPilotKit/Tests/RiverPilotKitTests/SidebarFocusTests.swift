import Foundation
import Testing

@testable import RiverPilotKit

/// The desktop's `tests/sidebar-focus.test.ts`, case for case where the
/// phone has the state.
struct SidebarFocusTests {
    private func row(_ id: String, _ status: ThreadStatus = .idle, unread: Bool = false, parent: String? = nil, waiting: Bool = false, lastUsed: Date? = nil) -> ThreadRow {
        let thread = RiverPilotThread(
            id: id, title: id, lastUsedAt: lastUsed.map { $0.ISO8601Format() }, status: status, unread: unread, parent: parent)
        let attention: Attention = waiting || status == .waiting ? .waiting : status.isBusy ? .running : unread ? .unread : .idle
        return ThreadRow(hostId: "h", hostName: "Mac", hostOnline: true, thread: thread, attention: attention)
    }

    private func families(_ rows: [ThreadRow]) -> [ThreadFamily] { SidebarFocus.families(rows) }
    private func ids(_ families: [ThreadFamily]) -> [String] { families.map(\.root.thread.id) }

    @Test func ranksAThreadByWhatItAsksOfTheUser() {
        #expect(Urgency(row("a", .waiting)) == .needsYou)
        #expect(Urgency(row("a", waiting: true)) == .needsYou)
        #expect(Urgency(row("a", .failed)) == .failed)
        #expect(Urgency(row("a", .disconnected)) == .failed)
        #expect(Urgency(row("a", unread: true)) == .unread)
        #expect(Urgency(row("a", .running)) == .working)
        #expect(Urgency(row("a", .killed)) == .pending)
        #expect(Urgency(row("a")) == .quiet)
    }

    @Test func splitsRowsIntoFamiliesWithTheirDepth() {
        let split = families([row("p"), row("c", parent: "p"), row("g", parent: "c"), row("q"), row("orphan", parent: "gone")])
        #expect(ids(split) == ["p", "q", "orphan"])
        #expect(split[0].members.map(\.depth) == [0, 1, 2])
    }

    @Test func putsTheMostPressingFamiliesFirstAndKeepsTheGivenOrderWithinALevel() {
        let rows = [row("quiet-1"), row("working", .running), row("quiet-2"), row("parent"), row("child", .waiting, parent: "parent"), row("failed", .failed)]
        let arranged = SidebarFocus.arrange(families(rows), focus: .needsYou, unfolded: true, settledBefore: nil)
        #expect(ids(arranged.shown) == ["parent", "failed"])
    }

    @Test func keepsTheGivenOrderUnderAll() {
        let rows = [row("quiet"), row("working", .running), row("waiting", .waiting)]
        #expect(ids(SidebarFocus.arrange(families(rows), focus: .all, unfolded: false, settledBefore: nil).shown) == ["quiet", "working", "waiting"])
    }

    @Test func foldsQuietThreadsOnlyOnceAGroupHasMoreThanAFew() {
        let few = (0..<SidebarFocus.foldAfter).map { row("q\($0)") }
        #expect(!SidebarFocus.arrange(families(few), focus: .all, unfolded: false, settledBefore: nil).folded)
        let many = few + [row("one-more"), row("working", .running)]
        let folded = SidebarFocus.arrange(families(many), focus: .all, unfolded: false, settledBefore: nil)
        #expect(folded.folded)
        #expect(folded.quiet == SidebarFocus.foldAfter + 1)
        #expect(ids(folded.shown) == ["working"])
        #expect(SidebarFocus.arrange(families(many), focus: .all, unfolded: true, settledBefore: nil).shown.count == many.count)
    }

    @Test func keepsAQuietThreadUsedWithinTheHourInTheList() {
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        let old = (0...SidebarFocus.foldAfter).map { row("old\($0)", lastUsed: now.addingTimeInterval(-90 * 60)) }
        let rows = old + [row("recent", lastUsed: now.addingTimeInterval(-5 * 60)), row("working", .running)]
        let arranged = SidebarFocus.arrange(families(rows), focus: .all, unfolded: false, settledBefore: now.addingTimeInterval(-SidebarFocus.foldIdle))
        #expect(arranged.folded)
        #expect(arranged.quiet == SidebarFocus.foldAfter + 1)
        #expect(ids(arranged.shown) == ["recent", "working"])
    }

    @Test func leavesAGroupOfNothingButQuietThreadsOpen() {
        let quiet = (0..<(SidebarFocus.foldAfter + 3)).map { row("q\($0)") }
        let arranged = SidebarFocus.arrange(families(quiet), focus: .all, unfolded: false, settledBefore: nil)
        #expect(!arranged.folded)
        #expect(arranged.shown.count == quiet.count)
    }

    @Test func keepsTheOpenThreadInViewWhateverIsFoldedOrFiltered() {
        let many = (0..<(SidebarFocus.foldAfter + 2)).map { row("q\($0)") } + [row("working", .running)]
        #expect(ids(SidebarFocus.arrange(families(many), focus: .all, unfolded: false, settledBefore: nil, selected: "q3").shown) == ["q3", "working"])
        #expect(ids(SidebarFocus.arrange(families(many), focus: .needsYou, unfolded: false, settledBefore: nil, selected: "q3").shown) == ["q3"])
    }

    @Test func showsOnlyWhatWaitsOnTheUserUnderNeedsYou() {
        let rows = [row("quiet"), row("working", .running), row("asking", .waiting), row("failed", .failed)]
        let needs = SidebarFocus.arrange(families(rows), focus: .needsYou, unfolded: false, settledBefore: nil)
        #expect(ids(needs.shown) == ["asking", "failed"])
        #expect(!needs.folded)
    }

    @Test func countsTheFamiliesThatWaitOnTheUser() {
        let rows = [row("quiet"), row("working", .running), row("asking", .waiting), row("parent"), row("child", .failed, parent: "parent")]
        #expect(SidebarFocus.needsCount(families(rows)) == 2)
    }
}
