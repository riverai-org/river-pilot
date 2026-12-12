import Foundation
import Testing

@testable import RiverPilotKit

@MainActor
@Suite(.timeLimit(.minutes(1)))
struct ThreadStoreSyncingTests {
    private let hostId = "b38929d5-fe84-478d-b119-971680a759c5"

    private func hostsFrame(_ pairs: [(id: String, name: String)]) -> String {
        let frame: JSONValue = [
            "type": "hosts",
            "hosts": .array(
                pairs.map { ["id": .string($0.id), "name": .string($0.name), "protocol": 1, "version": "1.0"] }
            ),
        ]
        return String(decoding: try! JSONCoding.encoder.encode(frame), as: UTF8.self)
    }

    private func resultFrame(host: String, id: Int, result: JSONValue) -> String {
        let frame: JSONValue = [
            "type": "result",
            "host": .string(host),
            "id": .number(Double(id)),
            "result": result,
        ]
        return String(decoding: try! JSONCoding.encoder.encode(frame), as: UTF8.self)
    }

    private func errorFrame(host: String, id: Int, message: String) -> String {
        let frame: JSONValue = [
            "type": "error",
            "host": .string(host),
            "id": .number(Double(id)),
            "error": .string(message),
        ]
        return String(decoding: try! JSONCoding.encoder.encode(frame), as: UTF8.self)
    }

    @Test func syncingHostsTracksInFlightSnapshotsAndClearsOnCompletionErrorOrDisconnect() async throws {
        let socket = ScriptedSocket()
        let opener = ScriptedOpener()
        opener.enqueue(socket)
        let relay = makeRelay(opener)
        let store = ThreadStore(relay: relay)
        store.start()
        defer { store.stop() }

        #expect(await eventually { store.connection == .open })
        socket.deliver(hostsFrame([(id: hostId, name: "Build VM")]))

        #expect(await eventually {
            store.host(self.hostId)?.online == true && store.isSyncing(host: self.hostId)
        })
        #expect(store.syncingHosts.contains(hostId))

        // Overlapping resync while first snapshot is still in flight: completing the stale first
        // call must NOT clear syncingHosts while the second call is still open.
        #expect(await eventually { socket.snapshotCallId(at: 0) != nil })
        let firstCallId = try #require(socket.snapshotCallId(at: 0))
        store.resync(host: hostId)
        #expect(await eventually { socket.snapshotCallId(at: 1) != nil })
        let secondCallId = try #require(socket.snapshotCallId(at: 1))

        socket.deliver(resultFrame(host: hostId, id: firstCallId, result: ["threads": [], "items": [], "queued": [], "alerts": [:]]))
        try await Task.sleep(for: .milliseconds(30))
        #expect(store.isSyncing(host: hostId), "stale snapshot reply must not clear active resync")

        socket.deliver(resultFrame(host: hostId, id: secondCallId, result: ["threads": [], "items": [], "queued": [], "alerts": [:]]))
        #expect(await eventually { !store.isSyncing(host: self.hostId) && store.host(self.hostId)?.syncGeneration == 1 })
        #expect(store.syncingHosts.isEmpty)

        // Error clears syncingHosts.
        store.resync(host: hostId)
        #expect(await eventually { socket.snapshotCallId(at: 2) != nil && store.isSyncing(host: self.hostId) })
        let thirdCallId = try #require(socket.snapshotCallId(at: 2))
        socket.deliver(errorFrame(host: hostId, id: thirdCallId, message: "snapshot failed"))
        #expect(await eventually { !store.isSyncing(host: self.hostId) && store.host(self.hostId)?.error != nil })

        // Host disappearing from .hosts clears syncingHosts.
        store.resync(host: hostId)
        #expect(await eventually { store.isSyncing(host: self.hostId) })
        socket.deliver(hostsFrame([]))
        #expect(await eventually { store.host(self.hostId)?.online == false && !store.isSyncing(host: self.hostId) })
    }
}

private extension ScriptedSocket {
    func snapshotCallId(at index: Int) -> Int? {
        let ids: [Int] = sent.compactMap { raw in
            guard let frame = try? JSONCoding.decoder.decode(JSONValue.self, from: Data(raw.utf8)),
                frame["type"]?.stringValue == "call",
                frame["call"]?.stringValue == "snapshot",
                let id = frame["id"]?.numberValue
            else { return nil }
            return Int(id)
        }
        return ids.indices.contains(index) ? ids[index] : nil
    }
}
