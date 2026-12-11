import Foundation
import RiverPilotKit
import Testing

struct ThreadHostAvailabilityTests {
    private let macId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
    private let vmId = "b38929d5-fe84-478d-b119-971680a759c5"

    private func macWithReplica(hostName: String? = nil) -> HostState {
        let replica = SidebarThread(
            thread: RiverPilotThread(
                id: "t-vm", title: "Ship iOS release", placement: .active, position: 0, status: .running, unread: false),
            host: vmId,
            hostName: hostName)
        return HostState(
            id: macId,
            name: "Studio Mac",
            online: true,
            lastSeen: Date(timeIntervalSince1970: 1_000),
            snapshot: Snapshot(sidebarThreads: [replica]),
            warps: [],
            questionBatches: false,
            error: nil,
            syncGeneration: 1)
    }

    @Test func unpairedHostIsDetectedWhenOnlyOtherComputersArePaired() {
        let hosts = [macWithReplica()]
        #expect(
            ThreadHostAvailability.isUnpairedHost(
                hostId: vmId, hosts: hosts, pairedHostIds: [macId], connection: .open))
        var offlineMac = macWithReplica()
        offlineMac.online = false
        #expect(
            ThreadHostAvailability.isUnpairedHost(
                hostId: vmId, hosts: [offlineMac], pairedHostIds: [macId], connection: .connecting))
        #expect(
            !ThreadHostAvailability.isUnpairedHost(
                hostId: macId, hosts: hosts, pairedHostIds: [macId], connection: .open))
    }

    @Test func pairedHostTemporarilyOfflineOrReconnectingIsNotUnpaired() {
        let hosts = [macWithReplica()]
        #expect(
            !ThreadHostAvailability.isUnpairedHost(
                hostId: vmId, hosts: hosts, pairedHostIds: [macId, vmId], connection: .open))
        let cachedVm = HostState(
            id: vmId, name: "Build VM", online: false, lastSeen: Date(timeIntervalSince1970: 500),
            snapshot: nil, warps: [], questionBatches: false, error: nil, syncGeneration: 0)
        #expect(
            !ThreadHostAvailability.isUnpairedHost(
                hostId: vmId, hosts: hosts + [cachedVm], pairedHostIds: [macId, vmId], connection: .open))
    }

    @Test func advertisedHostInStoreIsNotUnpaired() {
        let advertisedVm = HostState(
            id: vmId, name: "Build VM", online: true, lastSeen: Date(timeIntervalSince1970: 1_000),
            snapshot: nil, warps: [], questionBatches: false, error: nil, syncGeneration: 0)
        #expect(
            !ThreadHostAvailability.isUnpairedHost(
                hostId: vmId, hosts: [macWithReplica(), advertisedVm], pairedHostIds: [macId], connection: .open))
    }

    @Test func ownerHostNameResolvesSanitizedSidebarMetadataAndNeverExposesUuid() {
        let unnamed = [macWithReplica(hostName: nil)]
        #expect(ThreadHostAvailability.ownerHostName(hostId: vmId, threadId: "t-vm", hosts: unnamed) == nil)
        #expect(
            ThreadHostAvailability.ownerHostName(
                hostId: vmId, threadId: "t-vm", hosts: unnamed, pairedName: "Build VM") == "Build VM")

        let dirty = [macWithReplica(hostName: "  Build\u{202E} VM\n\t ")]
        #expect(ThreadHostAvailability.ownerHostName(hostId: vmId, threadId: "t-vm", hosts: dirty) == "Build VM")
        #expect(ThreadHostAvailability.ownerHostName(hostId: vmId, threadId: "other", hosts: dirty) == "Build VM")

        let controlOnly = [macWithReplica(hostName: "\u{202E}\u{0007}\n")]
        #expect(ThreadHostAvailability.ownerHostName(hostId: vmId, threadId: "t-vm", hosts: controlOnly) == nil)
    }

    @Test func sidebarThreadDecodesWithAndWithoutOptionalHostName() throws {
        let withoutName = Data(
            #"{"id":"t1","host":"\#(vmId)","title":"T","placement":"active","position":0,"status":"idle","unread":false}"#.utf8)
        let decodedWithout = try JSONCoding.decoder.decode(SidebarThread.self, from: withoutName)
        #expect(decodedWithout.hostName == nil)

        let withName = Data(
            #"{"id":"t1","host":"\#(vmId)","hostName":"Work VM","title":"T","placement":"active","position":0,"status":"idle","unread":false}"#.utf8)
        let decodedWith = try JSONCoding.decoder.decode(SidebarThread.self, from: withName)
        #expect(decodedWith.hostName == "Work VM")
    }

    @Test func byWarpUsesSanitizedSidebarHostNameWhenOwnerIsAbsent() {
        let sections = ThreadGrouping.byWarp(hosts: [macWithReplica(hostName: "Work\u{202E} VM")], orderingHost: macId)
        #expect(sections.count == 1)
        let row = sections[0].rows[0]
        #expect(row.hostId == vmId)
        #expect(row.hostName == "Work VM")
    }
}
