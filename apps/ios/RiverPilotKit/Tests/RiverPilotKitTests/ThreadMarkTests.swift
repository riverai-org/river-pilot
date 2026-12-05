import Foundation
import Testing

@testable import RiverPilotKit

struct ThreadMarkTests {
    @Test func everyStatusHasItsShape() {
        #expect(ThreadMark(status: .running, unread: false).shape == .arc)
        #expect(ThreadMark(status: .waiting, unread: false).shape == .diamond)
        #expect(ThreadMark(status: .delegating, unread: false).shape == .dashedRing)
        #expect(ThreadMark(status: .idle, unread: true).shape == .dot)
        #expect(ThreadMark(status: .idle, unread: false).shape == .ring)
        #expect(ThreadMark(status: .killed, unread: false).shape == .square)
        #expect(ThreadMark(status: .failed, unread: false).shape == .square)
        #expect(ThreadMark(status: .disconnected, unread: false).shape == .square)
    }

    @Test func aFailedThreadIsNotDrawnAsUnread() {
        let mark = ThreadMark(status: .failed, unread: true)
        #expect(mark.shape == .square)
        #expect(mark.tone == .error)
        #expect(mark.unreadBadge)
        #expect(ThreadMark(status: .killed, unread: false).tone == .subtle, "stopped by the user is not a failure")
    }

    @Test func aPendingRequestOutranksTheStatus() {
        for status in [ThreadStatus.idle, .running, .delegating, .failed] {
            let mark = ThreadMark(status: status, unread: false, needsYou: true)
            #expect(mark.shape == .diamond)
            #expect(mark.tone == .needsYou)
        }
    }

    @Test func compactingReadsAsWorking() {
        #expect(ThreadMark(status: .idle, unread: false, compacting: true).shape == .arc)
    }

    @Test func unreadIsShownOnce() {
        #expect(!ThreadMark(status: .idle, unread: true).unreadBadge, "the dot is the unread mark")
        #expect(!ThreadMark(status: .running, unread: true).unreadBadge, "the arc carries it at its centre")
        #expect(ThreadMark(status: .running, unread: true).unreadCentre)
        #expect(!ThreadMark(status: .running, unread: false).unreadCentre)
        #expect(ThreadMark(status: .waiting, unread: true).unreadBadge)
        #expect(!ThreadMark(status: .waiting, unread: false).unreadBadge)
    }

    @Test func aRowTakesNeedsYouFromItsPendingItems() throws {
        let snapshot = try Fixtures.snapshot()
        let host = HostState(
            id: Fixtures.mac, name: "Mac", online: true, lastSeen: Date(), snapshot: snapshot,
            warps: snapshot.warps ?? [], questionBatches: true, error: nil, syncGeneration: 1)
        let sections = ThreadGrouping.byWarp(hosts: [host])
        let rows = sections.flatMap(\.rows)
        for row in rows where row.attention == .waiting {
            #expect(row.mark.shape == .diamond)
        }
        #expect(rows.contains { $0.mark.shape == .diamond })
    }
}
