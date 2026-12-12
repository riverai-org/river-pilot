import Foundation
@testable import RiverPilotKit
import SwiftUI
import Testing

@testable import RiverPilot

private let unpairedEpMac = "c71ffe93d0477008ac738d8fdac4772e96a30f34521aa5ad8bcfb200a099a771"
private let unpairedEpVm = "d82ffe93d0477008ac738d8fdac4772e96a30f34521aa5ad8bcfb200a099a772"
private let unpairedDaemonMac = IrohDaemonAddress(
    endpointId: unpairedEpMac, relays: [], lookup: .none, addrs: ["192.0.2.10:7842"])
private let unpairedDaemonVm = IrohDaemonAddress(
    endpointId: unpairedEpVm, relays: [], lookup: .none, addrs: ["192.0.2.20:7842"])
private let unpairedDeviceInfo = PhoneDeviceInfo(
    platform: "ios", model: "iPhone 17 Pro", os: "iOS 27.1", appVersion: "1.4 (812)")

nonisolated private final class UnpairedEndpointBox: @unchecked Sendable {
    private let lock = NSLock()
    private var clients: [FakeClient] = []
    private var nextByte: UInt8 = 0x30

    func nextSecret() -> Data {
        lock.withLock {
            defer { nextByte &+= 1 }
            return Data(repeating: nextByte, count: 32)
        }
    }

    func makeClient() -> FakeClient {
        let client = FakeClient()
        lock.withLock { clients.append(client) }
        return client
    }

    var count: Int { lock.withLock { clients.count } }
    func client(_ index: Int) -> FakeClient? {
        lock.withLock { clients.indices.contains(index) ? clients[index] : nil }
    }
}

@MainActor
private func waitForCondition(_ timeout: Duration = .seconds(5), _ condition: () -> Bool) async -> Bool {
    let deadline = ContinuousClock.now + timeout
    while ContinuousClock.now < deadline {
        if condition() { return true }
        try? await Task.sleep(for: .milliseconds(5))
    }
    return condition()
}

@MainActor
@Suite(.timeLimit(.minutes(1)))
struct UnpairedThreadHostTests {
    private let macId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
    private let vmId = "b38929d5-fe84-478d-b119-971680a759c5"

    private func makeDisconnectedModel() throws -> (AppModel, URL) {
        let pairings = InMemoryDirectPairingStore()
        try pairings.saveAll([
            DirectPairing(
                iroh: unpairedDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
        ])
        let ud = UserDefaults(suiteName: "ai.river.pilot.unpaired.disconnected.\(UUID().uuidString)")!
        let cache = FileManager.default.temporaryDirectory
            .appendingPathComponent("rp-unpaired-\(UUID().uuidString)", isDirectory: true)
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: pairings,
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            device: unpairedDeviceInfo,
            defaults: ud,
            cacheDirectory: cache)
        return (model, cache)
    }

    private func makeConnectedModel(
        pairVmToo: Bool = false,
        vmHostName: String? = nil
    ) async throws -> (AppModel, FakeSession, URL) {
        let endpoints = UnpairedEndpointBox()
        let pairings = InMemoryDirectPairingStore()
        var saved = [
            DirectPairing(
                iroh: unpairedDaemonMac, wss: nil, hostId: macId, hostName: "Studio Mac", device: "dev-mac"),
        ]
        if pairVmToo {
            saved.append(
                DirectPairing(
                    iroh: unpairedDaemonVm, wss: nil, hostId: vmId, hostName: "Build VM", device: "dev-vm"))
        }
        try pairings.saveAll(saved)
        let ud = UserDefaults(suiteName: "ai.river.pilot.unpaired.\(UUID().uuidString)")!
        let cache = FileManager.default.temporaryDirectory
            .appendingPathComponent("rp-unpaired-\(UUID().uuidString)", isDirectory: true)
        let core = PhoneCore(
            parseLink: { try .v1(PairingLink(parsing: $0)) },
            newTransportSecret: { endpoints.nextSecret() },
            makeClient: { _, _, _ in endpoints.makeClient() })
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: pairings,
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: unpairedDeviceInfo,
            defaults: ud,
            cacheDirectory: cache)
        model.start()

        #expect(await waitForCondition { endpoints.count >= 1 })
        var macDials = try #require(endpoints.client(0)).dials.makeAsyncIterator()
        let macDial = try #require(await macDials.next())
        let macSession = FakeSession()
        let capturedMacId = macId
        let capturedVmId = vmId
        macSession.responder = { frame in
            guard frame["type"]?.stringValue == "call",
                let id = frame["id"],
                let host = frame["host"]
            else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                var sidebarRow: [String: JSONValue] = [
                    "id": "t-vm-1",
                    "host": .string(capturedVmId),
                    "title": "Ship Android APK",
                    "placement": "active",
                    "position": 0,
                    "status": "running",
                    "unread": false,
                ]
                if let vmHostName {
                    sidebarRow["hostName"] = .string(vmHostName)
                }
                return [
                    "type": "result",
                    "host": host,
                    "id": id,
                    "result": [
                        "threads": [],
                        "items": [],
                        "queued": [],
                        "alerts": [:],
                        "capabilities": ["sidebarOrder": true],
                        "sidebarThreads": [.object(sidebarRow)],
                    ],
                ]
            }
            return ["type": "result", "host": host, "id": id, "result": [:]]
        }
        macDial.give(
            .welcomed(
                session: macSession,
                welcome: IrohWelcome(
                    device: "dev-mac", hostId: capturedMacId, hostName: "Studio Mac",
                    relays: [], lookup: .none, addrs: unpairedDaemonMac.addrs, wss: nil)))
        let hostsFrame: JSONValue = [
            "type": "hosts",
            "hosts": [[
                "id": .string(capturedMacId),
                "name": "Studio Mac",
                "protocol": 1,
                "version": "1.0",
            ]],
        ]
        let hostsText = String(decoding: try JSONCoding.encoder.encode(hostsFrame), as: UTF8.self)
        macSession.deliver(.frame(hostsText))

        #expect(await waitForCondition { (model.store.host(self.macId)?.syncGeneration ?? 0) > 0 })
        return (model, macSession, cache)
    }

    @Test func pairHostEntryPointRecordsHostIdAndNameAndOpensAddComputerFlow() async throws {
        let (model, session, cache) = try await makeConnectedModel()
        defer {
            session.shutdown()
            try? FileManager.default.removeItem(at: cache)
        }
        model.showingSettings = true
        #expect(!model.showingAddComputer)
        #expect(model.pairingTarget == nil)

        model.pairHost(hostId: vmId, hostName: "Build\u{202E} VM")
        #expect(!model.showingSettings)
        #expect(model.showingAddComputer)
        #expect(model.pairingTarget == AppModel.PairingTarget(hostId: vmId, hostName: "Build VM"))

        model.closeAddComputer()
        #expect(!model.showingAddComputer)
        #expect(model.pairingTarget == nil)
    }

    @Test func hostButtonUsesPairedComputerNotStaleUnpairedOrderingHostWhenDisconnected() throws {
        let (model, cache) = try makeDisconnectedModel()
        defer { try? FileManager.default.removeItem(at: cache) }
        #expect(model.store.hosts.isEmpty)
        model.chooseOrderingHost(vmId)
        let button = HostButton(model: model)
        #expect(button.selectedId == macId)
        #expect(button.displayName == "Studio Mac")
    }

    @Test func unpairedOwnerShowsNotPairedStateWhileOnlinePairedHostStaysSelected() async throws {
        let (model, session, cache) = try await makeConnectedModel(vmHostName: "Build VM")
        defer {
            session.shutdown()
            try? FileManager.default.removeItem(at: cache)
        }
        let key = ThreadKey(host: vmId, thread: "t-vm-1")

        #expect(
            ThreadHostAvailability.isUnpairedHost(
                hostId: key.host,
                hosts: model.store.hosts,
                pairedHostIds: Set(model.pairings.map(\.hostId)),
                connection: model.store.connection))
        #expect(
            ThreadHostAvailability.ownerHostName(
                hostId: key.host,
                threadId: key.thread,
                hosts: model.store.hosts,
                pairedName: model.pairing(for: key.host)?.hostName) == "Build VM")

        model.chooseOrderingHost(vmId)
        #expect(model.selectedHost?.id == macId)
        #expect(model.selectedHost?.online == true)
    }

    @Test func pairedButTemporarilyUnreachableHostIsNotMarkedUnpaired() async throws {
        let (model, session, cache) = try await makeConnectedModel(pairVmToo: true)
        defer {
            session.shutdown()
            try? FileManager.default.removeItem(at: cache)
        }
        #expect(
            !ThreadHostAvailability.isUnpairedHost(
                hostId: vmId,
                hosts: model.store.hosts,
                pairedHostIds: Set(model.pairings.map(\.hostId)),
                connection: model.store.connection))
    }

    @Test func unpairedThreadViewRendersNotPairedCopyInsteadOfWaiting() async throws {
        let (named, namedSession, namedCache) = try await makeConnectedModel(vmHostName: "Build VM")
        defer {
            namedSession.shutdown()
            try? FileManager.default.removeItem(at: namedCache)
        }
        let key = ThreadKey(host: vmId, thread: "t-vm-1")
        var captured: (String, String?)?
        let namedView = ThreadView(model: named, key: key) { hostId, hostName in
            captured = (hostId, hostName)
        }
        let namedState = namedView.unavailableState
        #expect(namedState == .hostNotPaired(hostId: vmId, hostName: "Build VM"))
        #expect(namedState.title == "Computer not paired")
        #expect(namedState.description == "This thread is on Build VM, which isn’t paired with this phone.")
        #expect(namedState.actionTitle == "Add this computer")

        if case .hostNotPaired(let hostId, let hostName) = namedState {
            namedView.triggerPairHost(hostId: hostId, hostName: hostName)
        }
        #expect(captured?.0 == vmId)
        #expect(captured?.1 == "Build VM")

        let (generic, genericSession, genericCache) = try await makeConnectedModel(vmHostName: nil)
        defer {
            genericSession.shutdown()
            try? FileManager.default.removeItem(at: genericCache)
        }
        let genericView = ThreadView(model: generic, key: key)
        let genericState = genericView.unavailableState
        #expect(genericState == .hostNotPaired(hostId: vmId, hostName: nil))
        #expect(genericState.title == "Computer not paired")
        #expect(genericState.description == "This thread is on another computer, which isn’t paired with this phone.")
        #expect(genericState.actionTitle == "Add this computer")

        if case .hostNotPaired(let hostId, let hostName) = genericState {
            genericView.triggerPairHost(hostId: hostId, hostName: hostName)
        }
        #expect(generic.showingAddComputer)
        #expect(generic.pairingTarget == AppModel.PairingTarget(hostId: vmId, hostName: nil))
    }

    @Test func pairedUnreachableThreadViewStillShowsWaiting() async throws {
        let (model, session, cache) = try await makeConnectedModel(pairVmToo: true)
        defer {
            session.shutdown()
            try? FileManager.default.removeItem(at: cache)
        }
        let key = ThreadKey(host: vmId, thread: "t-vm-1")
        let view = ThreadView(model: model, key: key)
        let state = view.unavailableState
        #expect(state == .waitingForHost)
        #expect(state.title == "Waiting for this thread's host…")
        #expect(state.actionTitle == nil)
    }

    @Test func rendersUnpairedThreadInLightAndDark() async throws {
        let (generic, genericSession, genericCache) = try await makeConnectedModel(vmHostName: nil)
        defer {
            genericSession.shutdown()
            try? FileManager.default.removeItem(at: genericCache)
        }
        try RenderPreview.write("unpaired-thread-generic") {
            NavigationStack {
                ThreadView(model: generic, key: ThreadKey(host: vmId, thread: "t-vm-1"))
            }
            .frame(height: 640)
        }
        let (named, namedSession, namedCache) = try await makeConnectedModel(vmHostName: "Build VM")
        defer {
            namedSession.shutdown()
            try? FileManager.default.removeItem(at: namedCache)
        }
        try RenderPreview.write("unpaired-thread-named") {
            NavigationStack {
                ThreadView(model: named, key: ThreadKey(host: vmId, thread: "t-vm-1"))
            }
            .frame(height: 640)
        }
    }
}
