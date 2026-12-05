import Foundation
import Testing

@testable import RiverPilotKit

/// A hang guard only: the waits here are event-driven, with no polling and
/// no deadline, so a passing test depends on no clock. This names a test
/// whose wait never ends instead of letting it run to the CI job's timeout;
/// a minute is Swift Testing's smallest time limit.
@Suite(.timeLimit(.minutes(1)))
@MainActor
struct DashboardStoreTests {
    private func connected(capability: Bool) async throws -> (ThreadStore, ScriptedSocket) {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        let fixture = FakeHost.responder()
        let snapshot = try Fixtures.json("result_snapshot.json")["result"]!
        socket.responder = { frame in
            if frame["call"]?.stringValue == "snapshot" {
                var value = snapshot.objectValue!
                value["capabilities"] = capability ? ["dashboard": true] : [:]
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": .object(value)]
            }
            if frame["call"]?.stringValue == "dashboard" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": ["prs": [], "history": [], "totalPRs": 0, "moreHistory": false, "truncated": false]]
            }
            return fixture(frame)
        }
        opener.enqueue(socket)
        let relay = RelayClient(connector: opener, timing: storeTiming)
        let store = ThreadStore(relay: relay)
        store.start()
        #expect(await eventually { store.connection == .open })
        socket.deliver(FakeHost.hostsFrame)
        #expect(await eventually { store.hosts.count == 2 && store.hosts.allSatisfy { $0.snapshot != nil } })
        return (store, socket)
    }

    @Test func oldHostsNeverReceiveUnsupportedDashboardCalls() async throws {
        let (store, socket) = try await connected(capability: false)
        defer { store.stop() }
        let dashboard = DashboardStore()
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshots.isEmpty)
        #expect(dashboard.errors.isEmpty)
        #expect(!socket.sentFrames.contains { $0["call"]?.stringValue == "dashboard" })
    }

    @Test func refreshKeepsCachedDataWhenAHostFailsOrGoesOffline() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        let dashboard = DashboardStore()
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshots.count == 2)
        let cached = dashboard.snapshots
        socket.responder = { frame in
            ["type": "error", "host": frame["host"]!, "id": frame["id"]!, "error": "Refresh failed"]
        }
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshots == cached)
        #expect(dashboard.errors.count == 2)
        store.apply(.state(.offline("Disconnected")))
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshots == cached)
    }

    @Test func deletedThreadsDisappearFromCachedAndLateDashboardResponses() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        let result: JSONValue = [
            "prs": [["id": "pr", "url": "https://github.com/acme/app/pull/1", "threadId": .string(Fixtures.ship), "threadTitle": "T", "title": "Change", "state": "OPEN", "autoMerge": false]],
            "history": [["id": "h", "threadId": .string(Fixtures.ship), "threadTitle": "T", "at": "2026-11-13T17:00:00Z", "kind": "reply", "text": "Done"]],
            "totalPRs": 1, "moreHistory": false, "truncated": false,
        ]
        socket.responder = { frame in
            ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": result]
        }
        let dashboard = DashboardStore()
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshot(for: try #require(store.host(Fixtures.mac)), store: store)?.prs.count == 1)
        socket.responder = { _ in nil }
        let count = socket.sentFrames.count
        let refreshing = Task { await dashboard.refresh(store: store) }
        #expect(await eventually { socket.sentFrames.count == count + 2 })
        store.apply(.event(host: Fixtures.mac, event: "river-pilot-event", payload: ["kind": "threadDeleted", "threadId": .string(Fixtures.ship), "deleted": true]))
        let host = try #require(store.host(Fixtures.mac))
        #expect(dashboard.snapshot(for: host, store: store)?.prs.isEmpty == true)
        #expect(dashboard.snapshot(for: host, store: store)?.history.isEmpty == true)
        for frame in socket.sentFrames.suffix(2) {
            socket.deliver(["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": result])
        }
        await refreshing.value
        #expect(dashboard.snapshots[Fixtures.mac]?.prs.isEmpty == true)
        #expect(dashboard.snapshots[Fixtures.mac]?.history.isEmpty == true)
        store.apply(.state(.offline("Disconnected")))
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshot(for: host, store: store)?.history.isEmpty == true)
    }

    @Test func aWorkersPRUsesItsRemoteParentAndOnlyTheNewestCopyAppears() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        let workerHost = try #require(store.hosts.first { $0.id != Fixtures.mac })
        store.apply(.event(host: workerHost.id, event: "river-pilot-event", payload: ["kind": "threadDeleted", "threadId": .string(Fixtures.ship)]))
        #expect(store.host(workerHost.id)?.snapshot?.threads.contains { $0.id == Fixtures.ship } == false)
        socket.responder = { frame in
            let latest = frame["host"]?.stringValue == workerHost.id
            let result: JSONValue = [
                "prs": [["id": "pr", "url": "https://github.com/acme/app/pull/7", "threadId": .string(Fixtures.ship), "threadHost": .string(Fixtures.mac), "threadTitle": "Parent", "title": "Change", "state": "OPEN", "autoMerge": false, "lastCheckedAt": .string(latest ? "2026-11-13T17:01:00Z" : "2026-11-13T17:00:00Z")]],
                "history": [], "totalPRs": 1, "moreHistory": false, "truncated": false,
            ]
            return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": result]
        }
        let dashboard = DashboardStore()
        await dashboard.refresh(store: store)
        let rows = dashboard.pullRequests(store: store)
        #expect(rows.count == 1)
        #expect(rows.first?.hostId == workerHost.id)
        #expect(rows.first?.threadKey == ThreadKey(host: Fixtures.mac, thread: Fixtures.ship))
        store.apply(.event(host: Fixtures.mac, event: "river-pilot-event", payload: ["kind": "threadDeleted", "threadId": .string(Fixtures.ship), "deleted": true]))
        #expect(dashboard.pullRequests(store: store).isEmpty)
        await dashboard.refresh(store: store)
        #expect(dashboard.pullRequests(store: store).isEmpty)
    }

    private static let pr7 = "https://github.com/acme/app/pull/7"
    private static let pr8 = "https://github.com/acme/app/pull/8"
    private static let earlier = "2026-11-13T17:00:00.000Z"
    private static let later = "2026-11-13T17:01:00.000Z"

    private func openRow(_ url: String, checked: String) -> JSONValue {
        ["id": .string(url), "url": .string(url), "threadId": .string(Fixtures.ship), "threadHost": .string(Fixtures.mac), "threadTitle": "Parent", "title": "Change", "state": "OPEN", "autoMerge": false, "lastCheckedAt": .string(checked)]
    }

    private func serve(_ socket: ScriptedSocket, open: [String: [JSONValue]] = [:], settled: [String: [String: String]] = [:]) {
        socket.responder = { frame in
            let host = frame["host"]?.stringValue ?? ""
            let asked = Set(frame["args"]?["open"]?.arrayValue?.compactMap(\.stringValue) ?? [])
            guard asked.count <= 1000 else {
                return ["type": "error", "host": frame["host"]!, "id": frame["id"]!, "error": "Settlement request exceeds 1000 URLs"]
            }
            let rows = open[host] ?? []
            let done = (settled[host] ?? [:]).filter { asked.contains($0.key) }.map { JSONValue.array([.string($0.key), .string($0.value)]) }
            return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": ["prs": .array(rows), "history": [], "settled": .array(done), "totalPRs": .number(Double(rows.count)), "moreHistory": false, "truncated": false]]
        }
    }

    private func otherHost(_ store: ThreadStore) throws -> String {
        try #require(store.hosts.first { $0.id != Fixtures.mac }).id
    }

    @Test func newerMergedAndClosedCopiesRetireOlderOpenOnesEvenFromAnOfflineHost() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        let other = try otherHost(store)
        let dashboard = DashboardStore()
        serve(socket, open: [other: [openRow(Self.pr7, checked: Self.earlier), openRow(Self.pr8, checked: Self.earlier)]])
        await dashboard.refresh(store: store)
        #expect(dashboard.pullRequests(store: store).map(\.pr.url) == [Self.pr7, Self.pr8])

        store.apply(.hosts(try Fixtures.hosts().filter { $0.id == Fixtures.mac }))
        #expect(store.host(other)?.online == false)
        serve(socket, settled: [Fixtures.mac: [Self.pr7: Self.later, Self.pr8: Self.later]])
        let sent = socket.sentFrames.count
        await dashboard.refresh(store: store)
        let calls = socket.sentFrames.dropFirst(sent).filter { $0["call"]?.stringValue == "dashboard" }
        #expect(calls.count == 1 && calls.allSatisfy { $0["host"]?.stringValue == Fixtures.mac })
        #expect(calls.first?["args"]?["open"] == [.string(Self.pr7), .string(Self.pr8)])
        #expect(dashboard.snapshots[other]?.prs.count == 2, "the offline host's cached copies stay cached")
        #expect(dashboard.pullRequests(store: store).isEmpty, "a newer merge and a newer close on one host retire the other host's open copies")
    }

    @Test func aReopenedPRCheckedAfterItsTerminalCopyStaysOpen() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        let other = try otherHost(store)
        let dashboard = DashboardStore()
        serve(socket, open: [other: [openRow(Self.pr7, checked: Self.later)]], settled: [Fixtures.mac: [Self.pr7: Self.earlier]])
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshots[Fixtures.mac]?.settled == [SettledPR(url: Self.pr7, lastCheckedAt: Self.earlier)])
        let rows = dashboard.pullRequests(store: store)
        #expect(rows.map(\.pr.url) == [Self.pr7])
        #expect(rows.first?.hostId == other)
    }

    @Test func removingATerminalRecordDoesNotResurrectAnOlderOpenCopy() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        let other = try otherHost(store)
        let dashboard = DashboardStore()
        serve(socket, open: [other: [openRow(Self.pr7, checked: Self.earlier)]], settled: [Fixtures.mac: [Self.pr7: Self.later]])
        await dashboard.refresh(store: store)
        #expect(dashboard.pullRequests(store: store).isEmpty)
        serve(socket, open: [other: [openRow(Self.pr7, checked: Self.earlier)]])
        await dashboard.refresh(store: store)
        #expect(dashboard.pullRequests(store: store).isEmpty)
        serve(socket, open: [other: [openRow(Self.pr7, checked: "2026-11-13T17:02:00.000Z")]])
        await dashboard.refresh(store: store)
        #expect(dashboard.pullRequests(store: store).map(\.pr.url) == [Self.pr7])
    }

    @Test func duplicateCopiesShowOnceFromTheSameHostOnEveryRefresh() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        let other = try otherHost(store)
        let dashboard = DashboardStore()
        let row = openRow(Self.pr7, checked: Self.earlier)
        serve(socket, open: [Fixtures.mac: [row], other: [row]], settled: [Fixtures.mac: [Self.pr8: Self.later]])
        for _ in 0..<3 {
            await dashboard.refresh(store: store)
            let rows = dashboard.pullRequests(store: store)
            #expect(rows.count == 1)
            #expect(rows.first?.hostId == min(Fixtures.mac, other))
            #expect(rows.first?.threadKey == ThreadKey(host: Fixtures.mac, thread: Fixtures.ship))
        }
    }

    @Test func aFailedRefreshKeepsCachedRowsWithoutResurrectingASettledPR() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        let other = try otherHost(store)
        let dashboard = DashboardStore()
        serve(socket, open: [other: [openRow(Self.pr7, checked: Self.earlier), openRow(Self.pr8, checked: Self.earlier)]], settled: [Fixtures.mac: [Self.pr7: Self.later]])
        await dashboard.refresh(store: store)
        #expect(dashboard.pullRequests(store: store).map(\.pr.url) == [Self.pr8])
        let cached = dashboard.snapshots
        socket.responder = { frame in
            ["type": "error", "host": frame["host"]!, "id": frame["id"]!, "error": "Refresh failed"]
        }
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshots == cached)
        #expect(dashboard.errors.count == 2)
        #expect(dashboard.pullRequests(store: store).map(\.pr.url) == [Self.pr8])

        serve(socket, open: [other: [openRow(Self.pr8, checked: Self.earlier)]], settled: [Fixtures.mac: [Self.pr7: Self.later]])
        await dashboard.refresh(store: store)
        await dashboard.refresh(store: store)
        #expect(socket.sentFrames.last?["args"]?["open"] == [.string(Self.pr8)])
        serve(socket, open: [other: [openRow(Self.pr7, checked: Self.earlier), openRow(Self.pr8, checked: Self.earlier)]])
        socket.responder = { [responder = socket.responder] frame in
            if frame["host"]?.stringValue == Fixtures.mac {
                return ["type": "error", "host": frame["host"]!, "id": frame["id"]!, "error": "Refresh failed"]
            }
            return responder?(frame)
        }
        await dashboard.refresh(store: store)
        #expect(dashboard.pullRequests(store: store).map(\.pr.url) == [Self.pr8], "a settlement outlives a refresh that did not ask about it")
    }

    @Test func elevenHostCachesSettleInRequestsWithinTheServerLimit() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        var hosts = try Fixtures.hosts()
        for index in hosts.count..<11 {
            var host = hosts[0]
            host.id = UUID().uuidString.lowercased()
            host.name = "Host \(index)"
            hosts.append(host)
        }
        socket.deliver(["type": "hosts", "hosts": try JSONValue(encoding: hosts)])
        #expect(await eventually { store.hosts.count == 11 && store.hosts.allSatisfy { $0.snapshot != nil } })
        var open: [String: [JSONValue]] = [:]
        var closed: [String: String] = [:]
        for (index, host) in hosts.enumerated() {
            let urls = (1...100).map { "https://github.com/acme/app/pull/\(index * 100 + $0)" }
            open[host.id] = urls.map { openRow($0, checked: Self.earlier) }
            if host.id != Fixtures.mac {
                for url in urls { closed[url] = Self.later }
            }
        }
        let dashboard = DashboardStore()
        serve(socket, open: open, settled: [Fixtures.mac: closed])
        await dashboard.refresh(store: store)
        #expect(dashboard.errors.isEmpty)
        #expect(dashboard.snapshots.count == 11)
        #expect(dashboard.pullRequests(store: store).count == 100)
        let calls = socket.sentFrames.filter { $0["call"]?.stringValue == "dashboard" }
        #expect(calls.allSatisfy { ($0["args"]?["open"]?.arrayValue?.count ?? 0) <= 1000 })
        #expect(Set(calls.flatMap { $0["args"]?["open"]?.arrayValue?.compactMap(\.stringValue) ?? [] }).count == 1100)
        serve(socket, settled: [Fixtures.mac: closed])
        await dashboard.refresh(store: store)
        #expect(dashboard.errors.isEmpty)
        #expect(dashboard.pullRequests(store: store).isEmpty)
    }

    @Test func evictionPastTheLimitKeepsEverySettlementThatCoversACachedOpenCopy() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        let other = try otherHost(store)
        let dashboard = DashboardStore()
        let urls = (1...DashboardStore.settledLimit + 1).map { "https://github.com/acme/app/pull/\($0)" }
        let closed = Dictionary(uniqueKeysWithValues: urls.map { ($0, Self.later) })
        serve(socket, open: [other: urls.map { openRow($0, checked: Self.earlier) }], settled: [Fixtures.mac: closed])
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshots[Fixtures.mac]?.settled?.count == urls.count, "settlements covering cached open copies are kept past the limit")
        #expect(dashboard.pullRequests(store: store).isEmpty)

        serve(socket, open: [other: [openRow(Self.pr7, checked: Self.earlier)]], settled: [Fixtures.mac: closed])
        await dashboard.refresh(store: store)
        await dashboard.refresh(store: store)
        let retained = try #require(dashboard.snapshots[Fixtures.mac]?.settled)
        #expect(retained.count <= DashboardStore.settledLimit)
        #expect(retained.contains(SettledPR(url: Self.pr7, lastCheckedAt: Self.later)))
        socket.responder = { [responder = socket.responder] frame in
            if frame["host"]?.stringValue == Fixtures.mac {
                return ["type": "error", "host": frame["host"]!, "id": frame["id"]!, "error": "Refresh failed"]
            }
            return responder?(frame)
        }
        await dashboard.refresh(store: store)
        #expect(dashboard.pullRequests(store: store).isEmpty)
    }

    @Test func overBudgetSettlementsPruneUnreferencedRowsAfterReferencesSettle() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        let other = try otherHost(store)
        let dashboard = DashboardStore()
        let urls = (1...DashboardStore.settledLimit + 1).map { "https://github.com/acme/app/pull/\($0)" }
        let closed = Dictionary(uniqueKeysWithValues: urls.map { ($0, Self.later) })
        serve(socket, open: [other: urls.map { openRow($0, checked: Self.earlier) }], settled: [Fixtures.mac: closed])
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshots[Fixtures.mac]?.settled?.count == urls.count)

        serve(socket, open: [other: [openRow(Self.pr7, checked: Self.earlier)]])
        socket.responder = { [responder = socket.responder] frame in
            if frame["host"]?.stringValue == Fixtures.mac {
                return ["type": "error", "host": frame["host"]!, "id": frame["id"]!, "error": "Refresh held"]
            }
            return responder?(frame)
        }
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshots[other]?.prs.map(\.url) == [Self.pr7])
        #expect(dashboard.snapshots[Fixtures.mac]?.settled?.count == urls.count)
        #expect(dashboard.pullRequests(store: store).isEmpty)

        serve(socket, open: [other: [openRow(Self.pr7, checked: Self.earlier)]], settled: [Fixtures.mac: closed])
        await dashboard.refresh(store: store)
        #expect(dashboard.snapshots[Fixtures.mac]?.settled == [SettledPR(url: Self.pr7, lastCheckedAt: Self.later)])
        #expect(dashboard.errors.isEmpty)
        #expect(dashboard.pullRequests(store: store).isEmpty)
    }

    @Test func hostChangesInvalidateDashboardWithoutFetchingASnapshot() async throws {
        let (store, socket) = try await connected(capability: true)
        defer { store.stop() }
        let calls = socket.sentFrames.count
        let previous = store.dashboardRevision
        store.apply(.event(host: Fixtures.mac, event: "river-pilot-changed", payload: [:]))
        #expect(store.dashboardRevision == previous + 1)
        #expect(socket.sentFrames.count == calls)
    }

    @Test func historyParsesHostTimestampsAndQueuedPRsDoNotAskForAMerge() throws {
        let entry: HistoryEntry = try JSONValue.object(["id": "j1", "threadId": "t", "threadTitle": "T", "at": "2026-11-13T17:00:00.123Z", "kind": "reply", "text": "Done"]).decode(HistoryEntry.self)
        #expect(entry.date != nil)
        let pr: DashboardPR = try JSONValue.object(["id": "pr", "url": "https://github.com/acme/app/pull/1", "threadId": "t", "threadTitle": "T", "title": "Change", "state": "OPEN", "autoMerge": false, "mergeQueue": "queued"]).decode(DashboardPR.self)
        #expect(pr.statusLabel == "Queued to merge")
    }
}
