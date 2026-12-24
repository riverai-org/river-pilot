import RiverPilotFixtureHost
import Foundation
import Testing

@testable import RiverPilotKit

private final class Flag: @unchecked Sendable {
    private let lock = NSLock()
    private var value = false

    var isSet: Bool { lock.withLock { value } }
    func set() { lock.withLock { value = true } }
}

/// A hang guard only: the waits here are event-driven, with no polling and
/// no deadline, so a passing test depends on no clock. This names a test
/// whose wait never ends instead of letting it run to the CI job's timeout;
/// a minute is Swift Testing's smallest time limit.
@Suite(.timeLimit(.minutes(1)))
@MainActor
struct TurnCacheTests {
    private let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)

    private func folder() throws -> URL {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        return folder
    }

    /// A store that keeps its hosts' caches in `caches`, connected to a
    /// fixture host that answers with `responder`.
    private func connectedStore(caches: URL, responder: @escaping @Sendable (JSONValue) -> JSONValue?) async throws
        -> (ThreadStore, ScriptedSocket)
    {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = responder
        opener.enqueue(socket)
        let relay = RelayClient(connector: opener, timing: storeTiming)
        let store = ThreadStore(relay: relay, cacheDirectory: caches)
        store.start()
        #expect(await eventually { store.connection == .open })
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        return (store, socket)
    }

    private func calls(_ socket: ScriptedSocket, to host: String = Fixtures.mac) -> [String] {
        socket.sentFrames.filter { $0["host"]?.stringValue == host }.compactMap { $0["call"]?.stringValue }
    }

    /// The text of the prompt the fixtures' turns hold and no transcript page does.
    private func prompt(_ store: ThreadStore) -> String? {
        for entry in store.transcript(key).entries {
            if case .item(let item) = entry, item.id == "prompt-2" { return item.text }
        }
        return nil
    }

    @Test func aThreadShowsItsCachedTurnsWhenItsTranscriptCannotLoadAndAfterARelaunch() async throws {
        let caches = try folder()
        defer { try? FileManager.default.removeItem(at: caches) }

        let (first, socket) = try await connectedStore(caches: caches, responder: FakeHost.responder(failing: ["transcript_page"]))
        first.ensureTranscript(key)
        #expect(await eventually { prompt(first) == "Prompt 2" })
        #expect(await eventually { first.transcript(key).error != nil })
        #expect(!first.transcript(key).loaded)
        #expect(calls(socket).filter { $0 == "turns" }.count == 2, "the newest turn, then the two before it")
        first.stop()

        let refusing = FakeHost.responder(failing: ["transcript_page", "directory", "sync", "turns"])
        let (second, relaunched) = try await connectedStore(caches: caches, responder: refusing)
        defer { second.stop() }
        second.ensureTranscript(key)
        #expect(await eventually { prompt(second) == "Prompt 2" }, "the turns come from the cache file")
        #expect(!calls(relaunched).contains("turns"), "a cache that holds a thread's turns asks for none")
    }

    @Test func clearingDeletesEveryCachedFileAndReadsTheOpenThreadsAgain() async throws {
        let caches = try folder()
        defer { try? FileManager.default.removeItem(at: caches) }
        let (store, socket) = try await connectedStore(caches: caches, responder: FakeHost.responder(failing: ["transcript_page"]))
        defer { store.stop() }
        store.ensureTranscript(key)
        #expect(await eventually { prompt(store) == "Prompt 2" })
        #expect(await eventually { calls(socket).filter { $0 == "turns" }.count == 2 })
        let other = UUID().uuidString
        let stray = ["\(other).sqlite", "\(other).sqlite-wal", "\(Fixtures.mac).sidebar.json"]
        for name in stray {
            try Data(repeating: 1, count: 64 * 1024).write(to: caches.appendingPathComponent(name))
        }
        let before = await store.cacheUsage()
        let directories = calls(socket).filter { $0 == "directory" }.count

        try await store.clearCache()

        let left = Set(try FileManager.default.contentsOfDirectory(atPath: caches.path))
        #expect(left.contains("\(Fixtures.mac).sqlite"), "an open cache is emptied, not deleted under its connection")
        #expect(left.isDisjoint(with: stray), "a file no open cache holds is deleted")
        #expect(await store.cacheUsage() < before)
        #expect(await eventually { calls(socket).filter { $0 == "directory" }.count > directories })
        #expect(await eventually { calls(socket).filter { $0 == "turns" }.count > 2 }, "the open thread's turns are read again")
    }

    private func shown(_ store: ThreadStore) -> [String] {
        store.transcript(key).items.map(\.id)
    }

    @Test func aSyncReplacesTheCachedTurnsAThreadShows() async throws {
        let caches = try folder()
        defer { try? FileManager.default.removeItem(at: caches) }
        let moved = Flag()
        let host = FakeHost.responder(failing: ["transcript_page"])
        let (store, socket) = try await connectedStore(caches: caches) { frame in
            guard moved.isSet, frame["host"]?.stringValue == Fixtures.mac, frame["call"]?.stringValue == "sync",
                let id = frame["id"], let batch = try? SyncFixtures.batch(after: frame["args"]?["after"])
            else { return host(frame) }
            return ["type": "result", "host": .string(Fixtures.mac), "id": id, "result": batch]
        }
        defer { store.stop() }
        store.ensureTranscript(key)
        #expect(await eventually { prompt(store) == "Prompt 2" })
        #expect(shown(store).contains("reply-1"), "the oldest of the three turns held")

        moved.set()
        let generation = try #require(try SyncFixtures.load("directory-next")["generation"])
        socket.deliver([
            "type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-sync",
            "payload": ["generation": generation, "head": 634],
        ])
        #expect(await eventually { shown(store).contains("prompt-3") }, "the turn a sync brought shows with no `turns` call")
        #expect(!shown(store).contains("reply-1"), "the turn the fourth displaced is gone from the file and from the thread")
        #expect(prompt(store) == "Prompt 2")
        #expect(calls(socket).filter { $0 == "turns" }.count == 2)
    }

    @Test func aHostRolledBackToServeNoTurnsIsAskedForNoMore() async throws {
        let caches = try folder()
        defer { try? FileManager.default.removeItem(at: caches) }
        let host = FakeHost.responder()
        let (store, socket) = try await connectedStore(caches: caches, responder: host)
        defer { store.stop() }
        #expect(await eventually { calls(socket).contains("sync") }, "a host that serves the cache is asked")

        socket.responder = { frame in
            guard frame["call"]?.stringValue == "snapshot", case .object(var reply)? = host(frame),
                case .object(var result)? = reply["result"]
            else { return host(frame) }
            result["capabilities"] = ["dashboard": true, "questionBatches": true]
            reply["result"] = .object(result)
            return .object(reply)
        }
        store.resync(host: Fixtures.mac)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        let before = socket.sentFrames.count
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let after = socket.sentFrames.dropFirst(before).filter { $0["host"]?.stringValue == Fixtures.mac }
        let asked = Set(after.compactMap { $0["call"]?.stringValue })
        #expect(asked.isDisjoint(with: ["directory", "sync", "turns"]))
    }

    @Test func aLaunchWithNoConnectionListsTheLastSidebarAndOpensAThreadFromTheCache() async throws {
        let caches = try folder()
        defer { try? FileManager.default.removeItem(at: caches) }
        let (first, _) = try await connectedStore(caches: caches, responder: FakeHost.responder(failing: ["transcript_page"]))
        first.ensureTranscript(key)
        #expect(await eventually { prompt(first) == "Prompt 2" })
        let shown = ThreadGrouping.byWarp(hosts: first.hosts, orderingHost: Fixtures.mac, placement: .active)
        first.stop()

        SavedSidebar.writer.sync {}
        let offline = RelayClient(connector: ScriptedOpener(), timing: storeTiming)
        let second = ThreadStore(relay: offline, cacheDirectory: caches)
        let host = try #require(second.host(Fixtures.mac), "a launch lists the host its last snapshot came from")
        #expect(!host.online && host.syncGeneration == 0)
        let listed = ThreadGrouping.byWarp(hosts: second.hosts, orderingHost: Fixtures.mac, placement: .active)
        #expect(!shown.isEmpty)
        #expect(listed.map(\.title) == shown.map(\.title), "warp names as last shown")
        #expect(listed.map { $0.rows.map(\.thread.id) } == shown.map { $0.rows.map(\.thread.id) }, "the desktop's order as last shown")
        second.ensureTranscript(key)
        #expect(await eventually { prompt(second) == "Prompt 2" }, "a thread opened before opens from the cache")

        let entry = HistoryEntry(
            id: "h", threadId: "retired-thread", threadHost: Fixtures.mac, threadTitle: "Retired", at: "", kind: "notify", text: "")
        let dashboard = MobileDashboard(prs: [], history: [entry], totalPRs: 0, moreHistory: false, truncated: false)
        #expect(
            dashboard.visible(in: second, sourceHost: Fixtures.mac).history == [entry],
            "a saved list, which holds no `threads`, hides no History row")
    }

    @Test func aThreadDeletedWhileItsDesktopIsOfflineStaysGoneAfterARelaunch() async throws {
        let caches = try folder()
        defer { try? FileManager.default.removeItem(at: caches) }
        let (first, _) = try await connectedStore(caches: caches, responder: FakeHost.responder())
        first.stop()
        SavedSidebar.writer.sync {}

        let mini = "7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f"
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = FakeHost.responder(host: mini)
        opener.enqueue(socket)
        let second = ThreadStore(
            relay: RelayClient(connector: opener, timing: storeTiming),
            cacheDirectory: caches)
        second.start()
        #expect(await eventually { second.connection == .open })
        socket.deliver(["type": "hosts", "hosts": [["id": .string(mini), "name": "Mac mini", "protocol": 1, "version": "0.42.0"]]])
        #expect(await eventually { second.host(mini)?.online == true })
        #expect(second.host(Fixtures.mac)?.online == false)
        socket.deliver([
            "type": "event", "host": .string(mini), "event": "river-pilot-event",
            "payload": ["kind": "threadDeleted", "threadId": .string(Fixtures.ship), "deleted": true],
        ])
        #expect(await eventually { second.host(Fixtures.mac)?.thread(Fixtures.ship) == nil })
        second.stop()

        SavedSidebar.writer.sync {}
        let offline = RelayClient(connector: ScriptedOpener(), timing: storeTiming)
        let third = ThreadStore(relay: offline, cacheDirectory: caches)
        #expect(third.host(Fixtures.mac)?.thread(Fixtures.janitor) != nil)
        #expect(third.host(Fixtures.mac)?.thread(Fixtures.ship) == nil, "the offline desktop's saved list dropped the deleted thread")
    }

    @Test func aDesktopWithoutTurnCacheCapabilitiesStillPersistsItsSavedSidebar() async throws {
        let caches = try folder()
        defer { try? FileManager.default.removeItem(at: caches) }
        let (first, _) = try await connectedStore(caches: caches, responder: FakeHost.responder())
        first.stop()

        let host = FakeHost.responder()
        let (second, _) = try await connectedStore(caches: caches) { frame in
            guard frame["call"]?.stringValue == "snapshot", case .object(var reply)? = host(frame),
                case .object(var result)? = reply["result"]
            else { return host(frame) }
            result["capabilities"] = ["dashboard": true, "questionBatches": true, "sidebarOrder": true]
            reply["result"] = .object(result)
            return .object(reply)
        }
        second.stop()

        await SavedSidebar.drain()
        let offline = RelayClient(connector: ScriptedOpener(), timing: storeTiming)
        let restored = try #require(ThreadStore(relay: offline, cacheDirectory: caches).host(Fixtures.mac))
        #expect(restored.thread(Fixtures.ship) != nil)
        #expect(restored.snapshot?.capabilities?.sync != true)
        #expect(restored.snapshot?.capabilities?.turns != true)
    }

    @Test func aClearedCacheListsNothingAtTheNextOfflineLaunch() async throws {
        let caches = try folder()
        defer { try? FileManager.default.removeItem(at: caches) }
        let (first, _) = try await connectedStore(caches: caches, responder: FakeHost.responder())
        first.stop()
        await SavedSidebar.drain()

        let offline = RelayClient(connector: ScriptedOpener(), timing: storeTiming)
        let second = ThreadStore(relay: offline, cacheDirectory: caches)
        try #require(second.host(Fixtures.mac)?.snapshot != nil)
        second.saveSidebars()
        try await second.clearCache()
        #expect(second.host(Fixtures.mac)?.snapshot == nil, "the cleared list leaves the screen")
        second.saveSidebars()
        await SavedSidebar.drain()

        let third = ThreadStore(relay: offline, cacheDirectory: caches)
        #expect(third.host(Fixtures.mac) == nil, "a save before or after clearing brings no cleared list back")
    }

    @Test func aHostThatServesNoTurnsIsAskedForNoneAndLoadsAsBefore() async throws {
        let caches = try folder()
        defer { try? FileManager.default.removeItem(at: caches) }
        let host = FakeHost.responder()
        let (store, socket) = try await connectedStore(caches: caches) { frame in
            guard frame["call"]?.stringValue == "snapshot", case .object(var reply)? = host(frame),
                case .object(var result)? = reply["result"]
            else { return host(frame) }
            result["capabilities"] = ["dashboard": true, "questionBatches": true]
            reply["result"] = .object(result)
            return .object(reply)
        }
        defer { store.stop() }
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        #expect(prompt(store) == nil)
        let asked = Set(socket.sentFrames.compactMap { $0["call"]?.stringValue })
        #expect(asked.isDisjoint(with: ["directory", "sync", "turns"]))
        await SavedSidebar.drain()
        let files = try FileManager.default.contentsOfDirectory(atPath: caches.path)
        #expect(files.allSatisfy { !$0.hasSuffix(".sqlite") }, "no TurnCache database is created without sync/turns")
        #expect(files.contains("\(Fixtures.mac).sidebar.json"), "saved sidebar still persists without sync/turns")
    }

    /// A fixture host whose newest turn of the fixture thread holds one pending question.
    private func hostWithACachedQuestion(failing: Set<String>) -> @Sendable (JSONValue) -> JSONValue? {
        let host = FakeHost.responder(failing: failing)
        let question: JSONValue = [
            "kind": "question", "id": "q-cached", "seq": 300, "state": "pending", "text": "",
            "request": ["id": "q-cached", "question": true, "questions": [["id": "q1", "question": "Ship it?"]]],
        ]
        let entry: JSONValue = [
            "key": .string("[\"\(Fixtures.ship)\",300]"), "seq": 480, "tbl": "turns",
            "row": [
                "thread_id": .string(Fixtures.ship), "seq": 300, "through": 300, "items": 1, "shown": 1,
                "body": ["entries": [question]],
            ],
        ]
        return { frame in
            guard frame["call"]?.stringValue == "turns", frame["args"]?["threadIds"] != nil,
                case .object(var reply)? = host(frame), case .object(var result)? = reply["result"]
            else { return host(frame) }
            result["entries"] = [entry]
            reply["result"] = .object(result)
            return .object(reply)
        }
    }

    private func cachedQuestion(_ store: ThreadStore) -> ItemState? {
        store.transcript(key).items.first { $0.id == "q-cached" }?.state
    }

    @Test func aCachedQuestionIsResolvedOnlyByTheSnapshotOfAConnectedHost() async throws {
        let caches = try folder()
        defer { try? FileManager.default.removeItem(at: caches) }

        let (connected, _) = try await connectedStore(caches: caches, responder: hostWithACachedQuestion(failing: ["transcript_page"]))
        connected.ensureTranscript(key)
        #expect(await eventually { cachedQuestion(connected) == .resolved }, "the host's snapshot lists no such question")
        connected.stop()

        let (offline, socket) = try await connectedStore(caches: caches, responder: FakeHost.responder(failing: ["transcript_page"]))
        defer { offline.stop() }
        socket.drop()
        try #require(await eventually { offline.host(Fixtures.mac)?.online == false })
        offline.ensureTranscript(key)
        #expect(await eventually { cachedQuestion(offline) == .pending }, "nothing says the question was answered")
        let shown = offline.transcript(key).entries.contains { entry in
            if case .item(let item) = entry { return item.id == "q-cached" }
            return false
        }
        #expect(shown, "it shows as the cache holds it")
    }

    @Test func aCachedRequestIsSettledAgainstTheItemsASnapshotLists() {
        let asked = Item(id: "asked", threadId: Fixtures.ship, kind: .question, text: "Ship it?", state: .pending)
        let answered = Item(id: "answered", threadId: Fixtures.ship, kind: .approval, text: "Run it?", state: .pending)
        let prompt = Item(id: "prompt", threadId: Fixtures.ship, kind: .user, text: "Go", state: .complete)
        #expect(TurnCache.settled([asked, answered, prompt], listed: ["asked"]).map(\.state) == [.pending, .resolved, .complete])
        #expect(TurnCache.settled([asked, answered, prompt], listed: nil) == [asked, answered, prompt])
    }

    @Test func cachedRowsBecomeTheItemsTheConversationGroups() throws {
        let entries = try #require(try SyncFixtures.load("turns-newest")["entries"]?.arrayValue)
        let rows = try entries.map { entry in
            String(decoding: try JSONCoding.encoder.encode(entry["row"] ?? .null), as: UTF8.self)
        }
        let items = try TurnCache.items(rows: rows, thread: Fixtures.ship)
        #expect(items.map(\.id) == ["call-2-63", "reply-2"])
        #expect(items.map(\.seq) == [209, 216])
        #expect(items.allSatisfy { $0.threadId == Fixtures.ship })
        #expect(items[0].kind == .tool && items[0].tool == nil && items[0].state == .complete)
        #expect(items[1].kind == .assistant)
        #expect(items[1].text.hasSuffix("A reply l…"), "a text the row cut ends with an ellipsis")
        #expect(TranscriptEntry.blocks(items) == [.work(id: "call-2-63", itemIDs: ["call-2-63"], running: false), .item(items[1])])
    }

    @Test func cachedWorkJoinsAcrossInvisibleRepliesButNotClippedPreviews() throws {
        let row: JSONValue = ["body": ["entries": [
            ["id": "one", "kind": "work", "seq": 1],
            ["id": "gap", "kind": "assistant", "seq": 2, "state": "complete", "text": "\u{2063}"],
            ["id": "two", "kind": "work", "seq": 3, "unfinished": 1],
            ["id": "clipped", "kind": "assistant", "seq": 4, "state": "complete", "text": "\u{2063}", "textBytes": 2048],
        ]]]
        let items = try TurnCache.items(rows: [String(decoding: try JSONCoding.encoder.encode(row), as: UTF8.self)], thread: Fixtures.ship)
        var transcript = TranscriptState()
        transcript.items = Array(items.suffix(2))
        transcript.items = TranscriptReducer.merge(transcript.items, Array(items.prefix(2)))
        #expect(transcript.shown == [.work(id: "one", itemIDs: ["one", "two"], running: true), .item(items[3])])
    }

    @Test func aCachedRowKeepsThatItCutAnApprovalShort() throws {
        let row: JSONValue = ["body": ["entries": [
            ["id": "ap", "seq": 1, "kind": "approval", "state": "pending", "text": "bash\n{\"comm", "textBytes": 2048,
             "request": ["id": "req-ap", "question": false]],
            ["id": "reply", "seq": 2, "kind": "assistant", "state": "complete", "text": "Done", "display": "reply"],
        ]]]
        let items = try TurnCache.items(rows: [String(decoding: try JSONCoding.encoder.encode(row), as: UTF8.self)], thread: Fixtures.ship)
        #expect(items.map(\.textBytes) == [2048, nil])
        #expect(items[0].text.hasSuffix("…"))
        #expect(ApprovalWait.of(items[0], transcript: TranscriptState()) == .loading, "its Allow waits for the whole request")
        #expect(ApprovalWait.of(items[1], transcript: TranscriptState()) == nil)
    }

    @Test func cachedRowsKeepTheDisplayOfTheirItems() throws {
        let row: JSONValue = ["body": ["entries": [
            ["id": "reply", "seq": 1, "kind": "assistant", "state": "complete", "text": "Done", "display": "reply"],
            ["id": "aside", "seq": 2, "kind": "assistant", "state": "complete", "text": "Checking", "display": "background"],
        ]]]
        let items = try TurnCache.items(rows: [String(decoding: try JSONCoding.encoder.encode(row), as: UTF8.self)], thread: Fixtures.ship)
        #expect(items.map(\.display) == ["reply", "background"])
        #expect(TranscriptEntry.blocks(items) == [.item(items[0]), .work(id: "aside", itemIDs: ["aside"], running: false)])
    }
}
