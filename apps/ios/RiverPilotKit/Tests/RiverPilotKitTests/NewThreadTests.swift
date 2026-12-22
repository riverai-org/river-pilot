import Foundation
import Testing

@testable import RiverPilotKit

private final class SlowGate: @unchecked Sendable {
    private let lock = NSLock()
    private var allow = false
    func isAllowed() -> Bool { lock.withLock { allow } }
    func open() { lock.withLock { allow = true } }
}

/// The New Thread sheet's calls: what each sends, which computers take
/// them, and what waits for a computer that is away.
@MainActor
@Suite(.timeLimit(.minutes(1)))
struct NewThreadTests {
    private static let noHosts: JSONValue = ["type": "hosts", "hosts": []]

    private func outbox() -> Outbox {
        Outbox(file: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString).appendingPathComponent("river-pilot-outbox.json"))
    }

    /// A host that also takes `create_thread_with_options` and `list_dir`, unless `old`.
    private static func responder(old: Bool = false, refusing: Bool = false) -> @Sendable (JSONValue) -> JSONValue? {
        let base = FakeHost.responder()
        return { frame in
            guard !old, frame["type"]?.stringValue == "call", let id = frame["id"] else { return base(frame) }
            switch frame["call"]?.stringValue {
            case "create_thread_with_options", "create_thread":
                if refusing { return ["type": "error", "host": .string(Fixtures.mac), "id": id, "error": "Not a directory: /nowhere"] }
                return ["type": "result", "host": .string(Fixtures.mac), "id": id, "result": [:]]
            case "list_dir":
                let path = frame["args"]?["path"]?.stringValue ?? "/Users/me/code"
                return [
                    "type": "result", "host": .string(Fixtures.mac), "id": id,
                    "result": ["path": .string(path), "entries": [["name": "app", "path": .string("\(path)/app"), "isGitRepo": true], ["name": "docs", "path": .string("\(path)/docs")]]],
                ]
            default: return base(frame)
            }
        }
    }

    private func connectedStore(
        outbox: Outbox? = nil, handover: ThreadStore.OutboxHandover? = nil,
        createThreadTimeout: Duration = .seconds(18),
        responder: @escaping @Sendable (JSONValue) -> JSONValue? = NewThreadTests.responder()
    ) async throws -> (ThreadStore, ScriptedSocket) {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = responder
        opener.enqueue(socket)
        let store = ThreadStore(
            relay: RelayClient(connector: opener, timing: storeTiming),
            outbox: outbox,
            handover: handover,
            createThreadTimeout: createThreadTimeout)
        store.start()
        try #require(await eventually { store.connection == .open })
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        return (store, socket)
    }

    private func creations(_ socket: ScriptedSocket) -> [JSONValue] {
        socket.sentFrames.filter { $0["call"]?.stringValue?.hasPrefix("create_thread") == true }
    }

    private func savedThreads(_ outbox: Outbox) async -> [QueuedThread] {
        await outbox.flushed()
        return outbox.loadThreads()
    }

    private let photo = Attachment(path: "/tmp/attachments/a.png", name: "a.png", mediaType: "image/png")

    // MARK: - Arguments

    @Test func aMessageAndAWarpAloneGoAsTheCallEveryComputerServes() {
        let plain = NewThreadRequest(host: "h", id: "n1", request: "r1", prompt: "Add retries", warp: "w1")
        #expect(!plain.hasOptions)
        #expect(plain.call == "create_thread")
        #expect(plain.args == ["id": "n1", "request": "r1", "prompt": "Add retries", "warp": "w1"])
        // Blank options are no options, and a branch means nothing without a worktree.
        let blank = NewThreadRequest(host: "h", id: "n1", request: "r1", prompt: "Go", warp: " ", cwd: "  ", branch: "feature", model: "", effort: "")
        #expect(blank.call == "create_thread")
        #expect(blank.args == ["id": "n1", "request": "r1", "prompt": "Go"])
    }

    @Test func everyOptionGoesInTheShapeTheComputerReads() throws {
        let full = NewThreadRequest(
            host: "h", id: "n1", request: "r1", prompt: "Add retries", warp: "w1", cwd: " /Users/me/code/app ",
            createWorktree: true, branch: " retries ", model: "gpt-6", effort: "high", contextWindow: 1_000_000, attachments: [photo])
        #expect(full.call == "create_thread_with_options")
        #expect(full.args == [
            "id": "n1", "request": "r1", "prompt": "Add retries", "warp": "w1", "cwd": "/Users/me/code/app",
            "createWorktree": true, "branch": "retries", "model": "gpt-6", "effort": "high", "contextWindow": 1_000_000,
            "attachments": [["path": "/tmp/attachments/a.png", "name": "a.png", "mediaType": "image/png"]],
        ])
        for one in [
            NewThreadRequest(host: "h", id: "n", request: "r", prompt: "p", cwd: "/x"),
            NewThreadRequest(host: "h", id: "n", request: "r", prompt: "p", createWorktree: true),
            NewThreadRequest(host: "h", id: "n", request: "r", prompt: "p", model: "m"),
            NewThreadRequest(host: "h", id: "n", request: "r", prompt: "p", effort: "low"),
            NewThreadRequest(host: "h", id: "n", request: "r", prompt: "p", contextWindow: 200_000),
            NewThreadRequest(host: "h", id: "n", request: "r", prompt: "p", attachments: [photo]),
        ] {
            #expect(one.call == "create_thread_with_options")
        }
        let folderOnly = NewThreadRequest(host: "h", id: "n", request: "r", prompt: "p", cwd: "/x")
        #expect(folderOnly.args == ["id": "n", "request": "r", "prompt": "p", "cwd": "/x"], "nothing unset is sent")
        let many = (0..<6).map { Attachment(path: "/tmp/\($0)", name: "\($0)", mediaType: "text/plain") }
        #expect(NewThreadRequest(host: "h", id: "n", request: "r", prompt: "p", attachments: many).attachments.count == 4)
        // What waits in the outbox reads back as it was asked.
        let stored = try JSONDecoder().decode(NewThreadRequest.self, from: JSONEncoder().encode(full))
        #expect(stored == full)
    }

    // MARK: - Sending

    @Test func optionsUseTheNewCallAndAPlainThreadKeepsTheOldOne() async throws {
        let (store, socket) = try await connectedStore()
        defer { store.stop() }
        let options = NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Add retries", cwd: "/Users/me/code/app", model: "gpt-6")
        #expect(try await store.submitThread(options) == .started(ThreadKey(host: Fixtures.mac, thread: "n1")))
        // A retry sends the same IDs.
        _ = try await store.startThread(options)
        let plain = NewThreadRequest(host: Fixtures.mac, id: "n2", request: "r2", prompt: "Plain", warp: "w1")
        _ = try await store.submitThread(plain)
        #expect(creations(socket).map { $0["call"]?.stringValue } == ["create_thread_with_options", "create_thread_with_options", "create_thread"])
        #expect(creations(socket).map { $0["args"] } == [options.args, options.args, ["id": "n2", "request": "r2", "prompt": "Plain", "warp": "w1"]])
        #expect(store.queuedThreads.isEmpty)
    }

    @Test func anOlderComputerTakesAPlainThreadAndSaysToUpdateForOptions() async throws {
        let (store, socket) = try await connectedStore(responder: Self.responder(old: true))
        defer { store.stop() }
        let options = NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Add retries", createWorktree: true)
        await #expect(throws: NewThreadError.updateNeeded) { try await store.submitThread(options) }
        await #expect(throws: NewThreadError.updateNeeded) { try await store.listFolder(host: Fixtures.mac) }
        // The same thread without its options is the call it has always served.
        let plain = NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Add retries")
        #expect(try await store.submitThread(plain) == .started(ThreadKey(host: Fixtures.mac, thread: "n1")))
        #expect(creations(socket).last?["call"]?.stringValue == "create_thread")
        #expect(NewThreadError.isUnknownCall("Proxied phone call `list_dir` is not supported for linked host Studio"))
        #expect(!NewThreadError.isUnknownCall("Not a directory: /nowhere"))
    }

    @Test func aRefusalThatIsNotAnUnknownCallIsTheComputersOwn() async throws {
        let (store, _) = try await connectedStore(responder: Self.responder(refusing: true))
        defer { store.stop() }
        let options = NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Go", cwd: "/nowhere")
        await #expect(throws: RelayError.hostError(call: "create_thread_with_options", host: Fixtures.mac, message: "Not a directory: /nowhere")) {
            try await store.submitThread(options)
        }
    }

    @Test func foldersListAndNameTheFolderAbove() async throws {
        let (store, socket) = try await connectedStore()
        defer { store.stop() }
        let home = try await store.listFolder(host: Fixtures.mac)
        #expect(home.path == "/Users/me/code")
        #expect(home.entries.map(\.name) == ["app", "docs"])
        #expect(home.entries.map(\.isGitRepo) == [true, false])
        let inner = try await store.listFolder(host: Fixtures.mac, path: "/Users/me/code/app")
        #expect(inner.parent == "/Users/me/code")
        let calls = socket.sentFrames.filter { $0["call"]?.stringValue == "list_dir" }
        #expect(calls.map { $0["args"] } == [[:], ["path": "/Users/me/code/app"]])

        #expect(RemoteFolder.parent(of: "/Users/me") == "/Users")
        #expect(RemoteFolder.parent(of: "/Users") == "/")
        #expect(RemoteFolder.parent(of: "/") == nil)
        #expect(RemoteFolder.parent(of: "/Users/me/") == "/Users")
        #expect(RemoteFolder.parent(of: "~/code") == "~")
        #expect(RemoteFolder.parent(of: "C:\\Users\\me") == "C:\\Users")
        #expect(RemoteFolder.parent(of: "C:\\Users") == "C:\\")
        #expect(RemoteFolder.parent(of: "C:\\") == nil)
        #expect(RemoteFolder.name(of: "/Users/me/code/app") == "app")
    }

    // MARK: - A computer that is away

    @Test func aThreadForAComputerThatIsAwayWaitsAndGoesWithItsIDsWhenItReturns() async throws {
        let outbox = outbox()
        let (store, socket) = try await connectedStore(outbox: outbox)
        defer { store.stop() }
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        #expect(store.queuesNewThreads(host: Fixtures.mac))

        let first = NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Offline one", cwd: "/Users/me/code/app")
        let second = NewThreadRequest(host: Fixtures.mac, id: "n2", request: "r2", prompt: "Offline two", warp: "w1")
        #expect(try await store.submitThread(first) == .queued)
        #expect(try await store.submitThread(second) == .queued)
        #expect(try await store.submitThread(first) == .queued, "asking again keeps one")
        #expect(store.queuedThreads.map(\.id) == ["n1", "n2"])
        #expect(creations(socket).isEmpty)
        #expect(await savedThreads(outbox).map(\.request) == [first, second])

        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.queuedThreads.isEmpty })
        #expect(creations(socket).map { $0["call"]?.stringValue } == ["create_thread_with_options", "create_thread"])
        #expect(creations(socket).map { $0["args"] } == [first.args, second.args])
        #expect(await savedThreads(outbox).isEmpty, "a started thread leaves the file")
        #expect(!store.queuesNewThreads(host: Fixtures.mac), "a computer that is here is asked directly")
    }

    @Test func aQueuedThreadOutlivesTheAppAndAStoreThatReplacesIt() async throws {
        let outbox = outbox()
        let (first, socket) = try await connectedStore(outbox: outbox)
        socket.deliver(Self.noHosts)
        try #require(await eventually { first.host(Fixtures.mac)?.online == false })
        let asked = NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Later", model: "gpt-6")
        #expect(try await first.submitThread(asked) == .queued)
        let handover = first.stopHandingOver()

        let (second, replaced) = try await connectedStore(outbox: outbox, handover: handover)
        try #require(await eventually { second.queuedThreads.isEmpty })
        #expect(creations(replaced).map { $0["args"] } == [asked.args])
        second.stop()

        // A relaunch reads the file.
        await outbox.flushed()
        outbox.saveThreads([QueuedThread(request: asked, at: Date())]) { _ in }
        await outbox.flushed()
        let relaunched = ThreadStore(relay: RelayClient(connector: ScriptedOpener(), timing: storeTiming), outbox: outbox)
        defer { relaunched.stop() }
        #expect(relaunched.queuedThreads.map(\.request) == [asked])
    }

    @Test func aQueuedThreadTheComputerRefusesStaysWithWhyUntilDiscarded() async throws {
        let outbox = outbox()
        let (store, socket) = try await connectedStore(outbox: outbox, responder: Self.responder(old: true))
        defer { store.stop() }
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        let options = NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Needs the new call", createWorktree: true, branch: "b")
        let plain = NewThreadRequest(host: Fixtures.mac, id: "n2", request: "r2", prompt: "Plain")
        _ = try await store.submitThread(options)
        _ = try await store.submitThread(plain)

        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.queuedThreads.map(\.id) == ["n1"] && store.queuedThreads.first?.error != nil })
        #expect(store.queuedThreads.first?.error == NewThreadError.updateNeeded.localizedDescription)
        #expect(creations(socket).last?["args"] == plain.args, "a refused thread does not hold back the next")
        #expect(await savedThreads(outbox).first?.error != nil)

        store.discardQueuedThread("n1")
        #expect(store.queuedThreads.isEmpty)
        #expect(await savedThreads(outbox).isEmpty)
    }

    @Test func offlineQueuedThreadWithImplicitFallbackCwdFallsBackOnLegacyHostWhileExplicitCwdRefuses() async throws {
        let outbox = outbox()
        let (store, socket) = try await connectedStore(outbox: outbox, responder: Self.responder(old: true))
        defer { store.stop() }
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })

        let implicit = NewThreadRequest(host: Fixtures.mac, id: "n-imp", request: "r-imp", prompt: "In ~", fallbackCwd: "~")
        let explicit = NewThreadRequest(host: Fixtures.mac, id: "n-exp", request: "r-exp", prompt: "In /chosen", cwd: "/chosen")
        #expect(try await store.submitThread(implicit) == .queued)
        #expect(try await store.submitThread(explicit) == .queued)

        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.queuedThreads.map(\.id) == ["n-exp"] && store.queuedThreads.first?.error != nil })
        #expect(store.queuedThreads.first?.error == NewThreadError.updateNeeded.localizedDescription)
        let plainCalls = socket.sentFrames.filter { $0["call"]?.stringValue == "create_thread" }
        #expect(plainCalls.map { $0["args"] } == [["id": "n-imp", "request": "r-imp", "prompt": "In ~"]])
    }

    @Test func queuedThreadTimeoutRetriesWithSameIdsSurfacesErrorAndKeepsPartiallyCreatedThreadsRetryable() async throws {
        let gate = SlowGate()
        let outbox = outbox()
        let base = Self.responder()
        let (store, socket) = try await connectedStore(
            outbox: outbox,
            createThreadTimeout: .milliseconds(60),
            responder: { frame in
                if frame["type"]?.stringValue == "call",
                   frame["call"]?.stringValue == "create_thread",
                   frame["args"]?["id"]?.stringValue == "n-slow",
                   !gate.isAllowed()
                {
                    // Delay / drop the reply while keeping the connection open!
                    return nil
                }
                return base(frame)
            })
        defer { store.stop() }

        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })

        let first = NewThreadRequest(host: Fixtures.mac, id: "n-slow", request: "r-slow", prompt: "Slow one")
        let second = NewThreadRequest(host: Fixtures.mac, id: "n-fast", request: "r-fast", prompt: "Fast two")
        #expect(try await store.submitThread(first) == .queued)
        #expect(try await store.submitThread(second) == .queued)

        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually {
            store.queuedThreads.map(\.id) == ["n-slow"] && store.queuedThreads.first?.error != nil
        })
        #expect(store.queuedThreads.first?.error == NewThreadError.timedOut.localizedDescription)
        let sentIDs = creations(socket).compactMap { $0["args"]?["id"]?.stringValue }
        #expect(sentIDs == ["n-slow", "n-slow", "n-fast"], "retries n-slow once with same IDs, then drains n-fast")

        // A partially created thread row arriving before its initial message advanced (and across reconnect)
        // must NOT discard `n-slow` from `queuedThreads`: it remains retryable with its exact `(id, request)`!
        socket.deliver([
            "type": "event",
            "host": .string(Fixtures.mac),
            "event": "river-pilot-event",
            "payload": [
                "kind": "thread",
                "threadId": "n-slow",
                "thread": [
                    "id": "n-slow",
                    "title": "New thread",
                    "cwd": "/Users/me/code",
                    "model": "gpt-6",
                    "status": "idle",
                    "unread": false,
                    "placement": "active",
                    "position": 0,
                ],
            ],
        ])
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        #expect(store.queuedThreads.map(\.request) == [first], "partially created thread remains retryable across reconnect")

        gate.open()
        store.retryQueuedThread("n-slow")
        try #require(await eventually { store.queuedThreads.isEmpty })
        let finalCall = try #require(creations(socket).last)
        #expect(finalCall["args"] == first.args)
    }

    /// Holds one write of the queued threads, and can make every write of them fail.
    private final class Writes: @unchecked Sendable {
        private let lock = NSLock()
        private var armed = false
        private var held = false
        private var blocked: URL?
        private let gate = DispatchSemaphore(value: 0)

        var isHolding: Bool { lock.withLock { held } }
        func hold() { lock.withLock { armed = true } }
        func release() { gate.signal() }
        /// From the next write on, the outbox's folder is a file, so nothing can be written in it.
        func fail(in folder: URL) { lock.withLock { blocked = folder } }

        func beforeWrite() {
            let (wait, folder) = lock.withLock {
                defer { armed = false }
                if armed { held = true }
                return (armed, blocked)
            }
            if wait { gate.wait() }
            guard let folder else { return }
            try? FileManager.default.removeItem(at: folder)
            try? Data().write(to: folder)
        }
    }

    @Test func aThreadWhoseComputerReturnsWhileItIsSavedStartsOnlyOnceItIsKept() async throws {
        // Kept: the computer returns during the write, and the thread starts after it.
        let writes = Writes()
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let outbox = Outbox(file: folder.appendingPathComponent("river-pilot-outbox.json"), beforeWrite: { writes.beforeWrite() })
        let (store, socket) = try await connectedStore(outbox: outbox)
        defer { store.stop() }
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        let kept = NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Kept")
        writes.hold()
        let asking = Task { try await store.submitThread(kept) }
        try #require(await eventually { writes.isHolding })
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 && store.hasCurrentSnapshot(Fixtures.mac) })
        #expect(store.queuedThreads.map(\.id) == ["n1"])
        #expect(creations(socket).isEmpty, "nothing starts before the file holds it")
        writes.release()
        #expect(try await asking.value == .queued)
        try #require(await eventually { store.queuedThreads.isEmpty })
        #expect(creations(socket).map { $0["args"] } == [kept.args])

        // Not kept: the write fails after the computer returned, and its computer never hears of it.
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        let lost = NewThreadRequest(host: Fixtures.mac, id: "n2", request: "r2", prompt: "Lost")
        writes.hold()
        writes.fail(in: folder)
        let refused = Task { try await store.submitThread(lost) }
        try #require(await eventually { writes.isHolding })
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 3 && store.hasCurrentSnapshot(Fixtures.mac) })
        #expect(creations(socket).count == 1)
        writes.release()
        await #expect(throws: NewThreadError.self) { try await refused.value }
        #expect(store.queuedThreads.isEmpty)
        // A later thread, started directly, is the only other one the computer hears of.
        let direct = NewThreadRequest(host: Fixtures.mac, id: "n3", request: "r3", prompt: "Direct")
        _ = try await store.submitThread(direct)
        #expect(creations(socket).map { $0["args"]?["id"]?.stringValue } == ["n1", "n3"])
    }

    @Test func aQueuedThreadWhoseDiscardIsNotSavedComesBackAndIsNotStarted() async throws {
        let writes = Writes()
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let outbox = Outbox(file: folder.appendingPathComponent("river-pilot-outbox.json"), beforeWrite: { writes.beforeWrite() })
        let (store, socket) = try await connectedStore(outbox: outbox)
        defer { store.stop() }
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        let first = NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Discarded")
        let second = NewThreadRequest(host: Fixtures.mac, id: "n2", request: "r2", prompt: "Wanted")
        _ = try await store.submitThread(first)
        _ = try await store.submitThread(second)
        #expect(await savedThreads(outbox).map(\.id) == ["n1", "n2"])

        writes.fail(in: folder)
        store.discardQueuedThread("n1")
        #expect(store.queuedThreads.map(\.id) == ["n2"])
        try #require(await eventually { store.queuedThreads.map(\.id) == ["n1", "n2"] })
        #expect(store.queuedThreads[0].error?.hasPrefix("Not deleted") == true, "the file still holds it, so the user is told")

        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.queuedThreads.map(\.id) == ["n1"] })
        #expect(creations(socket).map { $0["args"] } == [second.args], "the discarded thread is not started")
    }

    @Test func aQueuedThreadTakenOverStartsOnlyOnceTheNewStoreHasSavedIt() async throws {
        let writes = Writes()
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let outbox = Outbox(file: folder.appendingPathComponent("river-pilot-outbox.json"), beforeWrite: { writes.beforeWrite() })
        let (first, away) = try await connectedStore(outbox: outbox)
        away.deliver(Self.noHosts)
        try #require(await eventually { first.host(Fixtures.mac)?.online == false })
        let asked = NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Later")
        _ = try await first.submitThread(asked)
        let handover = first.stopHandingOver()

        writes.hold()
        let (second, socket) = try await connectedStore(outbox: outbox, handover: handover)
        defer { second.stop() }
        try #require(await eventually { writes.isHolding && second.hasCurrentSnapshot(Fixtures.mac) })
        #expect(creations(socket).isEmpty)
        writes.release()
        try #require(await eventually { second.queuedThreads.isEmpty })
        #expect(creations(socket).map { $0["args"] } == [asked.args])
    }

    /// The ID of the one call a test leaves unanswered.
    private final class HeldCall: @unchecked Sendable {
        private let lock = NSLock()
        private var held: JSONValue?
        var id: JSONValue? { lock.withLock { held } }
        /// Takes `id` if none is held yet.
        func take(_ id: JSONValue) -> Bool {
            lock.withLock {
                guard held == nil else { return false }
                held = id
                return true
            }
        }
    }

    /// The call that starts a queued thread fails after a newer sync has
    /// landed. That sync's own drain found the call still under way, so
    /// nothing else would send the thread again on this connection.
    @Test func aQueuedThreadWhoseCallFailsAfterANewerSyncIsSentAgain() async throws {
        let held = HeldCall()
        let answering = Self.responder()
        let (store, socket) = try await connectedStore(
            outbox: outbox(),
            responder: { frame in
                guard frame["call"]?.stringValue == "create_thread", let id = frame["id"], held.take(id) else { return answering(frame) }
                return nil
            })
        defer { store.stop() }
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        let asked = NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Later")
        #expect(try await store.submitThread(asked) == .queued)

        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { self.creations(socket).count == 1 })
        let generation = try #require(store.host(Fixtures.mac)?.syncGeneration)
        store.resync(host: Fixtures.mac)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == generation + 1 && store.hasCurrentSnapshot(Fixtures.mac) })
        #expect(creations(socket).count == 1, "the newer sync sends nothing while the first call is under way")
        #expect(store.queuedThreads.map(\.id) == ["n1"])

        socket.deliver(["type": "error", "host": .string(Fixtures.mac), "id": try #require(held.id), "error": "This River Pilot is restarting"])
        try #require(await eventually { store.queuedThreads.isEmpty })
        #expect(creations(socket).map { $0["args"] } == [asked.args, asked.args], "sent again, with the IDs it has")
    }

    @Test func withNoOutboxAThreadForAnAbsentComputerIsRefused() async throws {
        let (store, socket) = try await connectedStore()
        defer { store.stop() }
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        #expect(!store.queuesNewThreads(host: Fixtures.mac))
        await #expect(throws: StoreError.hostNotReady) {
            try await store.submitThread(NewThreadRequest(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Go"))
        }
        #expect(store.queuedThreads.isEmpty)
    }

    // MARK: - Folders on the phone

    @Test func recentFoldersStayPerComputerNewestFirst() throws {
        let suite = "new-thread-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        RecentFolders.record("/a", host: "h1", in: defaults)
        RecentFolders.record("/b", host: "h1", in: defaults)
        RecentFolders.record("/a", host: "h1", in: defaults)
        RecentFolders.record("  ", host: "h1", in: defaults)
        RecentFolders.record("/c", host: "h2", in: defaults)
        #expect(RecentFolders.load(defaults, host: "h1") == ["/a", "/b"])
        #expect(RecentFolders.load(defaults, host: "h2") == ["/c"])
        #expect(RecentFolders.adding("/new", to: (0..<20).map { "/\($0)" }).count == RecentFolders.limit)

        let threads = [
            RiverPilotThread(id: "1", title: "", cwd: "/b", model: "", lastUsedAt: "2026-01-01T00:00:00Z", status: .idle, warp: "w"),
            RiverPilotThread(id: "2", title: "", cwd: "/repo/Training", model: "", lastUsedAt: "2026-02-01T00:00:00Z", status: .idle, warp: "w"),
            RiverPilotThread(id: "3", title: "", cwd: "/other", model: "", lastUsedAt: "2026-03-01T00:00:00Z", status: .idle),
        ]
        #expect(RecentFolders.listed(recents: ["/a", "/b"], threads: threads) == ["/a", "/b", "/other", "/repo/Training"])
        #expect(RecentFolders.listed(recents: ["/a", "/b"], threads: threads, query: "train") == ["/repo/Training"])
        #expect(RecentFolders.warpFolder("w", threads: threads) == "/repo/Training")
        #expect(RecentFolders.warpFolder(nil, threads: threads) == nil)
        #expect(RecentFolders.warpFolder("none", threads: threads) == nil)
    }

    // MARK: - The sample computer

    @Test func theSampleComputerListsFoldersAndStartsAThreadWithOptions() async throws {
        var sample = SampleHost(now: Date())
        let top = try sample.answer("list_dir", [:]).result.decode(RemoteFolder.self)
        #expect(top.path == "/Users/sam/code")
        #expect(top.entries.map(\.name) == ["evals", "infra", "training", "website"])
        #expect(top.entries.map(\.isGitRepo) == [true, true, true, true])
        let inner = try sample.answer("list_dir", ["path": "~/code/training/"]).result.decode(RemoteFolder.self)
        #expect(inner.path == "/Users/sam/code/training")
        #expect(inner.entries.first?.path == "/Users/sam/code/training/configs")
        #expect(throws: SampleHost.Refusal.self) { try sample.answer("list_dir", ["path": "/etc"]) }
        #expect(throws: SampleHost.Refusal.self) { try sample.answer("list_dir", ["path": "/Users/sam/.ssh"]) }

        let asked = NewThreadRequest(
            host: SampleComputer.hostId, id: "5a000000-0000-4000-8000-0000000000fe", request: "first", prompt: "Plot the loss curve",
            cwd: "/Users/sam/code/evals", model: "sample-model", effort: "low", contextWindow: 400_000, attachments: [photo])
        let reply = try sample.answer(asked.call, asked.args)
        let thread = try #require(reply.events.compactMap(\.thread).first)
        #expect(thread.cwd == "/Users/sam/code/evals")
        #expect(thread.model == "sample-model")
        #expect(thread.effort == "low")
        #expect(thread.contextWindow == 400_000)
        #expect(reply.events.compactMap(\.item).first?.attachments == [photo])
        // A retry finishes the same thread.
        #expect(try sample.answer(asked.call, asked.args).events.isEmpty)

        let tree = NewThreadRequest(host: SampleComputer.hostId, id: "5a000000-0000-4000-8000-0000000000fd", request: "second", prompt: "Branch", createWorktree: true, branch: "loss-plot")
        #expect(try sample.answer(tree.call, tree.args).events.compactMap(\.thread).first?.cwd.hasSuffix("/loss-plot") == true)
    }
}
