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

    private func rows(_ snapshot: Snapshot, online: Bool = true) -> [ThreadRow] {
        let host = HostState(id: "host", name: "Computer", online: online, lastSeen: Date(), snapshot: snapshot)
        return ThreadGrouping.byWarp(hosts: [host]).flatMap(\.rows)
    }

    @Test func approvalNeedsAttentionWithoutReplacingTheTurn() throws {
        for status in [ThreadStatus.idle, .running, .delegating, .waiting, .failed, .disconnected, .killed] {
            let thread = RiverPilotThread(id: "t", title: "Build", status: status, unread: true)
            let approval = Item(id: "a", threadId: "t", kind: .approval, text: "", state: .pending)
            let row = try #require(rows(Snapshot(threads: [thread], items: [approval, approval])).first)
            #expect(row.attention == .waiting, "the request still counts for Needs you")
            #expect(row.mark == ThreadMark(status: status, unread: true))
            #expect(row.requestCount == 1)
            #expect(ThreadMark(thread, alerts: 1).state == (status == .idle ? .waiting : row.mark.state))
            #expect(FleetThread(hostId: "host", hostName: "Computer", thread: thread, requests: [approval]).mark == row.mark)
        }
    }

    @Test func onlyARunningTurnSpins() throws {
        let thread = RiverPilotThread(id: "t", title: "Build", compacting: true)
        let row = try #require(rows(Snapshot(threads: [thread])).first)
        #expect(row.mark.shape == .ring)
    }

    @Test func unreadIsShownOnce() {
        #expect(!ThreadMark(status: .idle, unread: true).unreadBadge, "the dot is the unread mark")
        #expect(!ThreadMark(status: .running, unread: true).unreadBadge, "the arc carries it at its centre")
        #expect(ThreadMark(status: .running, unread: true).unreadCentre)
        #expect(!ThreadMark(status: .running, unread: false).unreadCentre)
        #expect(ThreadMark(status: .waiting, unread: true).unreadBadge)
        #expect(!ThreadMark(status: .waiting, unread: false).unreadBadge)
    }

    private let fields = #""id":"t","title":"Build","placement":"active","status":"idle","unread":false"#

    @Test func ownerAndCompactIndicatorsChangeTheMarkWithoutChangingStatus() throws {
        let old = try JSONDecoder().decode(RiverPilotThread.self, from: Data("{\(fields),\"cwd\":\"\",\"model\":\"\",\"sidebarPending\":true}".utf8))
        #expect(old.indicator == nil)
        #expect(rows(Snapshot(threads: [old])).first?.mark.shape == .ring)
        for extra in [
            #""indicator":{"sleepUntil":"2030-06-01T12:00:00Z"}"#,
            #""indicator":{"sleepUntil":"2030-06-01T12:00:00Z","persistent":true,"tick":true}"#,
            #""indicator":{"openTask":true}"#,
            #""indicator":{"openTask":true,"waitingFor":{"prs":[35880]}}"#,
            #""parent":"root","delegation":"result_ready","indicator":{"acknowledged":false}"#,
        ] {
            let owner = try JSONDecoder().decode(RiverPilotThread.self, from: Data("{\(fields),\"cwd\":\"\",\"model\":\"\",\(extra)}".utf8))
            let compact = try JSONDecoder().decode(SidebarThread.self, from: Data("{\(fields),\"host\":\"other\",\(extra)}".utf8))
            let mark = try #require(rows(Snapshot(threads: [owner])).first?.mark)
            #expect(mark.shape == .dashedRing)
            #expect(rows(Snapshot(sidebarThreads: [compact])).first?.mark == mark)
        }
        let compact = try JSONDecoder().decode(SidebarThread.self, from: Data("""
            {\(fields),"host":"other","delegate":true,"indicator":{"privateThread":true,"published":true}}
            """.utf8))
        #expect(compact.thread.delegate == true)
        #expect(compact.thread.indicator?.privateThread == true)
        #expect(compact.thread.indicator?.published == true)
        #expect(SidebarThread(thread: compact.thread, host: compact.host).indicator == compact.indicator)
    }

    @Test func sleepAndTicksPrecedeAlertsButPendingSleepDoesNot() {
        let wake = "2030-06-01T12:00:00Z"
        var thread = RiverPilotThread(id: "t", title: "Build", unread: true)
        thread.indicator = ThreadIndicator(sleepUntil: wake)
        #expect(ThreadMark(thread, alerts: 1).state == .sleeping)
        thread.status = .running
        #expect(ThreadMark(thread).state == .sleeping)
        #expect(ThreadMark(thread, silent: true).state == .silent)
        thread.indicator?.pending = true
        #expect(ThreadMark(thread).state == .running)
        thread.indicator = ThreadIndicator(sleepUntil: wake, tick: true, persistent: true, queuePaused: true)
        let armed = ThreadMark(thread, silent: true)
        #expect(armed.state == .armed && armed.shape == .dashedRing && armed.tone == .muted && armed.unreadBadge)
        thread.status = .failed
        thread.indicator?.cooldown = true
        #expect(ThreadMark(thread).state == .cooldown)
        thread.status = .idle
        thread.indicator?.pending = true
        #expect(ThreadMark(thread, alerts: 1).state == .waiting)
        thread.indicator?.sleepUntil = nil
        let paused = ThreadMark(thread, alerts: 1)
        #expect(paused.state == .paused && paused.shape == .square && paused.tone == .subtle)
        thread.status = .running
        thread.indicator = ThreadIndicator(reminderAt: wake)
        #expect(rows(Snapshot(threads: [thread]), online: false).first?.mark.state == .running)
    }

    @Test func cachedTurnsKeepUnreadButDoNotLookLive() {
        var thread = RiverPilotThread(id: "t", title: "Build", status: .running, unread: true)
        let cached = ThreadMark(thread, live: false)
        #expect(cached.state == .cached && cached.shape == .ring && cached.unreadBadge)
        #expect(ThreadMark(thread, silent: true, live: false).state == .silent)
        thread.status = .delegating
        #expect(ThreadMark(thread, live: false).shape == .ring)
        #expect(ThreadMark(thread, children: .blocked, live: false).state == .blocked)
        #expect(ThreadMark(thread, children: .ready, live: false).state == .ready)
        thread.status = .idle
        #expect(ThreadMark(thread, children: .working, live: false).shape == .ring)
        thread.status = .failed
        #expect(ThreadMark(thread, live: false).state == .failed)
    }

    @Test func workLeftIsMutedAndYieldsToEveryFinerState() {
        var thread = RiverPilotThread(id: "t", title: "Build", unread: true)
        // `openTask` comes along for apps from before `waitingFor`.
        thread.indicator = ThreadIndicator(hasDraft: true, openTask: true, waitingFor: WaitingFor(prs: [35880]))
        let mark = ThreadMark(thread)
        #expect(mark.state == .workLeft && mark.shape == .dashedRing && mark.tone == .muted && mark.unreadBadge)
        #expect(ThreadMark(thread, alerts: 1).state == .waiting)
        #expect(ThreadMark(thread, children: .blocked).state == .blocked)
        #expect(ThreadMark(thread, children: .ready).state == .ready)
        thread.status = .running
        #expect(ThreadMark(thread).state == .running)
        thread.status = .idle
        thread.indicator?.waitingFor = nil
        #expect(ThreadMark(thread).state == .openTask)
    }

    @Test func idlePriorityIsAlertTaskWorkReviewUnreadDraftQuiet() {
        var child = RiverPilotThread(id: "t", title: "Build", unread: true, parent: "root")
        child.delegation = "result_ready"
        child.indicator = ThreadIndicator(hasDraft: true, openTask: true, acknowledged: false)
        #expect(ThreadMark(child, alerts: 1, children: .blocked).state == .waiting)
        let open = ThreadMark(child, children: .blocked)
        #expect(open.state == .openTask && open.tone == .needsYou && open.shape == .dashedRing)
        child.indicator?.openTask = nil
        #expect(ThreadMark(child, children: .blocked).state == .blocked)
        #expect(ThreadMark(child, children: .working).state == .delegating)
        #expect(ThreadMark(child, children: .ready).state == .ready)
        #expect(ThreadMark(child).state == .review)
        child.indicator?.acknowledged = true
        #expect(ThreadMark(child).state == .unread)
        child.unread = false
        #expect(ThreadMark(child).state == .idle)
        child.parent = nil
        #expect(ThreadMark(child).state == .draft)
        child.role = ThreadRole(kind: "reviewer", author: "root")
        #expect(ThreadMark(child).state == .idle)
    }

    @Test func cachedChildrenDoNotMakeLiveParentsLookBusy() {
        let parent = RiverPilotThread(id: "root", title: "Build")
        let owner = HostState(id: "a", name: "First", online: true, lastSeen: Date(), snapshot: Snapshot(threads: [parent]))
        let key = ThreadKey(host: owner.id, thread: parent.id)
        for status in [ThreadStatus.running, .waiting] {
            let child = RiverPilotThread(id: "child", title: "Child", status: status, parent: parent.id)
            var peer = HostState(id: "b", name: "Second", online: true, lastSeen: Date(), snapshot: Snapshot(threads: [child]))
            let hosts = [owner, peer]
            let live: Set<String> = [owner.id]
            let expected: ChildWork? = status == .running ? nil : .blocked
            #expect(ThreadGrouping.familyRow(for: key, hosts: hosts, orderingHost: nil, preferredOrderingHost: nil)?.childWork == (status == .running ? .working : .blocked))
            #expect(ThreadGrouping.familyRow(for: key, hosts: hosts, orderingHost: nil, preferredOrderingHost: nil, liveHosts: live)?.childWork == expected)
            #expect(Fleet.threads(hosts: hosts, liveHosts: live).first { $0.key == key }?.childWork == expected)
            peer.hubCopy = true
            #expect(ThreadGrouping.byWarp(hosts: [owner, peer]).first?.rows.first?.childWork == expected)
        }
    }

    @Test func aSearchResultOutsideTheSelectedSidebarKeepsItsOwnFamilyStatus() throws {
        let parent = RiverPilotThread(id: "t", title: "Build")
        let selected = HostState(id: "first", name: "First", online: true, lastSeen: Date(), snapshot: Snapshot(threads: [parent]))
        let key = ThreadKey(host: "second", thread: parent.id)
        for status in [ThreadStatus.running, .waiting] {
            let child = RiverPilotThread(id: "child", title: "Child", status: status, parent: parent.id)
            let other = HostState(id: key.host, name: "Second", online: true, lastSeen: Date(), snapshot: Snapshot(threads: [parent, child]))
            let hosts = [selected, other]
            let result = try #require(Fleet.threads(hosts: hosts, orderingHost: selected.id).first { $0.key == key })
            #expect(result.mark.state == (status == .running ? .delegating : .blocked))
            let header = ThreadGrouping.familyRow(for: key, hosts: hosts, orderingHost: selected.id, preferredOrderingHost: nil)
            #expect(header?.mark == result.mark)
            #expect(ThreadGrouping.byWarp(hosts: hosts, orderingHost: selected.id).first?.rows.first?.mark.state == .idle)
        }
    }

    @Test func resolvedDescendantsIncludeReviewersButNotFinishedWorkOrTeamConversations() {
        let root = RiverPilotThread(id: "root", title: "Parent")
        var child = RiverPilotThread(id: "child", title: "Child", parent: root.id)
        child.delegation = "result_ready"
        var reviewer = RiverPilotThread(id: "review", title: "Review")
        reviewer.role = ThreadRole(kind: "reviewer", author: child.id)
        let busy = RiverPilotThread(id: "busy", title: "Working", status: .running, parent: root.id)
        func parent(_ descendants: RiverPilotThread...) -> ThreadMark.State? {
            rows(Snapshot(threads: [root] + descendants)).first { $0.thread.id == root.id }?.mark.state
        }
        #expect(parent(child, reviewer) == .idle)
        #expect(ThreadMark(child).state == .idle)
        child.indicator = ThreadIndicator(acknowledged: false)
        #expect(parent(child, reviewer) == .ready)
        reviewer.status = .running
        #expect(parent(child, reviewer) == .delegating)
        reviewer.status = .waiting
        #expect(parent(child, busy, reviewer) == .blocked)
        child.indicator = ThreadIndicator(acknowledged: true)
        #expect(parent(child) == .delegating)
        child.delegation = nil
        child.indicator = ThreadIndicator(conversation: true)
        #expect(parent(child) == .idle)
        child.indicator?.conversation = false
        #expect(parent(child) == .ready)
        child.indicator = nil
        #expect(parent(child) == .idle)
        child.delegation = "finished"
        #expect(parent(child, reviewer) == .blocked)
        // A child reviewer counts as any child: still working, or awaiting acceptance.
        var childReviewer = RiverPilotThread(id: "child-review", title: "Review", parent: root.id)
        childReviewer.role = ThreadRole(kind: "reviewer", author: root.id)
        childReviewer.delegation = "working"
        #expect(parent(childReviewer) == .delegating)
        childReviewer.delegation = "result_ready"
        childReviewer.indicator = ThreadIndicator(acknowledged: false)
        #expect(parent(childReviewer) == .ready)
        var finishedReviewer = RiverPilotThread(id: "finished-review", title: "Review", status: .killed, parent: root.id)
        finishedReviewer.role = ThreadRole(kind: "reviewer", author: root.id)
        finishedReviewer.delegation = "finished"
        #expect(parent(finishedReviewer) == .idle)
        finishedReviewer.status = .failed
        #expect(parent(finishedReviewer) == .idle)
        let retiredParent = RiverPilotThread(id: "retired-root", title: "Parent", placement: .retired)
        var retiredReviewer = RiverPilotThread(id: "retired-review", title: "Review", placement: .retired, status: .killed, parent: retiredParent.id)
        retiredReviewer.role = ThreadRole(kind: "reviewer", author: retiredParent.id)
        let retiredHost = HostState(id: "host", name: "Computer", online: true, lastSeen: Date(), snapshot: Snapshot(threads: [retiredParent, retiredReviewer]))
        let retiredRow = ThreadGrouping.byWarp(hosts: [retiredHost], orderingHost: "host", placement: .retired)
            .flatMap(\.rows).first { $0.thread.id == retiredParent.id }
        #expect(retiredRow?.mark.state == .idle)
        reviewer.status = .idle
        #expect(parent(child, reviewer) == .idle)
    }
}
