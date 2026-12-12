import Foundation
import Testing

@testable import RiverPilotKit

struct UnifiedSidebarTests {
    private let macId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
    private let vmId = "b38929d5-fe84-478d-b119-971680a759c5"
    private let remoteId = "c49a30e6-0f95-489e-c22a-082791b860d6"

    @Test func unifiedDedupsOnOwnerAndThreadIdPreferringOwningSnapshotAndPreservingCrossHostSameId() {
        let sharedWarp = Warp(id: "warp-1", name: "Shipping", color: 2)
        let vmOnlyWarp = Warp(id: "warp-vm", name: "VM Builds", color: 4)
        let mac = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(timeIntervalSince1970: 100),
            snapshot: Snapshot(
                threads: [
                    RiverPilotThread(id: "t-mac", title: "Mac task", position: 0, warp: "warp-1"),
                    RiverPilotThread(id: "same-id", title: "Shared ID on Mac", position: 2, warp: "warp-1"),
                    RiverPilotThread(id: "child-mac", title: "Child of Mac shared", position: 3, warp: "warp-1", parent: "same-id"),
                ],
                warps: [sharedWarp],
                capabilities: Capabilities(sidebarOrder: true, warpEdits: true),
                sidebarThreads: [
                    SidebarThread(thread: RiverPilotThread(id: "t-mac", title: "Mac task", position: 0, warp: "warp-1"), host: macId),
                    SidebarThread(thread: RiverPilotThread(id: "t-vm", title: "Stale VM title", position: 1, status: .idle, unread: false, warp: "warp-1"), host: vmId),
                    SidebarThread(thread: RiverPilotThread(id: "t-retired", title: "Ghost retired", position: 4), host: vmId),
                    SidebarThread(thread: RiverPilotThread(id: "same-id", title: "Shared ID on Mac", position: 2, warp: "warp-1"), host: macId),
                    SidebarThread(thread: RiverPilotThread(id: "child-mac", title: "Child of Mac shared", position: 3, warp: "warp-1", parent: "same-id"), host: macId),
                ]),
            warps: [sharedWarp], questionBatches: true, error: nil, syncGeneration: 1)
        var vmSnapshot = Snapshot(
            threads: [
                RiverPilotThread(
                    id: "t-vm", title: "Live VM title", position: 0, lastUsedAt: "2026-12-12T10:00:00Z",
                    status: .running, unread: true, warp: "warp-1"),
                RiverPilotThread(id: "same-id", title: "Shared ID on VM", position: 1, warp: "warp-1"),
                RiverPilotThread(id: "t-vm-only", title: "VM private warp task", position: 2, warp: "warp-vm"),
            ],
            alerts: ["t-vm": 1],
            warps: [sharedWarp, vmOnlyWarp],
            capabilities: Capabilities(sidebarOrder: true, warpEdits: true))
        vmSnapshot.retiredTitles = ["t-retired": "Ghost retired"]
        let vm = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: Date(timeIntervalSince1970: 200),
            snapshot: vmSnapshot, warps: [sharedWarp, vmOnlyWarp], questionBatches: true, error: nil, syncGeneration: 1)

        let sections = ThreadGrouping.byWarp(
            hosts: [vm, mac], orderingHost: ThreadGrouping.allHosts, placement: .active, preferredOrderingHost: macId)

        #expect(sections.map(\.title) == ["Shipping", "VM Builds"])
        #expect(sections[0].hostId == macId)
        #expect(sections[1].hostId == vmId)

        let shippingRows = sections[0].rows
        #expect(
            shippingRows.map { ThreadKey(host: $0.hostId, thread: $0.thread.id) } == [
                ThreadKey(host: macId, thread: "t-mac"),
                ThreadKey(host: vmId, thread: "t-vm"),
                ThreadKey(host: macId, thread: "same-id"),
                ThreadKey(host: macId, thread: "child-mac"),
                ThreadKey(host: vmId, thread: "same-id"),
            ])
        let liveVm = shippingRows.first { $0.hostId == vmId && $0.thread.id == "t-vm" }
        #expect(liveVm?.thread.title == "Live VM title")
        #expect(liveVm?.thread.status == .running)
        #expect(liveVm?.thread.unread == true)
        #expect(liveVm?.thread.lastUsedAt == "2026-12-12T10:00:00Z")
        #expect(liveVm?.attention == .waiting)
        #expect(liveVm?.hostName == "Build VM")
        #expect(!sections.flatMap(\.rows).contains { $0.thread.id == "t-retired" })

        // SidebarFocus.families nests child-mac under Mac's same-id without colliding with VM's same-id.
        let families = SidebarFocus.families(shippingRows)
        let members = families.flatMap(\.members)
        let depths = Dictionary(uniqueKeysWithValues: members.map { ($0.row.id, $0.depth) })
        #expect(depths["\(macId)/same-id"] == 0)
        #expect(depths["\(macId)/child-mac"] == 1)
        #expect(depths["\(vmId)/same-id"] == 0)

        let filtered = ThreadGrouping.byWarp(hosts: [vm, mac], orderingHost: vmId, placement: .active)
        #expect(filtered.flatMap(\.rows).map(\.thread.id) == ["t-vm", "same-id", "t-vm-only"])
    }

    @Test func hostBadgesUseSanitizedDisplayNamesAndNeverExposeRawUuids() {
        let hub = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(),
            snapshot: Snapshot(sidebarThreads: [
                SidebarThread(thread: RiverPilotThread(id: "t-paired", title: "Offline paired", position: 0), host: vmId, hostName: nil),
                SidebarThread(thread: RiverPilotThread(id: "t-named", title: "Named peer", position: 1), host: "unpaired-1", hostName: "  Lab\u{202E} Box\n"),
                SidebarThread(thread: RiverPilotThread(id: "t-uuid", title: "UUID peer", position: 2), host: remoteId, hostName: remoteId),
            ]),
            warps: [], questionBatches: false, error: nil, syncGeneration: 1)

        let rows = ThreadGrouping.byWarp(
            hosts: [hub], orderingHost: ThreadGrouping.allHosts, placement: .active,
            pairedHostNames: [vmId: "Build VM"]
        ).flatMap(\.rows)

        #expect(rows.first { $0.thread.id == "t-paired" }?.hostName == "Build VM")
        #expect(rows.first { $0.thread.id == "t-named" }?.hostName == "Lab Box")
        #expect(rows.first { $0.thread.id == "t-uuid" }?.hostName == "")
    }

    @Test func stopAllActionEncodingAndReportAggregation() async throws {
        #expect(Action.stopAll.json == ["action": "stop_all", "include_acting": true])
        #expect(Action.resumeAll.json == ["action": "resume_all"])
        let decodedStop = try JSONValue.object(["stopped": 2, "paused": 1]).decode(StoppedAll.self)
        #expect(decodedStop == StoppedAll(stopped: 2, paused: 1, failures: []))
        let decodedResume = try JSONValue.object(["resumed": 1]).decode(ResumedAll.self)
        #expect(decodedResume == ResumedAll(resumed: 1, failures: []))

        let macHost = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(),
            snapshot: Snapshot(threads: [RiverPilotThread(id: "r1", title: "R1", status: .running)]),
            warps: [], questionBatches: true, error: nil, syncGeneration: 1)
        let vmHost = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: Date(),
            snapshot: Snapshot(threads: [RiverPilotThread(id: "r2", title: "R2", status: .running)]),
            warps: [], questionBatches: true, error: nil, syncGeneration: 1)

        #expect(
            StopAllReport.confirmation(hosts: [macHost, vmHost])
                == "Every running turn on all 2 computers stops, and their persistent threads stop ticking. 2 turns are running now. Resume stopped threads brings them back.")
        #expect(
            StopAllReport.stoppedAll(succeeded: 1, result: StoppedAll(stopped: 2, paused: 1, failures: ["Build VM: timed out"]))
                == "Stopped 3 threads. Resume stopped threads brings them back. 1 computer error: Build VM: timed out.")
        #expect(
            StopAllReport.stoppedAll(succeeded: 1, result: StoppedAll(stopped: 0, paused: 0, failures: ["Build VM: timed out"]))
                == "Couldn't confirm Stop all. 1 computer error: Build VM: timed out.")
        #expect(
            StopAllReport.stopped(StoppedAll(stopped: 0, paused: 0, failures: []))
                == "Nothing is running.")
        #expect(
            StopAllReport.resumedAll(succeeded: 1, result: ResumedAll(resumed: 0, failures: ["Build VM: timed out"]))
                == "Couldn't confirm Resume. 1 computer error: Build VM: timed out.")
        #expect(
            StopAllReport.resumed(ResumedAll(resumed: 0, failures: []))
                == "Nothing was stopped by Stop all.")
        #expect(
            StopAllReport.stoppedAll(succeeded: 0, result: StoppedAll(failures: ["Build VM: timed out"]))
                == "Could not stop threads: Build VM: timed out.")
        #expect(
            StopAllReport.resumedAll(succeeded: 0, result: ResumedAll(failures: ["Build VM: timed out"]))
                == "Could not resume threads: Build VM: timed out.")

        // Linked hub + spoke: label names linked peer and counts sum both.
        let linkedMac = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(),
            snapshot: Snapshot(
                threads: [RiverPilotThread(id: "r1", title: "R1", status: .running)],
                sidebarThreads: [
                    SidebarThread(thread: RiverPilotThread(id: "r1", title: "R1", status: .running), host: macId),
                    SidebarThread(thread: RiverPilotThread(id: "r2", title: "R2", status: .running), host: vmId, hostName: "Build VM"),
                ]),
            warps: [], questionBatches: true, error: nil, syncGeneration: 1)
        let pool = [linkedMac, vmHost]
        #expect(StopAllReport.pickerLabel(host: linkedMac, allHosts: pool) == "Studio Mac (+ Build VM)")
        #expect(StopAllReport.pickerLabel(host: vmHost, allHosts: pool) == "Build VM")
        #expect(StopAllReport.counts(for: [linkedMac], allHosts: pool) == (running: 2, queued: 0))

        // Structural UUID classification (zero English-word matching, zero cross-route suppression):
        // known host IDs -> host-unreachable; unknown UUID -> "A thread".
        let threadUuid = "11111111-2222-4333-8444-555555555555"
        let unnamedLinkedPeerUuid = "99999999-8888-4777-8666-555555555555"
        var hubWithUnnamedPeer = linkedMac
        hubWithUnnamedPeer.snapshot?.sidebarThreads?.append(
            SidebarThread(thread: RiverPilotThread(id: "r3", title: "Remote"), host: unnamedLinkedPeerUuid))
        let sanitized = StopAllReport.stopped(
            StoppedAll(
                stopped: 1, paused: 0,
                failures: [
                    "\(vmId): transport dropped",
                    "\(unnamedLinkedPeerUuid): transport dropped",
                    "\(threadUuid): kill timed out",
                ]),
            hosts: [hubWithUnnamedPeer, vmHost])
        #expect(
            sanitized
                == "Stopped 1 thread. Resume stopped threads brings them back. 2 computer errors: Build VM: transport dropped; Another computer: transport dropped. 1 thread error: A thread: kill timed out.")
        #expect(!sanitized.contains(vmId) && !sanitized.contains(threadUuid) && !sanitized.contains(unnamedLinkedPeerUuid))

        // Two hosts sharing the same display name never suppress or collapse each other's failures.
        let laptop1 = HostState(id: "10000000-0000-4000-8000-000000000001", name: "Work Laptop", online: true, lastSeen: Date(), snapshot: nil, warps: [], questionBatches: false, error: nil, syncGeneration: 1)
        let laptop2 = HostState(id: "20000000-0000-4000-8000-000000000002", name: "Work Laptop", online: true, lastSeen: Date(), snapshot: nil, warps: [], questionBatches: false, error: nil, syncGeneration: 1)
        let sameNameReport = StopAllReport.stoppedAll(
            succeeded: 1,
            result: StoppedAll(stopped: 1, paused: 0, failures: ["Work Laptop: peer offline", "Work Laptop: timed out"]),
            hosts: [laptop1, laptop2])
        #expect(
            sameNameReport
                == "Stopped 1 thread. Resume stopped threads brings them back. 2 computer errors: Work Laptop: peer offline; Work Laptop: timed out.")
    }

    @Test func looseChildOfWarpedParentDoesNotDragFollowingLooseRootsIntoWarp() {
        let warp = Warp(id: "w1", name: "Release", color: 1)
        let hub = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(),
            snapshot: Snapshot(
                threads: [
                    RiverPilotThread(id: "parent-w", title: "Warped parent", position: 0, warp: "w1"),
                    RiverPilotThread(id: "child-loose", title: "Loose child", position: 1, warp: nil, parent: "parent-w"),
                    RiverPilotThread(id: "unrelated-loose", title: "Unrelated loose root", position: 2, warp: nil, parent: nil),
                ],
                warps: [warp]),
            warps: [warp], questionBatches: true, error: nil, syncGeneration: 1)

        for ordering in [ThreadGrouping.allHosts, macId] {
            let sections = ThreadGrouping.byWarp(hosts: [hub], orderingHost: ordering, placement: .active)
            #expect(sections.map(\.title) == ["Release", "Threads"])
            #expect(sections[0].rows.map(\.thread.id) == ["parent-w", "child-loose"])
            #expect(sections[1].rows.map(\.thread.id) == ["unrelated-loose"])
        }
    }

    @Test func sameBareThreadIdFromTwoHostsInsideSingleHubSidebarThreadsBothSurvive() {
        let hub = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(),
            snapshot: Snapshot(sidebarThreads: [
                SidebarThread(thread: RiverPilotThread(id: "same-id", title: "Hub copy", position: 0), host: macId),
                SidebarThread(thread: RiverPilotThread(id: "same-id", title: "VM copy", position: 1, status: .running, unread: true), host: vmId, hostName: "Build VM"),
                SidebarThread(thread: RiverPilotThread(id: "vm-child", title: "Child on VM", position: 2, parent: "same-id"), host: vmId, hostName: "Build VM"),
            ]),
            warps: [], questionBatches: false, error: nil, syncGeneration: 1)

        let rows = ThreadGrouping.byWarp(hosts: [hub], orderingHost: ThreadGrouping.allHosts, placement: .active).flatMap(\.rows)
        #expect(
            rows.map { ThreadKey(host: $0.hostId, thread: $0.thread.id) } == [
                ThreadKey(host: macId, thread: "same-id"),
                ThreadKey(host: vmId, thread: "same-id"),
                ThreadKey(host: vmId, thread: "vm-child"),
            ])
        #expect(rows[0].hostName == "Studio Mac")
        #expect(rows[1].hostName == "Build VM")
        let depths = Dictionary(uniqueKeysWithValues: SidebarFocus.families(rows).flatMap(\.members).map { ($0.row.id, $0.depth) })
        #expect(depths["\(macId)/same-id"] == 0)
        #expect(depths["\(vmId)/same-id"] == 0)
        #expect(depths["\(vmId)/vm-child"] == 1)
    }

    @Test func crossHostDelegatedFamiliesNestOrderAndFoldWhileAmbiguousIdsNeverCrossWire() {
        let warp = Warp(id: "w1", name: "Release", color: 1)
        let mac = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(timeIntervalSince1970: 100),
            snapshot: Snapshot(
                threads: [
                    RiverPilotThread(id: "p-mac", title: "Quiet Mac parent", position: 0, status: .idle, warp: "w1"),
                    // Hub child whose parent lives on the remote VM (arrives before VM).
                    RiverPilotThread(id: "c-mac", title: "Mac child of VM", position: 1, status: .idle, warp: nil, parent: "p-vm"),
                    RiverPilotThread(id: "dup", title: "Mac dup", position: 2, warp: "w1"),
                    RiverPilotThread(id: "dup-mac-child", title: "Mac dup child", position: 3, warp: "w1", parent: "dup"),
                ],
                warps: [warp]),
            warps: [warp], questionBatches: true, error: nil, syncGeneration: 1)
        let vm = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: Date(timeIntervalSince1970: 200),
            snapshot: Snapshot(
                threads: [
                    // Remote child waiting on the user under Mac's quiet warped parent.
                    RiverPilotThread(id: "c-vm", title: "VM child waiting", position: 0, status: .waiting, warp: nil, parent: "p-mac"),
                    // Remote loose parent whose child lives on Mac.
                    RiverPilotThread(id: "p-vm", title: "VM loose parent", position: 1, warp: nil),
                    RiverPilotThread(id: "dup", title: "VM dup", position: 2, warp: "w1"),
                ],
                warps: [warp]),
            warps: [warp], questionBatches: true, error: nil, syncGeneration: 1)
        let remote = HostState(
            id: remoteId, name: "Remote Box", online: true, lastSeen: Date(timeIntervalSince1970: 300),
            snapshot: Snapshot(
                threads: [
                    // Ambiguous parent "dup" exists on both Mac and VM: must never cross-wire.
                    RiverPilotThread(id: "dup-orphan", title: "Orphan referencing dup", position: 0, warp: "w1", parent: "dup"),
                ],
                warps: [warp]),
            warps: [warp], questionBatches: true, error: nil, syncGeneration: 1)

        let sections = ThreadGrouping.byWarp(
            hosts: [vm, remote, mac], orderingHost: ThreadGrouping.allHosts, placement: .active, preferredOrderingHost: macId)
        #expect(sections.map(\.title) == ["Release", "Threads"])

        let releaseRows = sections[0].rows
        #expect(
            releaseRows.map(\.key) == [
                ThreadKey(host: macId, thread: "p-mac"),
                ThreadKey(host: vmId, thread: "c-vm"),
                ThreadKey(host: macId, thread: "dup"),
                ThreadKey(host: macId, thread: "dup-mac-child"),
                ThreadKey(host: vmId, thread: "dup"),
                ThreadKey(host: remoteId, thread: "dup-orphan"),
            ])
        let releaseFamilies = SidebarFocus.families(releaseRows)
        let releaseDepths = Dictionary(uniqueKeysWithValues: releaseFamilies.flatMap(\.members).map { ($0.row.key, $0.depth) })
        #expect(releaseDepths[ThreadKey(host: macId, thread: "p-mac")] == 0)
        #expect(releaseDepths[ThreadKey(host: vmId, thread: "c-vm")] == 1)
        #expect(releaseDepths[ThreadKey(host: macId, thread: "dup")] == 0)
        #expect(releaseDepths[ThreadKey(host: macId, thread: "dup-mac-child")] == 1)
        #expect(releaseDepths[ThreadKey(host: vmId, thread: "dup")] == 0)
        #expect(releaseDepths[ThreadKey(host: remoteId, thread: "dup-orphan")] == 0)

        // Needs You preserves the quiet cross-host parent alongside its waiting remote child.
        let needsArranged = SidebarFocus.arrange(releaseFamilies, focus: .needsYou, unfolded: false, settledBefore: nil)
        #expect(needsArranged.shown.count == 1)
        #expect(needsArranged.shown[0].members.map(\.row.key) == [ThreadKey(host: macId, thread: "p-mac"), ThreadKey(host: vmId, thread: "c-vm")])
        #expect(needsArranged.shown[0].members.map(\.depth) == [0, 1])

        // Loose section orders remote parent [p-vm] ahead of hub child [c-mac] at depth 1.
        let looseRows = sections[1].rows
        #expect(looseRows.map(\.key) == [ThreadKey(host: vmId, thread: "p-vm"), ThreadKey(host: macId, thread: "c-mac")])
        let looseFamilies = SidebarFocus.families(looseRows)
        #expect(looseFamilies.count == 1)
        #expect(looseFamilies[0].members.map(\.row.key) == [ThreadKey(host: vmId, thread: "p-vm"), ThreadKey(host: macId, thread: "c-mac")])
        #expect(looseFamilies[0].members.map(\.depth) == [0, 1])
    }

    @Test func authoritativeOwnerClearingWarpAndParentOverridesStaleHubReplica() {
        let warp = Warp(id: "w1", name: "Release", color: 1)
        let mac = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(timeIntervalSince1970: 100),
            snapshot: Snapshot(
                threads: [RiverPilotThread(id: "p-mac", title: "Mac parent", position: 0, warp: "w1")],
                warps: [warp],
                sidebarThreads: [
                    SidebarThread(thread: RiverPilotThread(id: "p-mac", title: "Mac parent", position: 0, warp: "w1"), host: macId),
                    // Stale hub replica still carries warp="w1" and parent="p-mac".
                    SidebarThread(thread: RiverPilotThread(id: "t-vm", title: "Stale VM replica", position: 1, warp: "w1", parent: "p-mac"), host: vmId),
                ]),
            warps: [warp], questionBatches: true, error: nil, syncGeneration: 1)
        let vm = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: Date(timeIntervalSince1970: 200),
            snapshot: Snapshot(
                threads: [
                    // Owner cleared both warp and parent to nil.
                    RiverPilotThread(id: "t-vm", title: "Detached VM thread", position: 0, warp: nil, parent: nil),
                ],
                warps: [warp]),
            warps: [warp], questionBatches: true, error: nil, syncGeneration: 1)

        let sections = ThreadGrouping.byWarp(
            hosts: [vm, mac], orderingHost: ThreadGrouping.allHosts, placement: .active, preferredOrderingHost: macId)
        #expect(sections.map(\.title) == ["Release", "Threads"])
        #expect(sections[0].rows.map(\.thread.id) == ["p-mac"])
        #expect(sections[1].rows.count == 1)
        let detached = sections[1].rows[0]
        #expect(detached.key == ThreadKey(host: vmId, thread: "t-vm"))
        #expect(detached.thread.title == "Detached VM thread")
        #expect(detached.thread.warp == nil)
        #expect(detached.thread.parent == nil)
        #expect(detached.warpName == nil)
    }

    @Test func stalledStopAllRouteTimesOutPromptlyAndStillStopsHealthySecondHost() async {
        actor StallingTransport: RelayTransport {
            let macId: String
            nonisolated let updates = AsyncStream<RelayUpdate> { $0.finish() }
            private var calledList: [(String, String)] = []
            private var stallWaiter: CheckedContinuation<Void, Never>?
            private var stalled = false

            init(macId: String) { self.macId = macId }
            func start() async {}
            func close() async {}
            func reconnectNow() async {}
            func recorded() -> [(String, String)] { calledList }
            func clearRecorded() { calledList.removeAll(); stalled = false }
            func waitUntilStalled() async {
                if stalled { return }
                await withCheckedContinuation { stallWaiter = $0 }
            }

            func call(host: String, _ name: String, args: JSONValue) async throws -> JSONValue {
                let action = args["action"]?["action"]?.stringValue ?? ""
                calledList.append((host, action))
                if host == macId {
                    stalled = true
                    stallWaiter?.resume()
                    stallWaiter = nil
                    try await Task.sleep(for: .seconds(60))
                }
                if action == "stop_all" { return ["stopped": 2, "paused": 0, "failures": []] }
                if action == "resume_all" { return ["resumed": 3, "failures": []] }
                return [:]
            }
        }

        let transport = StallingTransport(macId: macId)
        let store = await MainActor.run { ThreadStore(relay: transport) }
        let macHost = HostState(id: macId, name: "Studio Mac", online: true, lastSeen: Date(), warps: [], syncGeneration: 1)
        let vmHost = HostState(id: vmId, name: "Build VM", online: true, lastSeen: Date(), warps: [], syncGeneration: 1)

        let (stopOk, stopRes) = await store.stopAll(hosts: [macHost, vmHost], perHostTimeout: .milliseconds(50))
        #expect(stopOk == 1)
        #expect(stopRes == StoppedAll(stopped: 2, paused: 0, failures: ["Studio Mac: timed out"]))
        #expect(
            StopAllReport.stoppedAll(succeeded: stopOk, result: stopRes)
                == "Stopped 2 threads. Resume stopped threads brings them back. 1 computer error: Studio Mac: timed out.")
        let stopCalls = await transport.recorded()
        #expect(stopCalls.map(\.0) == [macId, vmId])
        #expect(stopCalls.map(\.1) == ["stop_all", "stop_all"])

        await transport.clearRecorded()
        let (resumeOk, resumeRes) = await store.resumeAll(hosts: [macHost, vmHost], perHostTimeout: .milliseconds(50))
        #expect(resumeOk == 1)
        #expect(resumeRes == ResumedAll(resumed: 3, failures: ["Studio Mac: timed out"]))
        let resumeCalls = await transport.recorded()
        #expect(resumeCalls.map(\.0) == [macId, vmId])
        #expect(resumeCalls.map(\.1) == ["resume_all", "resume_all"])

        // Outer task cancellation cancels promptly without continuing to the second host.
        await transport.clearRecorded()
        let outer = Task { await store.stopAll(hosts: [macHost, vmHost], perHostTimeout: .seconds(60)) }
        await transport.waitUntilStalled()
        outer.cancel()
        let (cancelledOk, cancelledRes) = await outer.value
        #expect(cancelledOk == 0)
        #expect(cancelledRes.failures.isEmpty)
        let cancelCalls = await transport.recorded()
        #expect(cancelCalls.map(\.0) == [macId])
    }

    @Test func ambiguousParentAcrossDifferentWarpsAndPlacementsNeverAttachesInGroupingFamilyOrderOrFamilies() {
        let warpA = Warp(id: "w-a", name: "Warp A", color: 1)
        let warpB = Warp(id: "w-b", name: "Warp B", color: 2)

        // Sub-case A: duplicate parent ID across two different warps (Warp A on Mac, Warp B on VM).
        let macA = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(timeIntervalSince1970: 100),
            snapshot: Snapshot(
                threads: [
                    RiverPilotThread(id: "dup-parent", title: "Mac dup", position: 0, warp: "w-a"),
                    RiverPilotThread(id: "a-other", title: "Mac other", position: 1, warp: "w-a"),
                    RiverPilotThread(id: "a-child", title: "Mac own child", position: 2, warp: "w-a", parent: "dup-parent"),
                ],
                warps: [warpA]),
            warps: [warpA], questionBatches: true, error: nil, syncGeneration: 1)
        let vmB = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: Date(timeIntervalSince1970: 200),
            snapshot: Snapshot(
                threads: [RiverPilotThread(id: "dup-parent", title: "VM dup", position: 0, warp: "w-b")],
                warps: [warpB]),
            warps: [warpB], questionBatches: true, error: nil, syncGeneration: 1)
        let remoteC = HostState(
            id: remoteId, name: "Remote Box", online: true, lastSeen: Date(timeIntervalSince1970: 300),
            snapshot: Snapshot(
                threads: [
                    RiverPilotThread(id: "c-child", title: "Remote child in Warp A", position: 0, status: .waiting, warp: "w-a", parent: "dup-parent"),
                    RiverPilotThread(id: "c-loose", title: "Remote loose child", position: 1, warp: nil, parent: "dup-parent"),
                ],
                warps: [warpA]),
            warps: [warpA], questionBatches: true, error: nil, syncGeneration: 1)

        let sections = ThreadGrouping.byWarp(
            hosts: [vmB, remoteC, macA], orderingHost: ThreadGrouping.allHosts, placement: .active, preferredOrderingHost: macId)
        #expect(sections.map(\.title) == ["Warp A", "Warp B", "Threads"])
        let warpARows = sections[0].rows
        // Same-host a-child attaches under Mac's dup-parent; ambiguous remote c-child does NOT
        // reorder ahead of a-other during familyOrder.
        #expect(
            warpARows.map(\.key) == [
                ThreadKey(host: macId, thread: "dup-parent"),
                ThreadKey(host: macId, thread: "a-child"),
                ThreadKey(host: macId, thread: "a-other"),
                ThreadKey(host: remoteId, thread: "c-child"),
            ])
        #expect(sections[2].rows.map(\.key) == [ThreadKey(host: remoteId, thread: "c-loose")])

        let families = SidebarFocus.families(warpARows)
        let depths = Dictionary(uniqueKeysWithValues: families.flatMap(\.members).map { ($0.row.key, $0.depth) })
        #expect(depths[ThreadKey(host: macId, thread: "dup-parent")] == 0)
        #expect(depths[ThreadKey(host: macId, thread: "a-child")] == 1)
        #expect(depths[ThreadKey(host: macId, thread: "a-other")] == 0)
        #expect(depths[ThreadKey(host: remoteId, thread: "c-child")] == 0)

        // Needs You does NOT drag Host A's quiet dup-parent in alongside ambiguous c-child.
        let needs = SidebarFocus.arrange(families, focus: .needsYou, unfolded: false, settledBefore: nil)
        #expect(needs.shown.count == 1)
        #expect(needs.shown[0].members.map(\.row.key) == [ThreadKey(host: remoteId, thread: "c-child")])
        #expect(needs.shown[0].members.map(\.depth) == [0])

        // Sub-case B: duplicate parent ID across different placements (Active on Mac, Backlog on VM).
        let vmBacklog = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: Date(timeIntervalSince1970: 200),
            snapshot: Snapshot(
                threads: [RiverPilotThread(id: "dup-parent", title: "VM backlog dup", placement: .backlog, position: 0, warp: "w-a")],
                warps: [warpA]),
            warps: [warpA], questionBatches: true, error: nil, syncGeneration: 1)
        let placementSections = ThreadGrouping.byWarp(
            hosts: [vmBacklog, remoteC, macA], orderingHost: ThreadGrouping.allHosts, placement: .active, preferredOrderingHost: macId)
        let activeWarpARows = placementSections.first { $0.warpId == "w-a" }?.rows ?? []
        #expect(
            activeWarpARows.map(\.key) == [
                ThreadKey(host: macId, thread: "dup-parent"),
                ThreadKey(host: macId, thread: "a-child"),
                ThreadKey(host: macId, thread: "a-other"),
                ThreadKey(host: remoteId, thread: "c-child"),
            ])
        let activeFamilies = SidebarFocus.families(activeWarpARows)
        let activeDepths = Dictionary(uniqueKeysWithValues: activeFamilies.flatMap(\.members).map { ($0.row.key, $0.depth) })
        #expect(activeDepths[ThreadKey(host: remoteId, thread: "c-child")] == 0)
        let activeNeeds = SidebarFocus.arrange(activeFamilies, focus: .needsYou, unfolded: false, settledBefore: nil)
        #expect(activeNeeds.shown.flatMap(\.members).map(\.row.key) == [ThreadKey(host: remoteId, thread: "c-child")])
    }

    @Test func proxiedHostStopAllReportOmitsLinkedHostsFromLabelCountsAndConfirmation() {
        let pairedHub = HostState(
            id: macId, name: "Studio Mac", online: true, lastSeen: Date(),
            snapshot: Snapshot(
                threads: [RiverPilotThread(id: "r1", title: "Mac job", status: .running)],
                queued: [QueuedMessage(id: "q1", threadId: "r1", prompt: "queued", state: "queued")],
                sidebarThreads: [
                    SidebarThread(thread: RiverPilotThread(id: "r1", title: "Mac job", status: .running), host: macId),
                    SidebarThread(thread: RiverPilotThread(id: "r2", title: "VM job", status: .running), host: vmId, hostName: "Build VM"),
                ]),
            warps: [], questionBatches: true, error: nil, syncGeneration: 1)
        let proxiedVm = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: Date(),
            snapshot: Snapshot(
                threads: [RiverPilotThread(id: "r2", title: "VM job", status: .running)],
                sidebarThreads: [
                    SidebarThread(thread: RiverPilotThread(id: "r2", title: "VM job", status: .running), host: vmId),
                    SidebarThread(thread: RiverPilotThread(id: "r1", title: "Mac job", status: .running), host: macId, hostName: "Studio Mac"),
                    SidebarThread(thread: RiverPilotThread(id: "r3", title: "Remote job", status: .running), host: remoteId, hostName: "Remote Box"),
                ]),
            warps: [], questionBatches: true, error: nil, syncGeneration: 1)
        let pool = [pairedHub, proxiedVm]
        let direct: Set<String> = [macId]

        #expect(StopAllReport.pickerLabel(host: pairedHub, allHosts: pool, directHostIds: direct) == "Studio Mac (+ Build VM)")
        #expect(StopAllReport.counts(for: [pairedHub], allHosts: pool, directHostIds: direct) == (running: 2, queued: 1))
        #expect(StopAllReport.confirmation(hosts: [pairedHub], allHosts: pool, directHostIds: direct).contains("Studio Mac (+ Build VM) and the hosts linked to it"))

        #expect(StopAllReport.pickerLabel(host: proxiedVm, allHosts: pool, directHostIds: direct) == "Build VM")
        #expect(StopAllReport.counts(for: [proxiedVm], allHosts: pool, directHostIds: direct) == (running: 1, queued: 0))
        let proxiedCopy = StopAllReport.confirmation(hosts: [proxiedVm], allHosts: pool, directHostIds: direct)
        #expect(proxiedCopy == "Every running turn on Build VM stops, and its persistent threads stop ticking. 1 turn is running on Build VM now. Resume stopped threads brings them back.")
        #expect(!proxiedCopy.contains("linked"))

        // Multi-host counts exclude third-hop peers linked only from the proxied peer.
        #expect(StopAllReport.counts(for: pool, allHosts: pool, directHostIds: direct) == (running: 2, queued: 1))
    }
}
