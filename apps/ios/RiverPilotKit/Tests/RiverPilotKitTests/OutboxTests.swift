import Foundation
import Testing

@testable import RiverPilotKit

/// A hang guard only: the waits here are event-driven, with no polling and
/// no deadline, so a passing test depends on no clock. This names a test
/// whose wait never ends instead of letting it run to the CI job's timeout;
/// a minute is Swift Testing's smallest time limit.
@Suite(.timeLimit(.minutes(1)))
@MainActor
struct OutboxTests {
    private let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
    private static let noHosts: JSONValue = ["type": "hosts", "hosts": []]

    final class FixedClock: @unchecked Sendable {
        private let lock = NSLock()
        private var now = Date()
        var date: Date {
            get { lock.withLock { now } }
            set { lock.withLock { now = newValue } }
        }
    }

    final class Flag: @unchecked Sendable {
        private let lock = NSLock()
        private var on = false
        var value: Bool {
            get { lock.withLock { on } }
            set {
                lock.withLock { on = newValue }
                Changes.shared.record()
            }
        }
    }

    private func outbox() -> Outbox {
        Outbox(file: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString).appendingPathComponent("river-pilot-outbox.json"))
    }

    private func connectedStore(
        outbox: Outbox, handover: ThreadStore.OutboxHandover? = nil, caches: URL? = nil, clock: FixedClock = FixedClock(),
        responder: @escaping @Sendable (JSONValue) -> JSONValue? = FakeHost.responder(),
        sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) }
    ) async throws -> (ThreadStore, ScriptedSocket) {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = responder
        opener.enqueue(socket)
        let relay = RelayClient(connector: opener, timing: storeTiming, sleep: sleep)
        let store = ThreadStore(
            relay: relay, cacheDirectory: caches, outbox: outbox, handover: handover, commandRetry: .milliseconds(50),
            now: { clock.date })
        store.start()
        try #require(await eventually { store.connection == .open })
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        return (store, socket)
    }

    private func commands(_ socket: ScriptedSocket) -> [JSONValue] {
        socket.sentFrames.filter { $0["call"]?.stringValue == "command" }.compactMap { $0["args"] }
    }

    /// The numbers of the snapshot calls for the Mac, in any order.
    private func macSnapshots(_ socket: ScriptedSocket) -> [Int] {
        socket.sentFrames.filter { $0["call"]?.stringValue == "snapshot" && $0["host"]?.stringValue == Fixtures.mac }
            .compactMap { $0["id"]?.numberValue.map(Int.init) }
    }

    /// The numbers of every call that has reached the socket.
    private func callNumbers(_ socket: ScriptedSocket) -> Set<Int> {
        Set(socket.sentFrames.compactMap { $0["id"]?.numberValue.map(Int.init) })
    }

    private func saved(_ outbox: Outbox) async throws -> [Outbox.Entry] {
        await outbox.flushed()
        guard FileManager.default.fileExists(atPath: outbox.file.path) else { return [] }
        return try JSONDecoder().decode([Outbox.Entry].self, from: Data(contentsOf: outbox.file))
    }

    private func waiting(_ store: ThreadStore, _ id: String) -> Bool {
        store.pending[key]?.first { $0.id == id }.map { store.isWaiting($0, in: key) } == true
    }

    private func echo(_ request: String) -> JSONValue {
        [
            "type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-event",
            "payload": [
                "kind": "item", "threadId": .string(Fixtures.ship),
                "item": ["id": .string(request), "threadId": .string(Fixtures.ship), "kind": "user", "text": "offline", "state": "complete", "seq": 50],
            ],
        ]
    }

    @Test func sendsWithNoHostShowAtOnceAndGoOneAtATimeInOrderWhenItReturns() async throws {
        let outbox = outbox()
        let host = FakeHost.responder()
        let held = Held()
        let (store, socket) = try await connectedStore(outbox: outbox) { frame in
            guard frame["call"]?.stringValue == "command", held.frame == nil else { return host(frame) }
            held.store(frame)
            return nil
        }
        defer { store.stop() }
        store.ensureTranscript(key)
        try #require(await eventually { store.transcript(key).loaded })
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        #expect(store.queuesSends(key), "Send works with the host away")

        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "offline", request: "offline-1", delivery: .queue)
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "offline", request: "offline-2", delivery: .queue)
        #expect(store.pending[key]?.map(\.id) == ["offline-1", "offline-2"])
        #expect(waiting(store, "offline-1") && waiting(store, "offline-2"))
        #expect(store.pending[key]?.allSatisfy { $0.error == nil } == true)
        #expect(commands(socket).isEmpty)
        #expect(try await saved(outbox).map(\.send.id) == ["offline-1", "offline-2"])

        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { held.frame != nil })
        #expect(commands(socket).count == 1, "a thread's second send waits for its first")
        #expect(!waiting(store, "offline-1"), "in flight")
        let first = try #require(held.frame?["id"])
        socket.deliver(["type": "result", "host": .string(Fixtures.mac), "id": first, "result": [:]])
        try #require(await eventually { commands(socket).count == 2 })
        let requests = commands(socket).map { $0["action"]?["request"]?.stringValue }
        #expect(requests == ["offline-1", "offline-2"])
        #expect(await eventually { store.pending[key] == nil }, "an answered send leaves")
        #expect(try await saved(outbox).isEmpty, "an answered command leaves the outbox")
    }

    @Test func aCommandTheHostIsSlowToAnswerGoesOnceAndWaitsForItsAnswer() async throws {
        let clock = ManualClock()
        let host = FakeHost.responder()
        let held = Held()
        let (store, socket) = try await connectedStore(
            outbox: outbox(),
            responder: { frame in
                guard frame["call"]?.stringValue == "command" else { return host(frame) }
                held.store(frame)
                return nil
            }, sleep: { try await clock.sleep(for: $0) })
        defer { store.stop() }
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "slow", request: "slow-1", delivery: .queue)
        try #require(await eventually { held.frame != nil })
        // Two minutes on the client's clock, ten seconds at a time, each step
        // taken while no ping waits for its pong: the socket answers them all.
        let timing = RelayTiming()
        for _ in 0..<12 {
            try #require(await eventually { clock.sleeping.contains(timing.pingEvery) && !clock.sleeping.contains(timing.pongTimeout) })
            clock.advance(by: .seconds(10))
        }
        try #require(await eventually { clock.sleeping.contains(timing.pingEvery) && !clock.sleeping.contains(timing.pongTimeout) })
        #expect(store.connection == .open)
        #expect(commands(socket).count == 1, "a command in flight is not sent again")
        #expect(store.pending[key]?.first?.error == nil, "the send waits in flight")
        let id = try #require(held.frame?["id"])
        socket.deliver(["type": "result", "host": .string(Fixtures.mac), "id": id, "result": [:]])
        try #require(await eventually { store.pending[key] == nil })
        #expect(commands(socket).count == 1)
    }

    @Test func aCommandThatFailsAfterAResyncGoesAgainInTheNewSync() async throws {
        let host = FakeHost.responder()
        let held = Held()
        let (store, socket) = try await connectedStore(outbox: outbox()) { frame in
            guard frame["call"]?.stringValue == "command", held.frame == nil else { return host(frame) }
            held.store(frame)
            return nil
        }
        defer { store.stop() }
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "resynced", request: "resynced-1", delivery: .queue)
        try #require(await eventually { held.frame != nil })
        store.resync(host: Fixtures.mac)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        let first = try #require(held.frame?["id"])
        socket.deliver(["type": "error", "host": .string(Fixtures.mac), "id": first, "error": "River Pilot host reconnected before answering"])
        try #require(await eventually { store.pending[key] == nil })
        #expect(commands(socket).count == 2)
        #expect(store.pending[key]?.first?.error == nil)
    }

    @Test func stoppingTheStoreWithACommandInFlightKeepsItForTheNextLaunch() async throws {
        let outbox = outbox()
        let host = FakeHost.responder()
        let held = Held()
        let (store, socket) = try await connectedStore(outbox: outbox) { frame in
            guard frame["call"]?.stringValue == "command" else { return host(frame) }
            held.store(frame)
            return nil
        }
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "stopped", request: "stopped-1", delivery: .queue)
        try #require(await eventually { held.frame != nil })
        store.stop()
        #expect(await eventually { waiting(store, "stopped-1") })
        #expect(commands(socket).count == 1, "a stopped store sends nothing more")
        #expect(try await saved(outbox).map(\.send.id) == ["stopped-1"])
    }

    @Test(arguments: [["repeated": true], ["request": "repeated-1"]] as [JSONValue])
    func anAnsweredSendLeavesWithoutAnEcho(answer: JSONValue) async throws {
        let outbox = outbox()
        let host = FakeHost.responder()
        let (store, socket) = try await connectedStore(outbox: outbox) { frame in
            guard frame["call"]?.stringValue == "command", let id = frame["id"] else { return host(frame) }
            return ["type": "result", "host": .string(Fixtures.mac), "id": id, "result": answer]
        }
        defer { store.stop() }
        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "ran before", request: "repeated-1", delivery: .queue).value
        #expect(commands(socket).count == 1)
        #expect(store.pending[key] == nil, "a repeat brings no new item to echo")
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func clearingTheCacheLeavesTheOutboxAlone() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let caches = root.appendingPathComponent("river-pilot-sync", isDirectory: true)
        try FileManager.default.createDirectory(at: caches, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let outbox = Outbox(file: root.appendingPathComponent("river-pilot-outbox.json"))
        let (store, socket) = try await connectedStore(outbox: outbox, caches: caches)
        defer { store.stop() }
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "kept", request: "kept-1", delivery: .queue)
        #expect(try await saved(outbox).map(\.send.id) == ["kept-1"])

        try await store.clearCache()

        #expect(try await saved(outbox).map(\.send.id) == ["kept-1"], "Clear cache never touches unsent messages")
        #expect(waiting(store, "kept-1"))
    }

    final class Counter: @unchecked Sendable {
        private let lock = NSLock()
        private var count = 0
        func next() -> Int { lock.withLock { count += 1; return count } }
    }

    @Test func aCommandTheHostIsStillRunningGoesAgainWithBackoffAndIsNeverRefused() async throws {
        let host = FakeHost.responder()
        let attempts = Counter()
        let (store, socket) = try await connectedStore(outbox: outbox()) { frame in
            guard frame["call"]?.stringValue == "command", let id = frame["id"] else { return host(frame) }
            guard attempts.next() > 4 else {
                return ["type": "error", "host": .string(Fixtures.mac), "id": id, "error": "command still in progress: busy"]
            }
            return ["type": "result", "host": .string(Fixtures.mac), "id": id, "result": [:]]
        }
        defer { store.stop() }
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "busy", request: "busy-1", delivery: .queue)
        try #require(await eventually { commands(socket).count >= 3 })
        #expect(store.pending[key]?.first?.error == nil, "a command still running is never refused")
        try #require(await eventually { store.pending[key] == nil })
        #expect(Set(commands(socket).map { $0["command"] }).count == 1, "every repeat is the same command")
    }

    @Test func aSendBeforeTheLiveSnapshotWaitsInTheOutboxWhateverASavedListSays() async throws {
        let caches = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: caches, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: caches) }
        let outbox = outbox()
        let host = FakeHost.responder()
        let noCommands: @Sendable (JSONValue) -> JSONValue? = { frame in
            guard frame["call"]?.stringValue == "snapshot", case .object(var reply)? = host(frame),
                case .object(var result)? = reply["result"], case .object(var capabilities)? = result["capabilities"]
            else { return host(frame) }
            capabilities["commands"] = nil
            result["capabilities"] = .object(capabilities)
            reply["result"] = .object(result)
            return .object(reply)
        }
        let (first, _) = try await connectedStore(outbox: outbox, caches: caches, responder: noCommands)
        first.saveSidebars()
        first.stop()
        SavedSidebar.writer.sync {}

        let held = Held()
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = { frame in
            guard frame["call"]?.stringValue == "snapshot" else { return host(frame) }
            held.store(frame)
            return nil
        }
        opener.enqueue(socket)
        let second = ThreadStore(
            relay: RelayClient(connector: opener, timing: storeTiming),
            cacheDirectory: caches, outbox: outbox)
        defer { second.stop() }
        try #require(second.host(Fixtures.mac)?.snapshot != nil, "the saved list is loaded")
        second.start()
        try #require(await eventually { second.connection == .open })
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { held.frame != nil })
        second.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "before the snapshot", request: "cached-1", delivery: .queue)
        #expect(second.pending[key]?.first?.command != nil, "it waits in the outbox")
        #expect(!socket.sentFrames.contains { $0["call"]?.stringValue == "act" })
        #expect(commands(socket).isEmpty)
    }

    @Test func aReplyKeptBeforeAnOldHostsSnapshotGoesAsTheBareAction() async throws {
        let outbox = outbox()
        let host = Self.withoutCommands(FakeHost.responder())
        let held = Held()
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = { frame in
            guard frame["call"]?.stringValue == "snapshot", held.frame == nil else { return host(frame) }
            held.store(frame)
            return nil
        }
        opener.enqueue(socket)
        let store = ThreadStore(
            relay: RelayClient(connector: opener, timing: storeTiming), outbox: outbox)
        defer { store.stop() }
        store.start()
        #expect(await eventually { store.connection == .open })
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { held.frame != nil })
        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "reply", request: "old-host-1", delivery: .queue).value
        let frame = try #require(held.frame)
        socket.deliver(try #require(host(frame)))
        try #require(await eventually { store.pending[key] == nil }, "a send no command carried yet falls back to today's act")
        let bare = socket.sentFrames.contains { $0["call"]?.stringValue == "act" && $0["args"]?["action"]?["request"]?.stringValue == "old-host-1" }
        #expect(bare)
        #expect(commands(socket).isEmpty)
        #expect(try await saved(outbox).isEmpty)
    }

    /// Holds the outbox writes made once armed, until released.
    private final class HeldWrites: @unchecked Sendable {
        private let lock = NSLock()
        private var armed = false
        private var skipping = 0
        private var holding = false
        private let gate = DispatchSemaphore(value: 0)

        /// Holds the write after the next `skipping` ones.
        func arm(skipping: Int = 0) {
            lock.withLock {
                armed = true
                self.skipping = skipping
            }
        }
        var isHolding: Bool { lock.withLock { holding } }

        /// On the writer queue, before each write.
        func beforeWrite() {
            let hold = lock.withLock {
                guard armed else { return false }
                guard skipping == 0 else {
                    skipping -= 1
                    return false
                }
                armed = false
                holding = true
                return true
            }
            guard hold else { return }
            Changes.shared.record()
            gate.wait()
            lock.withLock { holding = false }
            Changes.shared.record()
        }

        func release() { gate.signal() }
    }

    @Test func aStoreReplacingAnotherStartsFromItsSendsWithoutWaitingForTheFile() async throws {
        let held = HeldWrites()
        let outbox = Outbox(
            file: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
                .appendingPathComponent("river-pilot-outbox.json"),
            beforeWrite: { held.beforeWrite() })
        let (first, dropped) = try await connectedStore(outbox: outbox)
        dropped.drop()
        try #require(await eventually { first.connection != .open })
        held.arm()
        first.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "earlier", request: "earlier-1", delivery: .queue)
        try #require(await eventually { held.isHolding }, "the old store's write is held")
        // If building the new store waited for that write, this would never
        // return: a deadlock breaker releases it, and the check below fails.
        DispatchQueue.global().asyncAfter(deadline: .now() + .seconds(Int(hangGuard.components.seconds))) { held.release() }
        let handover = first.stopHandingOver()
        let second = ThreadStore(
            relay: RelayClient(connector: ScriptedOpener(), timing: storeTiming),
            outbox: outbox, handover: handover)
        defer { second.stop() }
        #expect(held.isHolding, "the new store was built while the old store's write was still held")
        #expect(second.pending[ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)]?.map(\.id) == ["earlier-1"])
        held.release()
        #expect(try await saved(outbox).map(\.send.id) == ["earlier-1"], "the file keeps the send")
    }

    @Test func aStoreReplacingAnotherSendsNothingItTookOverUntilItHasSavedIt() async throws {
        let held = HeldWrites()
        let outbox = Outbox(
            file: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
                .appendingPathComponent("river-pilot-outbox.json"),
            beforeWrite: { held.beforeWrite() })
        let (first, _) = try await connectedStore(outbox: outbox)
        // The send's own save lands; the write that records it as attempted is held.
        held.arm(skipping: 1)
        first.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "earlier", request: "earlier-1", delivery: .queue)
        try #require(await eventually { held.isHolding }, "the write recording the attempt is held")
        try #require(first.pending[key]?.first?.attempted == true)
        DispatchQueue.global().asyncAfter(deadline: .now() + .seconds(Int(hangGuard.components.seconds))) { held.release() }
        let handover = first.stopHandingOver()
        let (second, socket) = try await connectedStore(outbox: outbox, handover: handover)
        defer { second.stop() }
        #expect(second.pending[key]?.first?.attempted == true)
        // Connected and synced, so ready to send: only this store's own save
        // holds the command back. The store takes up a send as its sync
        // becomes ready, on the main actor, before the wait for that sync
        // returns: it has not taken this one up.
        #expect(waiting(second, "earlier-1"), "the store holds back a command it has not saved")
        // On the wire: the client numbers each call as it is made, so a
        // command made before a resync's snapshot call has a lower number.
        // Once every call numbered below that snapshot has reached the
        // socket, such a command has too.
        second.resync(host: Fixtures.mac)
        try #require(await eventually { macSnapshots(socket).count == 2 })
        let resync = try #require(macSnapshots(socket).max())
        try #require(await eventually { Set(1..<resync).isSubset(of: callNumbers(socket)) })
        #expect(commands(socket).isEmpty, "nothing goes before this store has saved it")
        #expect(held.isHolding)
        held.release()
        #expect(await eventually { commands(socket).count == 1 }, "it goes once saved")
    }

    @Test func aSaveThatFailsAfterAHandoverShowsOnTheStoreThatTookTheSends() async throws {
        let held = HeldWrites()
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let outbox = Outbox(file: root.appendingPathComponent("river-pilot-outbox.json"), beforeWrite: { held.beforeWrite() })
        let (first, dropped) = try await connectedStore(outbox: outbox)
        dropped.drop()
        try #require(await eventually { first.connection != .open })
        held.arm()
        first.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "earlier", request: "earlier-1", delivery: .queue)
        try #require(await eventually { held.isHolding })
        DispatchQueue.global().asyncAfter(deadline: .now() + .seconds(Int(hangGuard.components.seconds))) { held.release() }
        let handover = first.stopHandingOver()
        let second = ThreadStore(
            relay: RelayClient(connector: ScriptedOpener(), timing: storeTiming),
            outbox: outbox, handover: handover)
        defer { second.stop() }
        // From here the disk refuses every write: a file stands where the folder was.
        try? FileManager.default.removeItem(at: root)
        try Data().write(to: root)
        held.release()
        #expect(
            await eventually { second.pending[key]?.first?.error?.hasPrefix("Not saved") == true },
            "the store now showing the send says it is not saved")
    }

    @Test func aSendBeforeTheSnapshotQueuesBehindTheOutbox() async throws {
        let outbox = outbox()
        let (first, dropped) = try await connectedStore(outbox: outbox)
        dropped.drop()
        try #require(await eventually { first.connection != .open })
        first.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "earlier", request: "earlier-1", delivery: .queue)
        first.stop()
        #expect(try await saved(outbox).count == 1)

        let host = FakeHost.responder()
        let held = Held()
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = { frame in
            // Only the Mac's snapshot is held; the other host's is answered.
            guard frame["call"]?.stringValue == "snapshot", frame["host"]?.stringValue == Fixtures.mac, held.frame == nil
            else { return host(frame) }
            held.store(frame)
            return nil
        }
        opener.enqueue(socket)
        let store = ThreadStore(
            relay: RelayClient(connector: opener, timing: storeTiming), outbox: outbox)
        defer { store.stop() }
        store.start()
        #expect(await eventually { store.connection == .open })
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { held.frame != nil })
        // The Mac is listed, and its snapshot is still held.
        try #require(store.host(Fixtures.mac) != nil)
        try #require(store.host(Fixtures.mac)?.snapshot == nil)
        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "reply", request: "reply-1", delivery: .queue).value
        #expect(commands(socket).isEmpty)
        #expect(try await saved(outbox).map(\.send.id) == ["earlier-1", "reply-1"], "a send before the snapshot is kept")
        let frame = try #require(held.frame)
        socket.deliver(try #require(host(frame)))
        try #require(await eventually { store.pending[key] == nil })
        let requests = commands(socket).map { $0["action"]?["request"]?.stringValue }
        #expect(requests == ["earlier-1", "reply-1"], "the send goes through the outbox, after what it already held")
    }

    @Test func aSendToAThreadMadeDuringTheSyncIsKeptAndSent() async throws {
        let outbox = outbox()
        let host = FakeHost.responder()
        let held = Held()
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = { frame in
            guard frame["call"]?.stringValue == "snapshot", held.frame == nil else { return host(frame) }
            held.store(frame)
            return nil
        }
        opener.enqueue(socket)
        let store = ThreadStore(
            relay: RelayClient(connector: opener, timing: storeTiming), outbox: outbox)
        defer { store.stop() }
        store.start()
        try #require(await eventually { store.connection == .open })
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { held.frame != nil })
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "to a new thread", request: "new-thread-1", delivery: .queue)

        let events = try Fixtures.json("events.json").arrayValue ?? []
        let made = try #require(events.first { $0["payload"]?["kind"]?.stringValue == "thread" && $0["payload"]?["threadId"]?.stringValue == Fixtures.ship })
        socket.deliver(made)
        guard case .object(var reply)? = host(try #require(held.frame)), case .object(var result)? = reply["result"],
            let threads = result["threads"]?.arrayValue
        else { throw CancellationError() }
        result["threads"] = .array(threads.filter { $0["id"]?.stringValue != Fixtures.ship })
        reply["result"] = .object(result)
        socket.deliver(.object(reply))

        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        try #require(await eventually { !commands(socket).isEmpty }, "the thread the sync made keeps its message, and it goes")
        let requests = commands(socket).map { $0["action"]?["request"]?.stringValue }
        #expect(requests == ["new-thread-1"])
        #expect(await eventually { store.pending[key] == nil })
    }

    @Test func aThreadResetKeepsItsUnsentMessagesAndADeletionDropsThem() async throws {
        let outbox = outbox()
        let host = FakeHost.responder(failing: ["command"])
        let holding = Flag()
        let held = Held()
        let (store, socket) = try await connectedStore(outbox: outbox) { frame in
            guard frame["call"]?.stringValue == "snapshot", holding.value else { return host(frame) }
            held.store(frame)
            return nil
        }
        defer { store.stop() }
        store.ensureTranscript(key)
        try #require(await eventually { store.transcript(key).loaded })
        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "kept", request: "reset-1", delivery: .queue).value
        try #require(store.pending[key]?.first?.error != nil)
        let reset: JSONValue = [
            "type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-event",
            "payload": ["kind": "threadDeleted", "threadId": .string(Fixtures.ship)],
        ]
        socket.deliver(reset)
        try #require(await eventually { !store.transcript(key).loaded }, "the reset reached the store")
        #expect(store.pending[key]?.map(\.id) == ["reset-1"], "an import's reset is not a deletion")
        #expect(try await saved(outbox).map(\.send.id) == ["reset-1"])

        holding.value = true
        store.resync(host: Fixtures.mac)
        try #require(await eventually { held.frame != nil })
        socket.deliver(reset)
        let frame = try #require(held.frame)
        socket.deliver(try #require(host(frame)))
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        #expect(store.pending[key]?.map(\.id) == ["reset-1"], "a reset buffered during a sync is not a deletion either")

        var deletion = reset.objectValue ?? [:]
        deletion["payload"] = ["kind": "threadDeleted", "threadId": .string(Fixtures.ship), "deleted": true]
        socket.deliver(.object(deletion))
        try #require(await eventually { store.pending[key] == nil })
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func aSendToAThreadDeletedWhileAwayIsDropped() async throws {
        let outbox = outbox()
        let (first, socket) = try await connectedStore(outbox: outbox)
        socket.drop()
        try #require(await eventually { first.connection != .open })
        first.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "offline", request: "deleted-1", delivery: .queue)
        first.stop()
        #expect(try await saved(outbox).count == 1)

        let host = FakeHost.responder()
        let (second, relaunched) = try await connectedStore(outbox: outbox) { frame in
            guard frame["call"]?.stringValue == "snapshot", case .object(var reply)? = host(frame),
                case .object(var result)? = reply["result"], let threads = result["threads"]?.arrayValue
            else { return host(frame) }
            result["threads"] = .array(threads.filter { $0["id"]?.stringValue != Fixtures.ship })
            reply["result"] = .object(result)
            return .object(reply)
        }
        defer { second.stop() }
        #expect(await eventually { second.pending[key] == nil })
        #expect(commands(relaunched).isEmpty)
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func aSendToAThreadRetiredWhileAwayIsKeptAndDelivered() async throws {
        let outbox = outbox()
        let (first, socket) = try await connectedStore(outbox: outbox)
        socket.drop()
        try #require(await eventually { first.connection != .open })
        first.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "offline", request: "retired-1", delivery: .queue)
        first.stop()
        #expect(try await saved(outbox).count == 1)

        let host = FakeHost.responder()
        let (second, relaunched) = try await connectedStore(outbox: outbox) { frame in
            guard frame["call"]?.stringValue == "snapshot", case .object(var reply)? = host(frame),
                case .object(var result)? = reply["result"], let threads = result["threads"]?.arrayValue
            else { return host(frame) }
            result["threads"] = .array(threads.filter { $0["id"]?.stringValue != Fixtures.ship })
            result["retiredTitles"] = .object([Fixtures.ship: .string("Retired while away")])
            reply["result"] = .object(result)
            return .object(reply)
        }
        defer { second.stop() }
        #expect(await eventually { !commands(relaunched).isEmpty })
    }

    @Test func aSendNotDeliveredInADayIsNotSentAndRetryMakesANewCommandForTheSameRequest() async throws {
        let outbox = outbox()
        let clock = FixedClock()
        let (store, socket) = try await connectedStore(outbox: outbox, clock: clock)
        defer { store.stop() }
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "late", request: "late-1", delivery: .queue)
        let first = try #require(store.pending[key]?.first?.command)

        clock.date += SendCommand.lifetime
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        #expect(await eventually { store.pending[key]?.first?.error != nil })
        #expect(!waiting(store, "late-1"))
        #expect(commands(socket).isEmpty, "a command older than a day is never sent")
        #expect(try await saved(outbox).first?.send.error != nil, "a send that is not sent stays until the user decides")

        store.retry(key, id: "late-1")
        try #require(await eventually { commands(socket).count == 1 })
        let retried = commands(socket)[0]
        #expect(retried["command"]?["id"]?.stringValue != first.id)
        #expect(retried["command"]?["at"]?.numberValue == (clock.date.timeIntervalSince1970 * 1000).rounded())
        #expect(retried["action"]?["request"]?.stringValue == "late-1", "the host runs one send per request id")
        #expect(await eventually { store.pending[key] == nil })
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func theOutboxOutlivesTheAppAndIsInNoBackup() async throws {
        let outbox = outbox()
        let (first, socket) = try await connectedStore(outbox: outbox)
        socket.drop()
        try #require(await eventually { first.connection != .open })
        first.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "offline", request: "relaunch-1", delivery: .queue)
        #expect(waiting(first, "relaunch-1"))
        let command = try #require(first.pending[key]?.first?.command)
        first.stop()

        #expect(try await saved(outbox).map(\.send.id) == ["relaunch-1"])
        var file = outbox.file
        file.removeAllCachedResourceValues()
        #expect(try file.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)

        let (second, relaunched) = try await connectedStore(outbox: outbox)
        defer { second.stop() }
        try #require(await eventually { commands(relaunched).count == 1 })
        #expect(commands(relaunched)[0]["command"]?["id"]?.stringValue == command.id)
        #expect(await eventually { second.pending[key] == nil })
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func aSendKeptForAHostThatLostCommandsIsNotSentAndRetryUsesTheBareAction() async throws {
        let outbox = outbox()
        let host = FakeHost.responder()
        let onDisk = Held()
        let (first, socket) = try await connectedStore(outbox: outbox) { [file = outbox.file] frame in
            guard frame["call"]?.stringValue == "command" else { return host(frame) }
            let entries = try? JSONDecoder().decode([Outbox.Entry].self, from: Data(contentsOf: file))
            onDisk.store(.bool(entries?.first?.send.attempted == true))
            return nil
        }
        first.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "offline", request: "rolled-back-1", delivery: .queue)
        try #require(await eventually { commands(socket).count == 1 })
        first.stop()
        #expect(onDisk.frame == .bool(true), "the file says a command went before it goes")

        let accepting = Flag()
        let refusing = Self.withoutCommands(FakeHost.responder(failing: ["act"]))
        let answering = Self.withoutCommands(FakeHost.responder())
        let (second, rolledBack) = try await connectedStore(outbox: outbox) { accepting.value ? answering($0) : refusing($0) }
        defer { second.stop() }
        #expect(await eventually { second.pending[key]?.first?.error != nil })
        #expect(commands(rolledBack).isEmpty)
        await second.retry(key, id: "rolled-back-1").value
        #expect(second.pending[key]?.first?.error != nil)
        #expect(try await saved(outbox).map(\.send.id) == ["rolled-back-1"], "a failed bare send stays in the outbox")
        accepting.value = true
        await second.retry(key, id: "rolled-back-1").value
        let bare = rolledBack.sentFrames.contains { $0["call"]?.stringValue == "act" && $0["args"]?["action"]?["request"]?.stringValue == "rolled-back-1" }
        #expect(bare)
        #expect(second.pending[key] == nil, "an answered send leaves without an echo")
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func aDisconnectErrorKeepsTheSendWaitingAndTheSameCommandGoesAgain() async throws {
        let outbox = outbox()
        let host = FakeHost.responder()
        let answering = Flag()
        let held = Held()
        let (store, socket) = try await connectedStore(outbox: outbox) { frame in
            guard frame["call"]?.stringValue == "command", !answering.value, let id = frame["id"] else { return host(frame) }
            if held.frame == nil {
                held.store(frame)
                return nil
            }
            return ["type": "error", "host": .string(Fixtures.mac), "id": id, "error": "River Pilot host is not connected"]
        }
        defer { store.stop() }
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "away", request: "away-1", delivery: .queue)
        try #require(await eventually { held.frame != nil })
        let first = try #require(held.frame?["id"])
        socket.deliver(["type": "error", "host": .string(Fixtures.mac), "id": first, "error": "River Pilot host disconnected before answering"])
        socket.deliver(Self.noHosts)
        #expect(await eventually { waiting(store, "away-1") && store.host(Fixtures.mac)?.online == false })
        #expect(store.pending[key]?.first?.error == nil, "the error for a host that left is not a refusal")

        answering.value = true
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.pending[key] == nil })
        let sent = commands(socket)
        #expect(Set(sent.map { $0["command"] }).count == 1, "every attempt carries the same command")
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func aCommandTheHostRefusesTwiceInOneSyncIsNotSent() async throws {
        let outbox = outbox()
        let (store, socket) = try await connectedStore(outbox: outbox, responder: FakeHost.responder(failing: ["command"]))
        defer { store.stop() }
        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "refused", request: "refused-1", delivery: .queue).value
        #expect(commands(socket).count == 2)
        #expect(commands(socket)[0]["command"] == commands(socket)[1]["command"], "the same command goes again at once")
        #expect(store.pending[key]?.first?.error?.contains("failed on purpose") == true, "the host's receipt answers the repeat")
        #expect(!waiting(store, "refused-1"))
        #expect(try await saved(outbox).first?.send.error != nil, "kept until the user retries or deletes it")
    }

    @Test func deletingAnExpiredSendLetsTheNextOneGo() async throws {
        let clock = FixedClock()
        let (store, socket) = try await connectedStore(outbox: outbox(), clock: clock)
        defer { store.stop() }
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "old", request: "old-1", delivery: .queue)
        clock.date += SendCommand.lifetime - 60
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "new", request: "new-1", delivery: .queue)
        clock.date += 60
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.pending[key]?.first?.error != nil })
        #expect(commands(socket).isEmpty, "the expired send holds back the one after it")
        #expect(waiting(store, "new-1"))

        store.discardPending(key, id: "old-1")
        try #require(await eventually { commands(socket).count == 1 })
        #expect(commands(socket)[0]["action"]?["request"]?.stringValue == "new-1")
    }

    @Test func aSendEchoedWhileItsCommandWaitsLetsTheNextOneGoOnceItIsAnswered() async throws {
        let host = FakeHost.responder()
        let held = Held()
        let (store, socket) = try await connectedStore(outbox: outbox()) { frame in
            guard frame["call"]?.stringValue == "command", held.frame == nil else { return host(frame) }
            held.store(frame)
            return nil
        }
        defer { store.stop() }
        store.ensureTranscript(key)
        try #require(await eventually { store.transcript(key).loaded })
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "offline", request: "offline-1", delivery: .queue)
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "offline", request: "offline-2", delivery: .queue)
        try #require(await eventually { held.frame != nil })
        socket.deliver(echo("offline-1"))
        try #require(await eventually { store.pending[key]?.map(\.id) == ["offline-2"] })
        #expect(commands(socket).count == 1, "the next send waits for the first's call to end")
        let first = try #require(held.frame?["id"])
        socket.deliver(["type": "result", "host": .string(Fixtures.mac), "id": first, "result": [:]])
        try #require(await eventually { store.pending[key] == nil }, "the second send went once the first's call ended")
        let requests = commands(socket).map { $0["action"]?["request"]?.stringValue }
        #expect(requests == ["offline-1", "offline-2"])
    }

    @Test func anOutboxThatDoesNotDecodeIsMovedAsideAndReported() async throws {
        let outbox = outbox()
        try FileManager.default.createDirectory(at: outbox.file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("not json".utf8).write(to: outbox.file)
        let store = ThreadStore(relay: makeRelay(ScriptedOpener()), outbox: outbox)
        #expect(store.error?.contains(outbox.file.lastPathComponent) == true)
        #expect(!FileManager.default.fileExists(atPath: outbox.file.path))
        let kept = try FileManager.default.contentsOfDirectory(atPath: outbox.file.deletingLastPathComponent().path)
        #expect(kept.count == 1)
    }

    @Test func aSendTheOutboxCannotSaveIsNotSentAndNeverReachesTheHost() async throws {
        let blocker = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try Data().write(to: blocker)
        defer { try? FileManager.default.removeItem(at: blocker) }
        let (store, socket) = try await connectedStore(outbox: Outbox(file: blocker.appendingPathComponent("river-pilot-outbox.json")))
        defer { store.stop() }
        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "unsaved", request: "unsaved-1", delivery: .queue).value
        #expect(store.pending[key]?.first?.error?.hasPrefix("Not saved") == true)
        #expect(commands(socket).isEmpty, "a send that would not outlive the app is not sent as one that would")
        store.discardPending(key, id: "unsaved-1")
        #expect(await eventually { store.pending[key]?.first?.error?.hasPrefix("Not deleted") == true })
    }

    private static func withoutCommands(_ host: @escaping @Sendable (JSONValue) -> JSONValue?) -> @Sendable (JSONValue) -> JSONValue? {
        { frame in
            guard frame["call"]?.stringValue == "snapshot", case .object(var reply)? = host(frame),
                case .object(var result)? = reply["result"]
            else { return host(frame) }
            result["capabilities"] = ["dashboard": true, "questionBatches": true]
            reply["result"] = .object(result)
            return .object(reply)
        }
    }

    @Test func aHostWithoutCommandsGetsTheBareActionAndNothingIsKept() async throws {
        let outbox = outbox()
        let (store, socket) = try await connectedStore(outbox: outbox, responder: Self.withoutCommands(FakeHost.responder()))
        defer { store.stop() }
        #expect(!store.queuesSends(key))
        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "hello", request: "old-1", delivery: .queue).value
        let bare = socket.sentFrames.contains { $0["call"]?.stringValue == "act" && $0["args"]?["action"]?["request"]?.stringValue == "old-1" }
        #expect(bare)
        #expect(commands(socket).isEmpty)
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func aStopIsNeverKeptToSendLater() async throws {
        let (store, socket) = try await connectedStore(outbox: outbox())
        defer { store.stop() }
        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        _ = await store.act(host: Fixtures.mac, .stop(threadId: Fixtures.ship))
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        let stops = socket.sentFrames.filter { $0["args"]?["action"]?["action"]?.stringValue == "stop" }
        let calls = stops.map { $0["call"]?.stringValue }
        #expect(calls == ["act"], "sent once when asked, never again on reconnect")
        #expect(store.pending[key] == nil)
    }

    private static func withoutSteers(
        _ host: @escaping @Sendable (JSONValue) -> JSONValue?, explicitFalse: Bool = false
    ) -> @Sendable (JSONValue) -> JSONValue? {
        { frame in
            guard frame["call"]?.stringValue == "snapshot", case .object(var reply)? = host(frame),
                case .object(var result)? = reply["result"], case .object(var capabilities)? = result["capabilities"]
            else { return host(frame) }
            if explicitFalse {
                capabilities["steers"] = false
            } else {
                capabilities["steers"] = nil
            }
            result["capabilities"] = .object(capabilities)
            reply["result"] = .object(result)
            return .object(reply)
        }
    }

    private func sentDeliveries(_ socket: ScriptedSocket, call: String) -> [(request: String, delivery: String)] {
        socket.sentFrames
            .filter { $0["call"]?.stringValue == call && $0["args"]?["action"]?["action"]?.stringValue == "send" }
            .compactMap { frame in
                guard let action = frame["args"]?["action"],
                    let request = action["request"]?.stringValue,
                    let delivery = action["delivery"]?.stringValue
                else { return nil }
                return (request, delivery)
            }
    }

    @Test func aSteerGoesOnceWithoutOutboxAndNeverReplaysOnReconnect() async throws {
        let outbox = outbox()
        let host = FakeHost.responder()
        let answering = Flag()
        let opener = ScriptedOpener()
        let responder: @Sendable (JSONValue) -> JSONValue? = { frame in
            switch frame["call"]?.stringValue {
            case "act", "command":
                return answering.value ? host(frame) : nil
            default:
                return host(frame)
            }
        }
        let firstSocket = ScriptedSocket()
        firstSocket.responder = responder
        opener.enqueue(firstSocket)
        let store = ThreadStore(relay: RelayClient(connector: opener, timing: storeTiming), outbox: outbox, commandRetry: .milliseconds(50))
        store.start()
        defer { store.stop() }
        try #require(await eventually { store.connection == .open })
        firstSocket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })

        let thread = try #require(store.host(Fixtures.mac)?.thread(Fixtures.ship))
        #expect(thread.isRunning)
        #expect(thread.sendDelivery == .steer)
        #expect(store.queuesSends(key), "this host takes outbox commands, and a steer still is not one")
        #expect(store.canSteer(key))

        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "Use staging key", request: "steer-1", delivery: thread.sendDelivery)
        try #require(await eventually { self.sentDeliveries(firstSocket, call: "act").count == 1 })
        #expect(sentDeliveries(firstSocket, call: "act").map(\.request) == ["steer-1"])
        #expect(sentDeliveries(firstSocket, call: "act").map(\.delivery) == ["steer"])
        #expect(commands(firstSocket).isEmpty)
        #expect(try await saved(outbox).isEmpty)
        #expect(store.pending[key]?.first?.delivery == .steer)
        #expect(store.pending[key]?.first?.command == nil)
        #expect(!waiting(store, "steer-1"), "an in-flight steer shows as Sending…, not Waiting to send")

        // Connection drops before the host confirms the steer; reconnect must never auto-replay it.
        let secondSocket = ScriptedSocket()
        secondSocket.responder = responder
        opener.enqueue(secondSocket)
        firstSocket.drop()
        try #require(await eventually { store.pending[key]?.first?.error != nil })
        try #require(await eventually { store.connection == .open && opener.attempts == 2 })
        secondSocket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        #expect(sentDeliveries(secondSocket, call: "act").isEmpty, "a failed steer never replays on its own")
        #expect(commands(secondSocket).isEmpty)

        // Explicit Retry is the user's word again: sends as a steer once more.
        // An idempotent repeat on the daemon returns a successful result without
        // emitting another echo, so the pending row clears on that acknowledgement.
        answering.value = true
        await store.retry(key, id: "steer-1").value
        #expect(sentDeliveries(secondSocket, call: "act").map(\.request) == ["steer-1"])
        #expect(sentDeliveries(secondSocket, call: "act").map(\.delivery) == ["steer"])
        #expect(store.pending[key] == nil, "an acknowledged steer retry leaves even without a new echo")

        // A fresh steer echoed in the queue with steer=true clears pending and marks itself as steering.
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "Also check staging", request: "steer-2", delivery: thread.sendDelivery)
        try #require(await eventually { self.sentDeliveries(secondSocket, call: "act").count == 2 })
        #expect(store.pending[key]?.map(\.id) == ["steer-2"])
        secondSocket.deliver([
            "type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-event",
            "payload": [
                "kind": "queue", "threadId": .string(Fixtures.ship),
                "queued": [["id": "steer-2", "threadId": .string(Fixtures.ship), "prompt": "Also check staging", "state": "queued", "steer": true]],
            ],
        ])
        try #require(await eventually { store.pending[key] == nil })
        let echoed = try #require(store.host(Fixtures.mac)?.snapshot?.queued.first { $0.id == "steer-2" })
        #expect(echoed.isSteering)
    }

    @Test func explicitQueueUsesOutboxEvenWhenSteeringIsAvailable() async throws {
        let outbox = outbox()
        let (store, socket) = try await connectedStore(outbox: outbox)
        defer { store.stop() }
        #expect(store.canSteer(key))

        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "After this turn", request: "after-1", delivery: .queue).value
        #expect(sentDeliveries(socket, call: "act").isEmpty)
        #expect(sentDeliveries(socket, call: "command").map(\.request) == ["after-1"])
        #expect(sentDeliveries(socket, call: "command").map(\.delivery) == ["queue"])
        #expect(store.pending[key] == nil)
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func steerOfflineOrBehindAnOutboxSendQueuesInOrder() async throws {
        let outbox = outbox()
        let host = FakeHost.responder()
        let held = Held()
        let (store, socket) = try await connectedStore(outbox: outbox) { frame in
            guard frame["call"]?.stringValue == "command", held.frame == nil else { return host(frame) }
            held.store(frame)
            return nil
        }
        defer { store.stop() }

        socket.deliver(Self.noHosts)
        try #require(await eventually { store.host(Fixtures.mac)?.online == false })
        #expect(!store.canSteer(key))

        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "first", request: "held-1", delivery: .steer)
        #expect(try await saved(outbox).map(\.send.id) == ["held-1"])
        #expect(try await saved(outbox).map(\.send.delivery) == [.queue])

        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { held.frame != nil })
        #expect(!store.canSteer(key), "an unconfirmed outbox send holds back steering so sends arrive in order")

        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "second", request: "behind-1", delivery: .steer)
        #expect(try await saved(outbox).map(\.send.id) == ["held-1", "behind-1"])
        #expect(sentDeliveries(socket, call: "act").isEmpty)

        let firstCallId = try #require(held.frame?["id"])
        socket.deliver(["type": "result", "host": .string(Fixtures.mac), "id": firstCallId, "result": [:]])
        try #require(await eventually { self.commands(socket).count == 2 })
        #expect(sentDeliveries(socket, call: "command").map(\.request) == ["held-1", "behind-1"])
        #expect(sentDeliveries(socket, call: "command").map(\.delivery) == ["queue", "queue"])
        #expect(await eventually { store.pending[key] == nil && store.canSteer(key) })
    }

    @Test(arguments: [false, true])
    func anOlderHostWithoutSteersFallsBackToQueueWithoutError(explicitFalse: Bool) async throws {
        let outbox = outbox()
        let (store, socket) = try await connectedStore(
            outbox: outbox, responder: Self.withoutSteers(FakeHost.responder(), explicitFalse: explicitFalse))
        defer { store.stop() }
        #expect(!store.canSteer(key))
        #expect(store.queuesSends(key))

        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "fallback", request: "legacy-1", delivery: .steer).value
        #expect(sentDeliveries(socket, call: "act").isEmpty)
        #expect(sentDeliveries(socket, call: "command").map(\.request) == ["legacy-1"])
        #expect(sentDeliveries(socket, call: "command").map(\.delivery) == ["queue"])
        #expect(store.pending[key] == nil)
        #expect(store.error == nil)
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func anOlderHostWithoutSteersOrCommandsFallsBackToBareQueueWithoutError() async throws {
        let outbox = outbox()
        let (store, socket) = try await connectedStore(outbox: outbox, responder: Self.withoutCommands(FakeHost.responder()))
        defer { store.stop() }
        #expect(!store.canSteer(key))
        #expect(!store.queuesSends(key))

        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "bare fallback", request: "bare-1", delivery: .steer).value
        #expect(sentDeliveries(socket, call: "act").map(\.request) == ["bare-1"])
        #expect(sentDeliveries(socket, call: "act").map(\.delivery) == ["queue"])
        #expect(commands(socket).isEmpty)
        #expect(store.pending[key]?.first?.error == nil)
        #expect(store.error == nil)
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func retryingAFailedSteerAfterHostDowngradeFallsBackToQueue() async throws {
        let outbox = outbox()
        let downgraded = Flag()
        let failingAct = Flag()
        failingAct.value = true
        let normal = FakeHost.responder()
        let legacy = Self.withoutSteers(normal)
        let (store, socket) = try await connectedStore(outbox: outbox) { frame in
            if frame["call"]?.stringValue == "act", failingAct.value, let id = frame["id"] {
                return ["type": "error", "host": .string(Fixtures.mac), "id": id, "error": "temporary failure"]
            }
            return downgraded.value ? legacy(frame) : normal(frame)
        }
        defer { store.stop() }

        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "try steer", request: "down-1", delivery: .steer).value
        try #require(store.pending[key]?.first?.error != nil)
        #expect(store.pending[key]?.first?.delivery == .steer)

        downgraded.value = true
        failingAct.value = false
        store.resync(host: Fixtures.mac)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        #expect(!store.canSteer(key))

        await store.retry(key, id: "down-1").value
        #expect(sentDeliveries(socket, call: "command").map(\.request) == ["down-1"])
        #expect(sentDeliveries(socket, call: "command").map(\.delivery) == ["queue"])
        #expect(store.pending[key] == nil)
        #expect(try await saved(outbox).isEmpty)
    }

    @Test func pendingSendCodableIsBackwardsAndRollbackCompatible() throws {
        // An entry saved by a build from before steering lacks `delivery` and decodes as `.queue`.
        let legacyJSON = """
        {"item":{"id":"old-1","threadId":"t","kind":"user","text":"hi","state":"complete"},"command":{"id":"c1","at":0},"attempted":false}
        """
        let decoded = try JSONDecoder().decode(PendingSend.self, from: Data(legacyJSON.utf8))
        #expect(decoded.id == "old-1")
        #expect(decoded.delivery == .queue)
        #expect(decoded.command?.id == "c1")

        // A queued send omits `delivery` when encoded so an older build reads `outbox.json` identically.
        let queuedData = try JSONEncoder().encode(decoded)
        let queuedObject = try JSONDecoder().decode([String: JSONValue].self, from: queuedData)
        #expect(queuedObject["delivery"] == nil)

        // A steered send round-trips its delivery.
        let steered = PendingSend(
            item: Item(id: "s1", threadId: "t", kind: .user, text: "now", state: .complete),
            delivery: .steer)
        let roundTripped = try JSONDecoder().decode(PendingSend.self, from: try JSONEncoder().encode(steered))
        #expect(roundTripped.delivery == .steer)
    }
}
