import Foundation
import Observation
import Testing

@testable import RiverPilotKit

/// A hang guard only: the waits here are event-driven, with no polling and
/// no deadline, so a passing test depends on no clock. This names a test
/// whose wait never ends instead of letting it run to the CI job's timeout;
/// a minute is Swift Testing's smallest time limit.
@Suite(.timeLimit(.minutes(1)))
@MainActor
struct ThreadStoreTests {
    private func connectedStore(outbox: Outbox? = nil, responder: @escaping @Sendable (JSONValue) -> JSONValue? = FakeHost.responder())
        async throws -> (ThreadStore, ScriptedSocket, ScriptedOpener)
    {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = responder
        opener.enqueue(socket)
        let relay = RelayClient(connector: opener, timing: storeTiming)
        let store: ThreadStore
        if let outbox {
            store = ThreadStore(relay: relay, outbox: outbox, commandRetry: .milliseconds(50))
        } else {
            store = ThreadStore(relay: relay)
        }
        store.start()
        #expect(await eventually { store.connection == .open })
        socket.deliver(FakeHost.hostsFrame)
        #expect(await eventually { store.hosts.count == 2 })
        return (store, socket, opener)
    }

    @Test func ownerSilenceIsOnlyForTheCurrentRoute() throws {
        let store = ThreadStore(relay: RelayClient(connector: ScriptedOpener(), timing: storeTiming))
        defer { store.stop() }
        let frame = Data(#"{"type":"hosts","hosts":[{"id":"h","name":"Computer","protocol":1,"version":"1","online":false,"silentSince":"2030-06-01T12:00:00Z"}]}"#.utf8)
        guard case .hosts(let hosts) = try JSONDecoder().decode(RelayToClient.self, from: frame) else {
            Issue.record("Expected a host list")
            return
        }
        store.apply(.state(.open))
        store.apply(.hosts(hosts))
        #expect(store.silentAt["h"] == ISODate.parse("2030-06-01T12:00:15Z"))
        store.apply(.hosts([]))
        #expect(store.silentAt.isEmpty)
        store.apply(.hosts(hosts))
        store.apply(.state(.offline("Offline")))
        #expect(store.silentAt.isEmpty)
    }

    private func placementStore(
        _ threads: [RiverPilotThread], legacy: Bool = false, items: [Item] = [], sidebar: [SidebarThread]? = nil, retired: [String: String]? = nil
    ) async throws -> (ThreadStore, ScriptedSocket) {
        var snapshot = Snapshot(threads: threads, items: items, sidebarThreads: sidebar)
        snapshot.retiredTitles = retired
        if !legacy { snapshot.capabilities = try JSONValue.object(["placementEdits": true]).decode(Capabilities.self) }
        let result = try JSONValue(encoding: snapshot)
        let (store, socket, _) = try await connectedStore { frame in
            guard frame["call"] == "snapshot", let id = frame["id"], let host = frame["host"] else { return nil }
            return ["type": "result", "host": host, "id": id, "result": result]
        }
        #expect(await eventually { store.hasCurrentSnapshot(Fixtures.mac) })
        return (store, socket)
    }

    @Test func accountLimitsAreOnDemandAndDoNotSurviveAHostOrSignInChange() async throws {
        let snapshot = try #require(try Fixtures.json("result_snapshot.json")["result"]?.objectValue)
        let result: JSONValue = ["providers": [
            ["provider": "Hosted", "windows": [
                ["label": "5h", "pool": "Pool 1", "remainingPercent": 72, "resetsAt": "2026-12-04T01:00:00Z"],
                ["label": "7d", "remainingPercent": 0],
            ]],
            ["provider": "ChatGPT", "windows": [["label": "5h", "remainingPercent": 100]],
                "credits": ["hasCredits": true, "unlimited": false, "balance": "32.50"]],
        ]]
        let (store, socket, _) = try await connectedStore { frame in
            guard let id = frame["id"], let host = frame["host"] else { return nil }
            var value = snapshot
            if host.stringValue == Fixtures.mac { value["capabilities"] = ["accountLimits": true] }
            return ["type": "result", "host": host, "id": id, "result": frame["call"] == "snapshot" ? .object(value) : result]
        }
        defer { store.stop() }
        try #require(await eventually { store.hosts.allSatisfy { $0.syncGeneration == 1 } })
        let legacy = try #require(store.hosts.first { $0.id != Fixtures.mac })
        #expect(await store.accountLimits(host: legacy.id) == nil)
        #expect(!socket.sentFrames.contains { $0["call"] == "account_limits" })
        let providers = try #require(await store.accountLimits(host: Fixtures.mac))
        #expect(providers.map(\.provider) == ["Hosted", "ChatGPT"])
        let rows = try #require(providers.first?.windows)
        let reset = try #require(rows.first?.reset)
        #expect(reset.ISO8601Format() == "2026-12-04T01:00:00Z")
        #expect(rows.map { $0.remaining(at: reset.addingTimeInterval(-1)) } == [72, 0])
        #expect(rows.first?.remaining(at: reset) == nil)
        #expect(rows.last?.remaining(at: reset) == 0)
        #expect(rows.first?.pool == "Pool 1")
        #expect(rows.last?.reset == nil)
        #expect(providers.last?.windows?.first?.remaining(at: reset) == 100)
        #expect(providers.last?.credits?.balance == "32.50")
        #expect(socket.sentFrames.filter { $0["call"] == "account_limits" }.count == 1)

        func read(_ reply: JSONValue) async -> [ProviderLimits]? {
            socket.responder = { frame in
                ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": reply]
            }
            return await store.accountLimits(host: Fixtures.mac)
        }
        let partial = try #require(await read(["providers": [
            ["provider": "Hosted", "windows": .null, "credits": .null],
            ["provider": "ChatGPT", "windows": [], "credits": ["hasCredits": true, "unlimited": true]],
        ]]))
        #expect(partial.first?.windows == nil)
        #expect(partial.last?.windows?.isEmpty == true)
        #expect(partial.last?.credits?.unlimited == true)
        #expect(await read(["providers": []])?.isEmpty == true)
        #expect(await read(["providers": .null]) == nil)
        let invalid: [JSONValue] = [
            ["provider": "Hosted", "windows": [["label": "5h", "remainingPercent": 110]]],
            ["provider": "Hosted", "windows": [["label": "$12", "remainingPercent": 20]]],
            ["provider": "Hosted", "windows": [["label": "5h", "remainingPercent": 20, "resetsAt": "invalid"]]],
            ["provider": "ChatGPT", "windows": [], "credits": ["hasCredits": true, "unlimited": false, "balance": "$10"]],
        ]
        for provider in invalid {
            #expect(await read(["providers": [provider]]) == nil)
        }
        socket.responder = { _ in nil }
        for signOut in [true, false] {
            let count = socket.sentFrames.count
            let pending = Task { await store.accountLimits(host: Fixtures.mac) }
            await socket.waitForSent(count + 1)
            let frame = try #require(socket.sentFrames.last)
            if signOut {
                socket.deliver(["type": "event", "host": frame["host"]!, "event": "river-pilot-limits-changed", "payload": [:]])
                try #require(await eventually { store.host(Fixtures.mac)?.limitsRevision == 1 })
                #expect(store.host(legacy.id)?.limitsRevision == 0)
            } else {
                store.resync(host: Fixtures.mac)
            }
            socket.deliver(["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": result])
            #expect(await pending.value == nil)
        }
    }

    @Test func placementRequiresAdvertisedSupport() async throws {
        let (store, _) = try await placementStore([RiverPilotThread(id: "a", title: "Active")], legacy: true)
        defer { store.stop() }
        #expect(store.placementEdits.isEmpty)
    }

    @Test func placementConfirmsDeparturesAndOnlySendsOnceToTheOwner() async throws {
        let key = ThreadKey(host: Fixtures.mac, thread: "a")
        let (store, socket) = try await placementStore([
            RiverPilotThread(id: "a", title: "Active"), RiverPilotThread(id: "b", title: "Backlog", placement: .backlog),
            RiverPilotThread(id: "c", title: "Busy", status: .running), RiverPilotThread(id: "d", title: "Pinned", delegate: true),
        ])
        defer { store.stop() }
        let active = try #require(store.placementEdits[key])
        #expect(active.map(\.to) == [.backlog, .retired])
        #expect(active.allSatisfy { $0.confirmation != nil })
        let backlog = try #require(store.placementEdits[ThreadKey(host: key.host, thread: "b")])
        #expect(backlog.map(\.to) == [.active, .retired])
        #expect(backlog.first?.confirmation == nil && backlog.last?.confirmation != nil)
        #expect(store.placementEdits[ThreadKey(host: key.host, thread: "c")]?.map(\.to) == [.backlog])
        #expect(store.placementEdits[ThreadKey(host: key.host, thread: "d")] == nil)
        let move = Task { try await store.applyPlacement(active[0]) }
        #expect(await eventually { socket.sentFrames.contains { $0["call"] == "act" } })
        await #expect(throws: PlacementChanged.self) { try await store.applyPlacement(active[0]) }
        let calls = socket.sentFrames.filter { $0["call"] == "act" }
        #expect(calls.count == 1)
        #expect(calls.first?["host"]?.stringValue == key.host)
        #expect(calls.first?["args"]?["action"] == ["action": "set_placement", "id": "a", "placement": "backlog"])
        socket.deliver(["type": "result", "host": .string(key.host), "id": try #require(calls.first?["id"]), "result": [:]])
        try await move.value
        #expect(await eventually { store.hasCurrentSnapshot(key.host) })
        await #expect(throws: PlacementChanged.self) { try await store.applyPlacement(active[0]) }
        socket.drop()
        #expect(await eventually { store.connection != .open && store.placementEdits.isEmpty })
        await #expect(throws: PlacementChanged.self) { try await store.applyPlacement(active[1]) }
    }

    @Test func peerRequestsDoNotBlockRetirementOrCrossWireComputers() async throws {
        let caller = ThreadKey(host: Fixtures.mac, thread: "caller")
        let other = try #require(try Fixtures.hosts().first { $0.id != caller.host })
        let recipient = ThreadKey(host: other.id, thread: "recipient")
        // Both computers have a thread with the caller's ID. The request is
        // reported by the recipient; its caller ID carries no computer ID.
        let unrelated = ThreadKey(host: other.id, thread: caller.thread)
        let (store, _) = try await placementStore([
            RiverPilotThread(id: caller.thread, title: "Notes"),
            RiverPilotThread(id: recipient.thread, title: "Review", status: .waiting),
        ])
        defer { store.stop() }
        try #require(await eventually { store.hasCurrentSnapshot(recipient.host) })
        let request = OutstandingRequest(id: "r", callerId: caller.thread, threadId: recipient.thread, state: "active", summary: "")
        let event = RuntimeEvent(kind: "call", threadId: recipient.thread, outstandingRequests: [request])
        store.apply(.event(host: recipient.host, event: "river-pilot-event", payload: try JSONValue(encoding: event)))
        #expect(store.host(recipient.host)?.snapshot?.outstandingRequests == [request])
        let edits = store.placementEdits
        for key in [caller, recipient, unrelated] {
            #expect(edits[key]?.map(\.to) == [.backlog, .retired])
        }
        store.editComposer(caller).draft.text = "Draft"
        #expect(store.placementEdits[caller]?.map(\.to) == [.backlog])
        #expect(store.placementEdits[unrelated] == edits[unrelated])
        #expect(store.placementEdits[recipient] == edits[recipient])
    }

    @Test func draftStartedDuringRetirementSurvivesDeletion() async throws {
        let key = ThreadKey(host: Fixtures.mac, thread: "a")
        let (store, socket) = try await placementStore([RiverPilotThread(id: key.thread, title: "Empty")])
        defer { store.stop() }
        let retire = try #require(store.placementEdits[key]?.first { $0.to == .retired })
        let move = Task { try await store.applyPlacement(retire) }
        #expect(await eventually { socket.sentFrames.contains { $0["call"] == "act" } })
        let id = try #require(socket.sentFrames.first { $0["call"] == "act" }?["id"])
        let editor = store.editComposer(key)
        editor.draft.text = "Still writing"
        let finish = try #require(editor.beginUpload())
        let deletion = RuntimeEvent(kind: "threadDeleted", threadId: key.thread, deleted: true)
        socket.deliver(["type": "event", "host": .string(key.host), "event": "river-pilot-event", "payload": try JSONValue(encoding: deletion)])
        #expect(await eventually { store.isDeleted(key.thread) })
        socket.deliver(["type": "result", "host": .string(key.host), "id": id, "result": [:]])
        try await move.value
        let file = Attachment(path: "a", name: "a", mediaType: "text/plain")
        finish(file)
        editor.endUpload()
        #expect(store.composers[key]?.draft.text == "Still writing")
        #expect(store.composers[key]?.draft.attachments == [file])
        #expect(store.needsDraftRecovery(key))
        #expect(editor.recoveryText == "Still writing\na")
    }

    @Test func unfinishedAnswersBlockRetirementUntilTheRequestResolves() async throws {
        let key = ThreadKey(host: Fixtures.mac, thread: "a")
        var question = Item(id: "q", threadId: key.thread, kind: .question, text: "", state: .pending)
        let (store, socket) = try await placementStore([RiverPilotThread(id: key.thread, title: "Waiting", status: .waiting)], items: [question])
        defer { store.stop() }
        let retire = try #require(store.placementEdits[key]?.last)
        let draft = ["one": Answer(selected: ["A"]), "two": Answer(text: "Part")]
        store.editComposer(key).setAnswers(draft, for: question.id)
        #expect(store.editComposer(key).answers[question.id] == draft)
        await #expect(throws: PlacementChanged.self) { try await store.applyPlacement(retire) }
        question.state = .resolved
        let change = RuntimeEvent(kind: "item", threadId: key.thread, item: question)
        socket.deliver(["type": "event", "host": .string(key.host), "event": "river-pilot-event", "payload": try JSONValue(encoding: change)])
        #expect(await eventually { store.placementEdits[key]?.last?.to == .retired })
        #expect(store.composers[key]?.answers.isEmpty == true)
    }

    @Test func retiredTitleFromTheOwnerOverridesAnActiveChildReplica() async throws {
        let root = RiverPilotThread(id: "root", title: "Parent")
        let child = RiverPilotThread(id: "child", title: "Old", parent: root.id)
        let stub = SidebarThread(thread: child, host: Fixtures.mac)
        let (store, _) = try await placementStore([root], sidebar: [stub], retired: [child.id: child.title])
        defer { store.stop() }
        let edits = store.placementEdits
        #expect(edits[ThreadKey(host: Fixtures.mac, thread: root.id)]?.map(\.to) == [.backlog, .retired])
        #expect(edits[ThreadKey(host: Fixtures.mac, thread: child.id)] == nil)
    }

    @Test func pendingUploadSurvivesNavigationAndBelongsToItsOriginalDraft() async throws {
        let key = ThreadKey(host: Fixtures.mac, thread: "a")
        let (store, _) = try await placementStore([RiverPilotThread(id: key.thread, title: "Active")])
        defer { store.stop() }
        let retire = try #require(store.placementEdits[key]?.last)
        let attach = try #require(store.editComposer(key).beginUpload())
        await #expect(throws: PlacementChanged.self) { try await store.applyPlacement(retire) }
        let reopened = store.editComposer(key)
        #expect(reopened.isUploading && reopened.draft.isEmpty)
        reopened.draft.text = "Answer"
        reopened.draft.clearIfUnchanged(matchingTrimmed: "Answer")
        let file = Attachment(path: "a", name: "a", mediaType: "text/plain")
        attach(file)
        #expect(reopened.draft.attachments == [file])
        reopened.uploadError = "Another file failed"
        reopened.draft.restore("New session")
        #expect(reopened.uploadError == nil)
        attach(file)
        reopened.endUpload()
        #expect(reopened.draft.attachments.isEmpty && !reopened.isUploading)
        #expect(store.placementEdits[key]?.map(\.to) == [.backlog])
    }

    @Test func retirementRechecksTheFamilyAndUnsentDrafts() async throws {
        let key = ThreadKey(host: Fixtures.mac, thread: "root")
        let childKey = ThreadKey(host: key.host, thread: "child")
        var root = RiverPilotThread(id: key.thread, title: "Parent", status: .waiting)
        root.persistent = ["tickSecs": 600]
        var child = RiverPilotThread(id: childKey.thread, title: "Child", parent: root.id)
        child.delegation = "finished"
        let (store, socket) = try await placementStore([root, child])
        defer { store.stop() }
        let retire = try #require(store.placementEdits[key]?.first { $0.to == .retired })
        #expect(retire.persistent && retire.status == .waiting && retire.children == [childKey])
        #expect(store.placementEdits[childKey] == nil)
        let editor = store.editComposer(childKey)
        editor.draft.text = "Draft"
        #expect(store.placementEdits[key]?.map(\.to) == [.backlog])
        await #expect(throws: PlacementChanged.self) { try await store.applyPlacement(retire) }
        let changes = Changes()
        _ = withObservationTracking({ store.placementEdits }, onChange: { changes.record() })
        editor.draft.text.append("!")
        #expect(changes.seen == 0)
        editor.draft.clear()
        #expect(changes.seen == 1)
        // Older computers never supplied delegation. Absence is not acceptance.
        child.delegation = nil
        let change = RuntimeEvent(kind: "thread", threadId: child.id, thread: child)
        socket.deliver(["type": "event", "host": .string(key.host), "event": "river-pilot-event", "payload": try JSONValue(encoding: change)])
        #expect(await eventually { store.placementEdits[key]?.map(\.to) == [.backlog] })
        await #expect(throws: PlacementChanged.self) { try await store.applyPlacement(retire) }
        #expect(!socket.sentFrames.contains { $0["call"] == "act" })
    }

    /// A host that honors `retired: false` sends the fixture's retired
    /// thread as a title.
    @Test func aRetiredThreadSentAsATitleKeepsItsHistoryRowAndTitleAndOpens() async throws {
        let host = FakeHost.responder()
        let full = try Fixtures.json("result_snapshot.json")["result"]!
        let (store, socket, _) = try await connectedStore { frame in
            guard let id = frame["id"] else { return host(frame) }
            switch frame["call"]?.stringValue {
            case "snapshot":
                guard frame["args"]?["retired"] == false, case .object(var result) = full else { return host(frame) }
                result["threads"] = .array(full["threads"]!.arrayValue!.filter { $0["id"]?.stringValue != Fixtures.retired })
                result["retired"] = false
                result["retiredTitles"] = [Fixtures.retired: "Old experiment"]
                return ["type": "result", "host": .string(Fixtures.mac), "id": id, "result": .object(result)]
            case "transcript_page" where frame["args"]?["threadId"]?.stringValue == Fixtures.retired:
                let page: JSONValue = ["threadId": .string(Fixtures.retired), "items": []]
                return ["type": "result", "host": .string(Fixtures.mac), "id": id, "result": page]
            default:
                return host(frame)
            }
        }
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        let snapshot = try #require(store.host(Fixtures.mac)?.snapshot)
        #expect(!snapshot.threads.contains { $0.id == Fixtures.retired }, "the host sent the retired thread as a title")
        #expect(snapshot.titles[Fixtures.retired] == "Old experiment")

        let entry = HistoryEntry(
            id: "h", threadId: Fixtures.retired, threadHost: Fixtures.mac, threadTitle: "Old experiment", at: "", kind: "reply",
            text: "")
        let dashboard = MobileDashboard(prs: [], history: [entry], totalPRs: 0, moreHistory: false, truncated: false)
        #expect(dashboard.visible(in: store, sourceHost: Fixtures.mac).history == [entry], "its History row stays")

        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.retired)
        #expect(store.host(Fixtures.mac)?.thread(Fixtures.retired)?.title == "Old experiment")
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded }, "it opens with no row of its own")
        #expect(socket.sentFrames.contains { $0["call"] == "snapshot" && $0["args"]?["retired"] == false })

        store.apply(.event(host: Fixtures.mac, event: "river-pilot-event", payload: ["kind": "threadDeleted", "threadId": .string(Fixtures.retired), "deleted": true]))
        #expect(store.host(Fixtures.mac)?.thread(Fixtures.retired) == nil, "a deletion takes its title too")
    }

    @Test(arguments: [false, true])
    func warpMovesUseTheDestinationCapabilityOnOneConnection(macSupportsRoots: Bool) async throws {
        let snapshot = try #require(try Fixtures.json("result_snapshot.json")["result"]?.objectValue)
        let supported = try #require(snapshot["capabilities"]?["rootWarpMoves"])
        // The Mac advertises its own sidebar and proxies the mini on the same socket.
        let (store, socket, _) = try await connectedStore { frame in
            guard let id = frame["id"], let host = frame["host"] else { return nil }
            var result = snapshot
            let direct = host.stringValue == Fixtures.mac
            var capabilities: [String: JSONValue] = ["warpEdits": true, "sidebarOrder": .bool(direct)]
            if direct == macSupportsRoots { capabilities["rootWarpMoves"] = supported }
            else if !direct { capabilities["rootWarpMoves"] = false }
            result["capabilities"] = .object(capabilities)
            return ["type": "result", "host": host, "id": id, "result": frame["call"] == "snapshot" ? .object(result) : [:]]
        }
        defer { store.stop() }
        try #require(await eventually { store.hosts.allSatisfy { $0.syncGeneration == 1 } })
        let move = Action.moveWarp(warp: "A", placement: .active, before: "B")
        let rename = Action.renameWarp(warp: "A", name: "Plans")
        for host in store.hosts {
            let allowed = (host.id == Fixtures.mac) == macSupportsRoots
            #expect(host.canMoveWarps == allowed)
            #expect(await store.act(host: host.id, move) == allowed)
            #expect(await store.act(host: host.id, rename))
            let calls = socket.sentFrames.filter { $0["call"] == "act" && $0["host"]?.stringValue == host.id }
            let expected: [JSONValue?] = allowed ? [move.json, rename.json] : [rename.json]
            #expect(calls.map { $0["args"]?["action"] } == expected)
        }
    }

    @Test(arguments: [false, true])
    func performActionPreservesHostRefusalsAndRetriesOnlyOnANewCall(approval: Bool) async throws {
        let (store, socket, _) = try await connectedStore(responder: FakeHost.responder(failing: ["act"]))
        defer { store.stop() }
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        let action: Action = approval
            ? .approve(threadId: Fixtures.ship, request: "approval", allow: true)
            : .stop(threadId: Fixtures.ship)
        let refusal = RelayError.hostError(call: "act", host: Fixtures.mac, message: "act failed on purpose")
        do {
            try await store.performAction(host: Fixtures.mac, action)
            Issue.record("The host refusal must reach the action control")
        } catch {
            #expect(error as? RelayError == refusal)
        }
        #expect(store.error == refusal.localizedDescription)
        socket.responder = FakeHost.responder()
        store.resync(host: Fixtures.mac)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        #expect(socket.sentFrames.filter { $0["call"]?.stringValue == "act" }.count == 1)
        try await store.performAction(host: Fixtures.mac, action)
        let calls = socket.sentFrames.filter { $0["call"]?.stringValue == "act" }
        #expect(calls.count == 2)
        #expect(calls.allSatisfy { $0["args"]?["action"] == action.json })
    }

    @Test(arguments: [false, true])
    func unsentActionsRequireANewCallAfterReconnect(approval: Bool) async throws {
        let (store, first, opener) = try await connectedStore()
        defer { store.stop() }
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        first.drop()
        try #require(await eventually { store.connection != .open })
        let action: Action = approval
            ? .approve(threadId: Fixtures.ship, request: "approval", allow: true)
            : .stop(threadId: Fixtures.ship)
        do {
            try await store.performAction(host: Fixtures.mac, action)
            Issue.record("An offline action must fail before sending")
        } catch {
            #expect(error as? RelayError == RelayError.notConnected(call: "act", host: Fixtures.mac))
        }
        let offlineCalls = first.sentFrames.filter { $0["call"]?.stringValue == "act" }
        #expect(offlineCalls.isEmpty)
        let second = ScriptedSocket()
        second.responder = FakeHost.responder()
        opener.enqueue(second)
        store.reconnectNow()
        try #require(await eventually { store.connection == .open })
        second.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        let reconnectedCalls = second.sentFrames.filter { $0["call"]?.stringValue == "act" }
        #expect(reconnectedCalls.isEmpty)
        try await store.performAction(host: Fixtures.mac, action)
        let calls = second.sentFrames.filter { $0["call"]?.stringValue == "act" }
        #expect(calls.count == 1)
        #expect(calls.first?["args"]?["action"] == action.json)
    }

    @Test(arguments: [false, true], [false, true])
    func performActionDoesNotReplayUnknownOutcomes(approval: Bool, disconnect: Bool) async throws {
        let held = Held()
        let responder = FakeHost.responder()
        let (store, first, opener) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "act" {
                held.store(frame)
                return nil
            }
            return responder(frame)
        })
        defer { store.stop() }
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        let action: Action = approval
            ? .approve(threadId: Fixtures.ship, request: "approval", allow: false)
            : .stop(threadId: Fixtures.ship)
        let attempt = Task { () -> RelayError? in
            do {
                try await store.performAction(host: Fixtures.mac, action)
                return nil
            } catch {
                return error as? RelayError
            }
        }
        try #require(await eventually { held.frame != nil })
        let second = ScriptedSocket()
        second.responder = responder
        let interrupted = "River Pilot host reconnected before answering"
        if disconnect {
            opener.enqueue(second)
            first.drop()
        } else {
            // A relay's answer for a host that went before it answered: the
            // action may or may not have run.
            let id = try #require(held.frame?["id"])
            first.deliver(["type": "error", "host": .string(Fixtures.mac), "id": id, "error": .string(interrupted)])
        }
        let error = try #require(await attempt.value)
        if disconnect {
            #expect(error == .connectionLost(call: "act", host: Fixtures.mac))
            try #require(await eventually { store.connection == .open })
            second.deliver(FakeHost.hostsFrame)
        } else {
            #expect(error == .hostError(call: "act", host: Fixtures.mac, message: interrupted))
            first.responder = responder
            store.resync(host: Fixtures.mac)
        }
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        #expect(store.error == error.localizedDescription)
        let calls = (first.sentFrames + second.sentFrames).filter { $0["call"]?.stringValue == "act" }
        #expect(calls.count == 1)
    }

    @Test func loadsSnapshotsOnConnect() async throws {
        let (store, socket, _) = try await connectedStore()
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let mac = try #require(store.host(Fixtures.mac))
        #expect(mac.snapshot?.threads.count == 4)
        #expect(mac.warps.map(\.name) == ["River Pilot"])
        #expect(mac.questionBatches)
        #expect(mac.syncGeneration == 1)
        let calls = socket.sentFrames.map { ($0["host"]?.stringValue ?? "", $0["call"]?.stringValue ?? "") }
        #expect(!calls.contains { $0.1.hasPrefix("push_") }, "the app registers for no push")
        #expect(calls.contains { $0 == (Fixtures.mac, "snapshot") })
        #expect(calls.contains { $0 == ("7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f", "snapshot") })
        #expect(ThreadGrouping.byWarp(hosts: store.hosts).first?.title == "River Pilot")
        store.stop()
    }

    @Test func aHostsSnapshotIsCurrentOnlyWhileTheStoreIsConnected() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(!store.hasCurrentSnapshot("not-a-host"))
        #expect(await eventually { store.hasCurrentSnapshot(Fixtures.mac) })
        socket.drop()
        #expect(await eventually { !store.hasCurrentSnapshot(Fixtures.mac) }, "a dropped connection takes the answer buttons away")
        #expect(store.host(Fixtures.mac)?.snapshot != nil, "the snapshot itself is kept")
    }

    @Test func eventsBeforeTheSnapshotAreBufferedAndApplied() async throws {
        let held = Held()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "snapshot", frame["host"]?.stringValue == Fixtures.mac {
                held.store(FakeHost.responder()(frame)!)
                return nil
            }
            return FakeHost.responder()(frame)
        })
        let events = try Fixtures.json("events.json").arrayValue!
        socket.deliver(events[0])
        socket.deliver(events[6])
        #expect(await eventually { held.frame != nil })
        try await Task.sleep(for: .milliseconds(20))
        #expect(store.host(Fixtures.mac)?.snapshot == nil)
        socket.deliver(held.frame!)
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let ship = store.host(Fixtures.mac)?.thread(Fixtures.ship)
        #expect(ship?.status == .running && ship?.compacting == true)
        store.stop()
    }

    @Test func liveEventsUpdateThreadsAndTranscripts() async throws {
        let (store, socket, _) = try await connectedStore()
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        #expect(store.transcript(key).items.map(\.id) == ["u1", "r1", "t1", "a1", "t2"])

        let events = try Fixtures.json("events.json").arrayValue!
        socket.deliver(events[1])
        socket.deliver(events[2])
        #expect(await eventually { store.transcript(key).items.last?.text == "Looking at the Origin check" })
        socket.deliver(events[10])
        #expect(await eventually { store.host(Fixtures.mac)?.thread(Fixtures.ship)?.status == .idle })
        #expect(store.transcript(key).items.last?.state == .complete)
        socket.deliver(events[17])
        #expect(await eventually { store.host(Fixtures.mac)?.thread(Fixtures.retired) == nil })
        socket.deliver(events[18])
        #expect(await eventually { store.host(Fixtures.mac)?.warps.map(\.name) == ["River Pilot", "Infra"] })
        store.stop()
    }

    /// A warp renamed on the Mac, or from the phone's arrange sheet, names
    /// its threads at once: rows, New message and Search read the host's
    /// warps, which a live `river-pilot-warps` event updates, not the snapshot's.
    @Test func aWarpRenamedLiveNamesItsThreadsWithoutANewSnapshot() async throws {
        let (store, socket, _) = try await connectedStore()
        #expect(await eventually { store.host(Fixtures.mac)?.thread(Fixtures.ship) != nil })
        let warp = "a1b2c3d4-0001-4000-8000-000000000001"
        func shipWarp() -> String? { Fleet.threads(hosts: store.hosts).first { $0.thread.id == Fixtures.ship }?.warpName }
        #expect(shipWarp() == "River Pilot")
        socket.deliver([
            "type": "event", "event": "river-pilot-warps", "host": .string(Fixtures.mac),
            "payload": [["id": .string(warp), "name": "Billing", "color": 3]],
        ])
        #expect(await eventually { store.host(Fixtures.mac)?.warps.first?.name == "Billing" })
        #expect(shipWarp() == "Billing", "the thread's warp name follows the live rename")
        #expect(store.host(Fixtures.mac)?.snapshot?.warps?.first?.name == "River Pilot", "no new snapshot was taken")
        store.stop()
    }

    @Test func sendsShowAsPendingUntilEchoedAndKeepFailures() async throws {
        let (store, socket, _) = try await connectedStore()
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })

        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "hello", request: "send-1")
        #expect(store.pending[key]?.map(\.item.text) == ["hello"])
        let echoed: JSONValue = [
            "type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-event",
            "payload": [
                "kind": "item", "threadId": .string(Fixtures.ship),
                "item": ["id": "send-1", "threadId": .string(Fixtures.ship), "kind": "user", "text": "hello", "state": "complete", "seq": 50],
            ],
        ]
        socket.deliver(echoed)
        #expect(await eventually { store.pending[key] == nil })
        #expect(store.transcript(key).items.last?.id == "send-1")

        socket.responder = FakeHost.responder(failing: ["act"])
        store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "again", request: "send-2")
        #expect(await eventually { store.pending[key]?.first?.error != nil })
        #expect(store.pending[key]?.first?.error?.contains("failed on purpose") == true)
        store.discardPending(key, id: "send-2")
        #expect(store.pending[key] == nil)
        store.stop()
    }

    @Test func aSendSteersAndClearsWhenEchoedInQueue() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)

        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "join now", request: "steer-live").value
        let sent = socket.sentFrames.last { $0["call"]?.stringValue == "act" }?["args"]?["action"]
        #expect(sent?["request"] == .string("steer-live"))
        #expect(sent?["delivery"] == .string("steer"))

        socket.deliver([
            "type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-event",
            "payload": [
                "kind": "queue", "threadId": .string(Fixtures.ship),
                "queued": [["id": "steer-live", "threadId": .string(Fixtures.ship), "prompt": "join now", "state": "queued", "steer": true]],
            ],
        ])
        #expect(await eventually { store.pending[key] == nil })
        let queued = try #require(store.host(Fixtures.mac)?.snapshot?.queued.first { $0.id == "steer-live" })
        #expect(queued.isSteering)
    }

    @Test func aDeletedThreadNeverReturnsAfterItsTombstone() async throws {
        let (store, socket, _) = try await connectedStore()
        #expect(await eventually { store.host(Fixtures.mac)?.thread(Fixtures.ship) != nil })
        socket.deliver([
            "type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-event",
            "payload": ["kind": "threadDeleted", "threadId": .string(Fixtures.ship), "deleted": true],
        ])
        #expect(await eventually { store.host(Fixtures.mac)?.thread(Fixtures.ship) == nil })
        let events = try Fixtures.json("events.json").arrayValue!
        socket.deliver(events[11])
        socket.deliver(events[0])
        socket.deliver(events[15])
        #expect(await eventually { store.host(Fixtures.mac)?.thread(Fixtures.janitor)?.status == .failed })
        #expect(store.host(Fixtures.mac)?.thread(Fixtures.ship) == nil)
        store.resync(host: Fixtures.mac)
        #expect(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        #expect(store.host(Fixtures.mac)?.thread(Fixtures.ship) == nil)
        #expect(store.host(Fixtures.mac)?.snapshot?.items.contains { $0.threadId == Fixtures.ship } == false)
        store.stop()
    }

    @Test func aLinkedComputerListedAsAwayIsDecodedAsAway() throws {
        let frame = #"""
            {"type":"hosts","hosts":[
              {"id":"hub","name":"Hub","protocol":1,"version":"1","online":true,"synced":true,"directPair":false},
              {"id":"vm","name":"VM","protocol":1,"version":"1","online":false,"synced":false,"directPair":false},
              {"id":"old","name":"Old","protocol":1,"version":"1"}
            ]}
            """#
        let decoded = try JSONDecoder().decode(RelayToClient.self, from: Data(frame.utf8))
        guard case .hosts(let hosts) = decoded else {
            Issue.record("not a hosts frame")
            return
        }
        #expect(hosts.map(\.id) == ["hub", "vm", "old"])
        #expect(hosts.map(\.online) == [true, false, nil])
        #expect(hosts.map(\.synced) == [true, false, nil])
        #expect(hosts.map(\.directPair) == [false, false, nil])
        #expect(hosts.map(\.isAway) == [false, true, false])
    }

    @Test func offlineHostsKeepTheirSnapshotAndResyncOnReturn() async throws {
        let (store, socket, _) = try await connectedStore()
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        socket.deliver(["type": "hosts", "hosts": []])
        #expect(await eventually { store.host(Fixtures.mac)?.online == false })
        #expect(store.host(Fixtures.mac)?.snapshot?.threads.count == 4)
        socket.deliver(FakeHost.hostsFrame)
        #expect(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        #expect(store.host(Fixtures.mac)?.online == true)
        store.stop()
    }

    @Test func transportLossRefreshesUnchangedHostsOnceWithoutClearingCachedData() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let snapshot = store.host(Fixtures.mac)?.snapshot
        let transcript = store.transcript(key)
        let held = Held()
        socket.responder = { frame in
            guard let response = FakeHost.responder()(frame) else { return nil }
            if frame["call"]?.stringValue == "transcript_page" {
                held.store(response)
                return nil
            }
            return response
        }
        let calls = socket.sentFrames.filter {
            $0["call"]?.stringValue == "snapshot" && $0["host"]?.stringValue == Fixtures.mac
        }.count

        store.apply(.state(.offline("Disconnected")))
        #expect(store.host(Fixtures.mac)?.online == false)
        #expect(store.host(Fixtures.mac)?.snapshot == snapshot)
        #expect(store.transcript(key) == transcript)
        store.apply(.state(.connecting))
        #expect(store.host(Fixtures.mac)?.snapshot == snapshot)
        #expect(store.transcript(key) == transcript)

        store.apply(.state(.open))
        let hosts = try Fixtures.hosts()
        store.apply(.hosts(hosts))
        store.apply(.hosts(hosts))
        #expect(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        store.apply(.hosts(hosts))
        #expect(store.host(Fixtures.mac)?.online == true)
        #expect(socket.sentFrames.filter {
            $0["call"]?.stringValue == "snapshot" && $0["host"]?.stringValue == Fixtures.mac
        }.count == calls + 1)
        try #require(await eventually { held.frame != nil })
        #expect(store.transcript(key).items == transcript.items)
        #expect(store.transcript(key).loaded)
        #expect(store.transcript(key).loading)
        #expect(store.transcript(key).generation == 1)
        socket.deliver(try #require(held.frame))
        try #require(await eventually { store.transcript(key).generation == 2 })
        #expect(store.transcript(key).items == transcript.items)
        #expect(store.transcript(key).loaded)
        #expect(!store.transcript(key).loading)
    }

    @Test func aRelayRestartReconnectsReloadsHostsAndTheOpenTranscript() async throws {
        let (store, first, opener) = try await connectedStore()
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })

        let second = ScriptedSocket()
        second.responder = FakeHost.responder()
        opener.enqueue(second)
        first.drop()
        #expect(await eventually { store.hosts.allSatisfy { !$0.online } })
        #expect(await eventually { store.connection == .open })
        second.deliver(FakeHost.hostsFrame)
        #expect(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).generation == 2 })
        let calls = second.sentFrames.compactMap { $0["call"]?.stringValue }
        #expect(calls.contains("snapshot") && calls.contains("transcript_page"))
        store.stop()
    }

    @Test func resyncReplacesCachedItemsAndReplaysEventsDuringThePageLoad() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        #expect(store.transcript(key).items.contains { $0.id == "r1" })

        let held = Held()
        socket.responder = { frame in
            guard let response = FakeHost.responder()(frame) else { return nil }
            if frame["call"]?.stringValue == "transcript_page" {
                var result = response["result"]!.objectValue!
                result["items"] = .array(result["items"]!.arrayValue!.filter { $0["id"]?.stringValue != "r1" }.map { item in
                    guard item["id"]?.stringValue == "a1" else { return item }
                    var updated = item.objectValue!
                    updated["text"] = "Updated while disconnected"
                    return .object(updated)
                })
                held.store(["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": .object(result)])
                return nil
            }
            return response
        }
        store.resync()
        #expect(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        store.ensureTranscript(key)
        #expect(await eventually { held.frame != nil })
        store.apply(.event(host: Fixtures.mac, event: "river-pilot-event", payload: [
            "kind": "item", "threadId": .string(Fixtures.ship),
            "item": ["id": "fresh", "threadId": .string(Fixtures.ship), "kind": "assistant", "text": "live", "state": "running", "seq": 100],
        ]))
        socket.deliver(held.frame!)
        #expect(await eventually { store.transcript(key).generation == 2 && !store.transcript(key).loading })
        #expect(!store.transcript(key).items.contains { $0.id == "r1" })
        #expect(store.transcript(key).items.first { $0.id == "a1" }?.text == "Updated while disconnected")
        #expect(store.transcript(key).items.last?.id == "fresh")
    }

    @Test func retryEventsDiscardItemsThatOnlyExistInAnOutstandingPage() async throws {
        let held = Held()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                held.store(FakeHost.responder()(frame)!)
                return nil
            }
            return FakeHost.responder()(frame)
        })
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { held.frame != nil })
        #expect(!store.transcript(key).items.contains { $0.id == "r1" })
        store.apply(.event(host: Fixtures.mac, event: "river-pilot-event", payload: [
            "kind": "retry", "threadId": .string(Fixtures.ship), "discarded": ["r1"],
        ]))
        socket.deliver(held.frame!)
        #expect(await eventually { store.transcript(key).loaded })
        #expect(!store.transcript(key).items.contains { $0.id == "r1" })
    }

    private func shipEvent(title: String, setup: JSONValue?) throws -> JSONValue {
        let snapshot = try Fixtures.json("result_snapshot.json")["result"]!
        var thread = snapshot["threads"]!.arrayValue!.first { $0["id"]?.stringValue == Fixtures.ship }!.objectValue!
        thread["title"] = .string(title)
        thread["setup"] = setup ?? .null
        return [
            "type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-event",
            "payload": ["kind": "thread", "threadId": .string(Fixtures.ship), "thread": .object(thread), "items": []],
        ]
    }

    private static func pageCalls(_ socket: ScriptedSocket) -> Int {
        socket.sentFrames.filter { $0["call"]?.stringValue == "transcript_page" }.count
    }

    @Test func aLoadedTranscriptIsReloadedWhenItsThreadSetupClears() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        socket.deliver(try shipEvent(title: "Copying", setup: ["state": "preparing", "detail": "Copying history"]))
        #expect(await eventually { store.host(Fixtures.mac)?.thread(Fixtures.ship)?.title == "Copying" })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        #expect(Self.pageCalls(socket) == 1)
        #expect(!store.transcript(key).items.contains { $0.id == "copied" })

        socket.responder = copiedHost
        socket.deliver(try shipEvent(title: "Copied", setup: nil))
        #expect(await eventually { store.transcript(key).items.contains { $0.id == "copied" } })
        #expect(Self.pageCalls(socket) == 2)
        #expect(store.transcript(key).loaded)
    }

    @Test func aSetupThatClearsDuringAPageLoadReloadsOnceTheLoadEnds() async throws {
        let held = Held()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "transcript_page", held.frame == nil {
                held.store(FakeHost.responder()(frame)!)
                return nil
            }
            return copiedHost(frame)
        })
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        socket.deliver(try shipEvent(title: "Copying", setup: ["state": "preparing", "detail": "Copying history"]))
        #expect(await eventually { store.host(Fixtures.mac)?.thread(Fixtures.ship)?.title == "Copying" })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { held.frame != nil })

        socket.deliver(try shipEvent(title: "Copied", setup: nil))
        #expect(await eventually { store.host(Fixtures.mac)?.thread(Fixtures.ship)?.title == "Copied" })
        #expect(Self.pageCalls(socket) == 1)
        socket.deliver(held.frame!)
        #expect(await eventually { store.transcript(key).items.contains { $0.id == "copied" } })
        #expect(Self.pageCalls(socket) == 2)
        #expect(store.transcript(key).loaded)
    }

    @Test func answersUseBatchesWhenTheHostSupportsThem() async throws {
        let (store, socket, _) = try await connectedStore()
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        try await store.answer(host: Fixtures.mac, threadId: Fixtures.review, id: "q1", answers: ["q1": Answer(selected: ["Roots"])])
        let call = try #require(socket.sentFrames.last { $0["call"]?.stringValue == "answer_question" })
        #expect(call["args"]?["answers"]?["q1"]?["selected"] == ["Roots"])
        await #expect(throws: StoreError.hostNotReady) {
            try await store.answer(host: "unknown", threadId: "t", id: "q", answers: [:])
        }
        store.stop()
    }

    @Test func dismissalsCloseAQuestionWhenTheHostSupportsThem() async throws {
        let (store, socket, _) = try await connectedStore()
        #expect(await eventually { store.host(Fixtures.mac)?.questionDismiss == true })
        try await store.dismiss(host: Fixtures.mac, threadId: Fixtures.review, id: "q1")
        let call = try #require(socket.sentFrames.last { $0["call"]?.stringValue == "dismiss_question" })
        #expect(call["args"] == ["threadId": .string(Fixtures.review), "id": "q1"])
        #expect(!socket.sentFrames.contains { $0["call"]?.stringValue == "answer_question" })
        await #expect(throws: StoreError.hostNotReady) {
            try await store.dismiss(host: "unknown", threadId: "t", id: "q")
        }
        store.stop()
    }

    @Test func startingAThreadNamesItsProjectButNoFolderAndRepeatsTheSameIDs() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot?.capabilities?.newThreads == true })
        let key = try await store.startThread(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Add retries", warp: "w1")
        #expect(key == ThreadKey(host: Fixtures.mac, thread: "n1"))
        _ = try await store.startThread(host: Fixtures.mac, id: "n1", request: "r1", prompt: "Add retries")
        let calls = socket.sentFrames.filter { $0["call"]?.stringValue == "create_thread" }
        #expect(calls.map { $0["args"] } == [
            ["id": "n1", "request": "r1", "prompt": "Add retries", "warp": "w1"],
            ["id": "n1", "request": "r1", "prompt": "Add retries"],
        ])
        await #expect(throws: StoreError.hostNotReady) {
            try await store.startThread(host: "unknown", id: "n2", request: "r2", prompt: "Go")
        }
    }

    @Test func repeatedOpensUseTheCacheWithoutAnotherPageRequest() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let original = store.transcript(key)
        let held = Held()
        socket.responder = { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                held.store(FakeHost.responder()(frame)!)
                return nil
            }
            return FakeHost.responder()(frame)
        }
        for _ in 0..<30 {
            store.releaseTranscript(key)
            store.ensureTranscript(key)
            #expect(store.transcript(key) == original)
        }
        #expect(Self.pageCalls(socket) == 1)
        #expect(held.frame == nil)
    }

    @Test func cachedRefreshKeepsMessagesAndControlsVisibleUntilTheReply() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let original = store.transcript(key).items
        let held = Held()
        socket.responder = { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                held.store(FakeHost.responder()(frame)!)
                return nil
            }
            return FakeHost.responder()(frame)
        }
        store.resync(host: Fixtures.mac)
        #expect(await eventually { held.frame != nil })
        #expect(store.transcript(key).loaded)
        #expect(store.transcript(key).loading)
        #expect(store.transcript(key).items == original)
        socket.deliver(held.frame!)
        #expect(await eventually { store.transcript(key).generation == 2 })
        #expect(store.transcript(key).items == original)
    }

    @Test func failedRefreshKeepsCachedMessagesAndRetriesWithoutAnotherSnapshot() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let original = store.transcript(key).items
        socket.responder = FakeHost.responder(failing: ["transcript_page"])
        store.resync(host: Fixtures.mac)
        #expect(await eventually { store.transcript(key).error != nil })
        #expect(store.transcript(key).loaded)
        #expect(!store.transcript(key).loading)
        #expect(store.transcript(key).items == original)
        socket.responder = FakeHost.responder()
        store.ensureTranscript(key)
        #expect(store.transcript(key).items == original)
        #expect(await eventually { store.transcript(key).generation == 2 && !store.transcript(key).loading })
        #expect(store.transcript(key).error == nil)
        #expect(Self.pageCalls(socket) == 3)
    }

    @Test func inactiveTranscriptRemainsCachedAcrossResyncAndRefreshesOnlyWhenOpened() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let original = store.transcript(key).items
        store.releaseTranscript(key)
        store.resync(host: Fixtures.mac)
        #expect(await eventually { store.host(Fixtures.mac)?.syncGeneration == 2 })
        #expect(store.transcript(key).items == original)
        #expect(Self.pageCalls(socket) == 1)
        store.ensureTranscript(key)
        #expect(store.transcript(key).items == original)
        #expect(await eventually { store.transcript(key).generation == 2 })
        #expect(Self.pageCalls(socket) == 2)
    }

    @Test func transportLossInvalidatesSyncWithoutClearingCachedData() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let original = store.transcript(key).items
        store.apply(.state(.offline("fixture disconnect")))
        #expect(store.host(Fixtures.mac)?.online == false)
        #expect(store.host(Fixtures.mac)?.snapshot != nil)
        #expect(store.transcript(key).items == original)
        store.ensureTranscript(key)
        #expect(Self.pageCalls(socket) == 1)
        store.apply(.state(.open))
        store.apply(.hosts(try FakeHost.hostsFrame["hosts"]!.decode([HostInfo].self)))
        #expect(await eventually { store.transcript(key).generation == 2 })
        #expect(Self.pageCalls(socket) == 2)
    }

    @Test func coldLoadsShowPendingQuestionsAndApprovalsBeforeThePageArrives() async throws {
        let held = Held()
        let (store, _, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                held.store(frame)
                return nil
            }
            return FakeHost.responder()(frame)
        })
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.review)
        let approvalKey = ThreadKey(host: Fixtures.mac, thread: Fixtures.janitor)
        store.ensureTranscript(key)
        store.ensureTranscript(approvalKey)
        #expect(store.transcript(key).loading)
        #expect(!store.transcript(key).loaded)
        let entries = store.transcript(key).entries + store.transcript(approvalKey).entries
        let requests = entries.compactMap { entry -> Item? in
            if case .item(let item) = entry, item.isPendingRequest { return item }
            return nil
        }
        #expect(requests.contains { $0.kind == .question })
        #expect(requests.contains { $0.kind == .approval })
    }

    @Test func legacyNotificationEventsCarryExplicitIdentityIntoTheCache() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let events = try #require(try Fixtures.json("events.json").arrayValue)
        socket.deliver(events[9])
        #expect(await eventually { store.transcript(key).items.contains { $0.id == "n1" } })
        let notification = try #require(store.transcript(key).items.first { $0.id == "n1" })
        #expect(notification.notification == true)
        store.releaseTranscript(key)
        store.ensureTranscript(key)
        #expect(store.transcript(key).entries.contains(.item(notification)))
        socket.responder = { frame in
            guard let response = FakeHost.responder()(frame) else { return nil }
            guard frame["call"]?.stringValue == "transcript_page" else { return response }
            var result = response["result"]!.objectValue!
            var items = result["items"]!.arrayValue!
            items.append(events[9]["payload"]!["item"]!)
            result["items"] = .array(items)
            return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": .object(result)]
        }
        store.resync(host: key.host)
        #expect(await eventually { store.transcript(key).generation == 2 })
        #expect(store.transcript(key).entries.contains(.item(notification)))
    }

    @Test func refreshedPagesReplayNotificationAndQuestionResolutionEvents() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let held = Held()
        socket.responder = { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                held.store(FakeHost.responder()(frame)!)
                return nil
            }
            return FakeHost.responder()(frame)
        }
        store.resync(host: key.host)
        #expect(await eventually { held.frame != nil })
        store.apply(.event(host: key.host, event: "river-pilot-event", payload: [
            "kind": "notification", "threadId": .string(key.thread),
            "item": ["id": "a1", "threadId": .string(key.thread), "kind": "assistant", "state": "complete",
                     "seq": 5, "text": "Delivered notification", "notification": true],
        ]))
        for state in ["pending", "resolved"] {
            store.apply(.event(host: key.host, event: "river-pilot-event", payload: [
                "kind": "item", "threadId": .string(key.thread),
                "item": ["id": "question-live", "threadId": .string(key.thread), "kind": "question", "state": .string(state),
                         "seq": 100, "text": "Decision"],
            ]))
        }
        socket.deliver(held.frame!)
        #expect(await eventually { store.transcript(key).generation == 2 })
        let transcript = store.transcript(key)
        let notification = try #require(transcript.items.first { $0.id == "a1" })
        #expect(notification.notification == true)
        #expect(transcript.entries.contains(.item(notification)))
        #expect(transcript.items.first { $0.id == "question-live" }?.state == .resolved)
        #expect(transcript.entries.contains { entry in
            if case .item(let item) = entry { return item.id == "question-live" && item.state == .resolved }
            return false
        })
    }

    @Test(arguments: [false, true])
    func lateCancelledPagesCannotOverwriteRefreshedTranscripts(disconnect: Bool) async throws {
        let held = Held()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                held.store(FakeHost.responder()(frame)!)
                return nil
            }
            return FakeHost.responder()(frame)
        })
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { held.frame != nil })
        socket.responder = copiedHost
        if disconnect {
            store.apply(.state(.offline("fixture disconnect")))
            #expect(!store.transcript(key).loading)
            store.apply(.state(.open))
            socket.deliver(FakeHost.hostsFrame)
        } else {
            store.resync(host: key.host)
        }
        #expect(await eventually { store.transcript(key).generation == 2 })
        #expect(store.transcript(key).items.contains { $0.id == "copied" })
        socket.deliver(held.frame!)
        let barrier = RuntimeEvent(kind: "thread", threadId: key.thread, thread: RiverPilotThread(id: key.thread, title: "After stale reply"))
        socket.deliver(["type": "event", "host": .string(key.host), "event": "river-pilot-event", "payload": try JSONValue(encoding: barrier)])
        #expect(await eventually { store.host(key.host)?.thread(key.thread)?.title == "After stale reply" })
        #expect(store.transcript(key).items.contains { $0.id == "copied" })
        #expect(store.transcript(key).generation == 2)
    }

    /// The snapshot's running tool call `t2` (seq 6) is older than every page and shows above the newest
    /// one. An earlier page put under it must not hide it, or the next "Load earlier" only reveals it and
    /// reads nothing.
    @Test func loadEarlierNeverHidesARowAlreadyShown() async throws {
        let responder = FakeHost.responder()
        func page(_ seqs: ClosedRange<Int>, before: Int?) throws -> JSONValue {
            let items = seqs.map { Item(id: "n\($0)", seq: $0, threadId: Fixtures.ship, kind: .assistant, text: "Reply \($0)", state: .complete) }
            return try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: items, before: before))
        }
        let latest = try page(30...40, before: 30)
        let middle = try page(20...29, before: 20)
        let oldest = try page(10...19, before: nil)
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                let before = frame["args"]?["before"]
                let result = before == nil ? latest : before == 30 ? middle : oldest
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": result]
            }
            return responder(frame)
        })
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        func showsRunningTool() -> Bool {
            store.transcript(key).shown.contains { entry in
                if case .work(_, let ids, _) = entry { return ids.contains("t2") }
                return false
            }
        }
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded && !store.transcript(key).loading })
        #expect(showsRunningTool(), "the snapshot's running tool call shows above the newest page")
        #expect(!store.transcript(key).hidesEarlier)

        store.loadEarlier(key)
        #expect(await eventually { !store.transcript(key).loading && store.transcript(key).before == 20 })
        #expect(showsRunningTool(), "the earlier page hid a row already shown")
        #expect(!store.transcript(key).hidesEarlier, "nothing loaded is hidden, so the next tap reads a page")

        store.loadEarlier(key)
        #expect(await eventually { !store.transcript(key).loading && store.transcript(key).before == nil })
        #expect(Self.pageCalls(socket) == 3)
        #expect(showsRunningTool())
    }

    @Test func latestRefreshReplacesUnverifiedHistoryIncludingCompletedItemsDiscardedOffline() async throws {
        let responder = FakeHost.responder()
        let latest: JSONValue = [
            "threadId": .string(Fixtures.ship), "before": 10,
            "items": [
                ["id": "recent", "seq": 10, "threadId": .string(Fixtures.ship), "kind": "user", "state": "complete", "text": "Recent"],
                ["id": "newest", "seq": 20, "threadId": .string(Fixtures.ship), "kind": "assistant", "state": "complete", "text": "Newest", "notification": true],
            ],
        ]
        let earlier: JSONValue = [
            "threadId": .string(Fixtures.ship), "before": .null,
            "items": [["id": "old", "seq": 1, "threadId": .string(Fixtures.ship), "kind": "user", "state": "complete", "text": "Earlier"]],
        ]
        let cachedEarlier: JSONValue = [
            "threadId": .string(Fixtures.ship), "before": .null,
            "items": .array(earlier["items"]!.arrayValue! + [
                ["id": "discarded", "seq": 2, "threadId": .string(Fixtures.ship), "kind": "tool", "state": "complete", "text": "Discarded by an offline retry"],
            ]),
        ]
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                let page = frame["args"]?["before"] == nil ? latest : cachedEarlier
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": page]
            }
            return responder(frame)
        })
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        store.loadEarlier(key)
        #expect(await eventually { !store.transcript(key).loading && store.transcript(key).before == nil })
        #expect(store.transcript(key).items.map(\.id) == ["old", "discarded", "t2", "recent", "newest"])
        socket.responder = { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                let page = frame["args"]?["before"] == nil ? latest : earlier
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": page]
            }
            return responder(frame)
        }
        store.resync(host: key.host)
        #expect(await eventually { store.transcript(key).generation == 2 })
        #expect(store.transcript(key).items.map(\.id) == ["t2", "recent", "newest"])
        #expect(store.transcript(key).before == 10)
        store.loadEarlier(key)
        #expect(await eventually { !store.transcript(key).loading && store.transcript(key).before == nil })
        #expect(store.transcript(key).items.map(\.id) == ["old", "t2", "recent", "newest"])
        #expect(Self.pageCalls(socket) == 4)
    }

    @Test(arguments: [250, 150, 100])
    func refreshFetchesOnlyTheVisibleAnchorRangeAndPublishesItAtomically(anchorSeq: Int) async throws {
        let items = (1...300).map { (seq: Int) in
            Item(id: "item-\(seq)", seq: seq, threadId: Fixtures.ship, kind: .user, text: "Prompt \(seq)", state: .complete)
        }
        let latest = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: Array(items[200...]), before: 201))
        let middle = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: Array(items[100..<200]), before: 101))
        let oldest = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: Array(items[..<100]), before: nil))
        let initialPages = [0: latest, 201: middle, 101: oldest]
        var snapshot = try Fixtures.json("result_snapshot.json")["result"]!.decode(Snapshot.self)
        snapshot.items = []
        let snapshotJSON = try JSONValue(encoding: snapshot)
        let responder = FakeHost.responder()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": snapshotJSON]
            }
            if frame["call"]?.stringValue == "transcript_page" {
                let cursor = Int(frame["args"]?["before"]?.numberValue ?? 0)
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": initialPages[cursor]!]
            }
            return responder(frame)
        })
        defer { store.stop() }
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        try #require(await eventually { store.host(key.host)?.syncGeneration == 1 })
        store.ensureTranscript(key)
        try #require(await eventually { store.transcript(key).loaded })
        for cursor in [Int?(101), nil] {
            store.loadEarlier(key)
            try #require(await eventually { !store.transcript(key).loading && store.transcript(key).before == cursor })
        }
        #expect(store.transcript(key).items == items)
        store.setTranscriptAnchor(key, entryID: "item-\(anchorSeq == 150 ? 250 : anchorSeq)")
        let refreshedOldest = try JSONValue(encoding: TranscriptPage(threadId: key.thread, items: Array(items[..<99]), before: nil))
        let refreshedPages = [0: latest, 201: middle, 101: refreshedOldest]
        let held = Held()
        socket.responder = { frame in
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": snapshotJSON]
            }
            if frame["call"]?.stringValue == "transcript_page" {
                let cursor = Int(frame["args"]?["before"]?.numberValue ?? 0)
                held.store(["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": refreshedPages[cursor]!])
                return nil
            }
            return responder(frame)
        }
        store.resync(host: key.host)
        let pageCount = anchorSeq >= 201 ? 1 : anchorSeq >= 101 ? 2 : 3
        let live = Item(id: "live", seq: 301, threadId: key.thread, kind: .assistant, text: "Delivered during refresh", state: .complete, notification: true)
        for index in 0..<pageCount {
            try #require(await eventually { Self.pageCalls(socket) == 4 + index })
            let pending = store.transcript(key)
            #expect(pending.loaded && pending.loading)
            #expect(pending.generation == 1)
            #expect(pending.items == items + (index == 0 ? [] : [live]))
            if index == 0 {
                store.setTranscriptAnchor(key, entryID: "item-\(anchorSeq)")
                store.apply(.event(host: key.host, event: "river-pilot-event", payload: try JSONValue(encoding: RuntimeEvent(kind: "notification", threadId: key.thread, item: live))))
            }
            socket.deliver(try #require(held.frame))
        }
        try #require(await eventually { store.transcript(key).generation == 2 && !store.transcript(key).loading })
        let refreshed = store.transcript(key)
        let lower = anchorSeq >= 201 ? 201 : anchorSeq >= 101 ? 101 : 1
        #expect(refreshed.items == items.filter { $0.seq! >= lower && $0.seq != 100 } + [live])
        #expect(refreshed.before == (lower == 1 ? nil : lower))
        #expect(refreshed.scrollAnchor?.seq == (anchorSeq == 100 ? 99 : anchorSeq))
        #expect(refreshed.scrollAnchor?.entryID == "item-\(anchorSeq == 100 ? 99 : anchorSeq)")
        #expect(Self.pageCalls(socket) == 3 + pageCount)
    }

    @Test(arguments: [false, true])
    func workDetailsAnchorTheVisibleItemBeyondTheFirstSnapshotTool(deleted: Bool) async throws {
        let items = (1...300).map { (seq: Int) in
            Item(id: "work-item-\(seq)", seq: seq, threadId: Fixtures.ship, kind: seq == 1 ? .tool : .reasoning,
                 text: "Work \(seq)", state: seq == 1 ? .running : .complete)
        }
        let initial = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: Array(items[..<200]), before: nil))
        let latest = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: Array(items[200...]), before: 201))
        let middle = try JSONValue(encoding: TranscriptPage(
            threadId: Fixtures.ship, items: items[100..<200].filter { !deleted || $0.seq != 150 }, before: 101))
        var snapshot = try Fixtures.json("result_snapshot.json")["result"]!.decode(Snapshot.self)
        snapshot.items = [items[0]]
        let snapshotJSON = try JSONValue(encoding: snapshot)
        let responder = FakeHost.responder()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": snapshotJSON]
            }
            if frame["call"]?.stringValue == "transcript_page" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": initial]
            }
            return responder(frame)
        })
        defer { store.stop() }
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        try #require(await eventually { store.host(key.host)?.syncGeneration == 1 })
        store.ensureTranscript(key)
        try #require(await eventually { store.transcript(key).loaded })
        let entryID = try #require(store.transcript(key).entries.first?.id)
        store.setTranscriptAnchor(key, entryID: entryID)
        #expect(store.transcript(key).scrollAnchor?.seq == 1)
        store.setTranscriptAnchor(key, entryID: entryID, itemID: items[99].id)
        store.setTranscriptAnchor(key, entryID: entryID, itemID: items[149].id)
        #expect(store.transcript(key).scrollAnchor?.seq == 150)
        let held = Held()
        socket.responder = { frame in
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": snapshotJSON]
            }
            if frame["call"]?.stringValue == "transcript_page" {
                let page = frame["args"]?["before"] == nil ? latest : middle
                held.store(["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": page])
                return nil
            }
            return responder(frame)
        }
        store.resync(host: key.host)
        for count in 2...3 {
            try #require(await eventually { Self.pageCalls(socket) == count })
            #expect(store.transcript(key).items == Array(items[..<200]))
            #expect(store.transcript(key).scrollAnchor?.seq == 150)
            socket.deliver(try #require(held.frame))
        }
        try #require(await eventually { store.transcript(key).generation == 2 && !store.transcript(key).loading })
        let refreshed = store.transcript(key)
        let restoredSeq = deleted ? 149 : 150
        #expect(refreshed.items == [items[0]] + items[100...].filter { !deleted || $0.seq != 150 })
        #expect(refreshed.before == 101)
        #expect(refreshed.scrollAnchor?.entryID == entryID)
        #expect(refreshed.scrollAnchor?.seq == restoredSeq)
        #expect(refreshed.scrollAnchor?.itemID == "work-item-\(restoredSeq)")
        #expect(Self.pageCalls(socket) == 3)
    }

    enum AnchorRefreshFailure: CaseIterable {
        case request, cursor, pageLimit, byteLimit
    }

    @Test(arguments: AnchorRefreshFailure.allCases)
    func failedAnchorRefreshKeepsCachedRowsAndAnchorUntilRetry(failure: AnchorRefreshFailure) async throws {
        let items = [
            Item(id: "old", seq: 1, threadId: Fixtures.ship, kind: .user, text: "Older prompt", state: .complete),
            Item(id: "recent", seq: 1_000, threadId: Fixtures.ship, kind: .user, text: "Recent prompt", state: .complete),
        ]
        let initial = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: items, before: nil))
        var snapshot = try Fixtures.json("result_snapshot.json")["result"]!.decode(Snapshot.self)
        snapshot.items = []
        let snapshotJSON = try JSONValue(encoding: snapshot)
        let responder = FakeHost.responder()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": snapshotJSON]
            }
            if frame["call"]?.stringValue == "transcript_page" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": initial]
            }
            return responder(frame)
        })
        defer { store.stop() }
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        try #require(await eventually { store.host(key.host)?.syncGeneration == 1 })
        store.ensureTranscript(key)
        try #require(await eventually { store.transcript(key).loaded })
        store.setTranscriptAnchor(key, entryID: "old")
        let anchor = store.transcript(key).scrollAnchor
        socket.responder = { frame in
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": snapshotJSON]
            }
            if frame["call"]?.stringValue == "transcript_page" {
                let before = frame["args"]?["before"]?.numberValue
                if before != nil, failure == .request {
                    return ["type": "error", "host": frame["host"]!, "id": frame["id"]!, "error": "History unavailable"]
                }
                if before != nil, failure == .byteLimit {
                    let page: JSONValue = [
                        "threadId": .string(Fixtures.ship), "before": .null,
                        "items": [["id": "old", "seq": 1, "threadId": .string(Fixtures.ship), "kind": "user", "state": "complete", "text": .string(String(repeating: "x", count: 8 * 1_024 * 1_024))]],
                    ]
                    return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": page]
                }
                let cursor = before.map { failure == .cursor ? $0 : $0 - 1 } ?? 1_000
                let page: JSONValue = [
                    "threadId": .string(Fixtures.ship), "before": .number(cursor),
                    "items": [["id": .string("fresh-\(cursor)"), "seq": .number(cursor), "threadId": .string(Fixtures.ship), "kind": "user", "state": "complete", "text": "Fresh history"]],
                ]
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": page]
            }
            return responder(frame)
        }
        store.resync(host: key.host)
        try #require(await eventually {
            (store.error != nil || store.transcript(key).error != nil) && !store.transcript(key).loading
        })
        let failed = store.transcript(key)
        let limitReached = failure == .pageLimit || failure == .byteLimit
        #expect((failed.error == nil) == limitReached)
        #expect((store.error != nil) == limitReached)
        #expect(failed.loaded)
        #expect(failed.generation == 1)
        #expect(failed.items == items)
        #expect(failed.scrollAnchor == anchor)
        #expect(failed.before == nil)
        let calls = failure == .pageLimit ? 21 : 3
        #expect(Self.pageCalls(socket) == calls)
        socket.responder = { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": initial]
            }
            return responder(frame)
        }
        store.ensureTranscript(key)
        try #require(await eventually { store.transcript(key).generation == 2 && !store.transcript(key).loading })
        #expect(store.transcript(key).error == nil)
        #expect(store.transcript(key).items == items)
        #expect(store.transcript(key).scrollAnchor == anchor)
        #expect(Self.pageCalls(socket) == calls + 1)
    }

    @Test(arguments: [false, true])
    func controlAndLiveIslandsCannotHideAMissingHistoryPage(liveIsland: Bool) async throws {
        let responder = FakeHost.responder()
        let items = (1...300).map { seq in
            Item(id: "entry-\(seq)", seq: seq, threadId: Fixtures.ship, kind: seq == 250 ? .tool : .user,
                 text: "\(seq)", state: .complete)
        }
        let initial = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: Array(items.prefix(100)), before: nil))
        let latest = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: Array(items.suffix(100)), before: 201))
        let gap = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: Array(items[100..<200]), before: 101))
        var initialSnapshot = try Fixtures.json("result_snapshot.json")["result"]!.decode(Snapshot.self)
        initialSnapshot.items = []
        let initialSnapshotJSON = try JSONValue(encoding: initialSnapshot)
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": initialSnapshotJSON]
            }
            if frame["call"]?.stringValue == "transcript_page" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": initial]
            }
            return responder(frame)
        })
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        #expect(store.transcript(key).before == nil)
        var island = items[249]
        island.state = .running
        if liveIsland {
            store.apply(.event(host: key.host, event: "river-pilot-event", payload: try JSONValue(encoding: RuntimeEvent(kind: "item", threadId: key.thread, item: island))))
        }
        var snapshot = try Fixtures.json("result_snapshot.json")["result"]!.decode(Snapshot.self)
        snapshot.items = liveIsland ? [] : [island]
        let refreshedSnapshot = try JSONValue(encoding: snapshot)
        socket.responder = { frame in
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": refreshedSnapshot]
            }
            if frame["call"]?.stringValue == "transcript_page" {
                let before = frame["args"]?["before"]
                let page = before == nil ? latest : before == 201 ? gap : initial
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": page]
            }
            return responder(frame)
        }
        store.resync(host: key.host)
        #expect(await eventually { store.transcript(key).generation == 2 })
        #expect(store.transcript(key).items.compactMap(\.seq) == Array(201...300))
        #expect(store.transcript(key).before == 201)
        store.loadEarlier(key)
        #expect(await eventually { !store.transcript(key).loading && store.transcript(key).before == 101 })
        #expect(store.transcript(key).items.compactMap(\.seq) == Array(101...300))
        #expect(!store.transcript(key).hidesEarlier, "a fetched page shows")
        store.loadEarlier(key)
        #expect(await eventually { !store.transcript(key).loading && store.transcript(key).before == nil })
        #expect(store.transcript(key).items.compactMap(\.seq) == Array(1...300))
        #expect(!store.transcript(key).hidesEarlier, "a fetched page shows")
        #expect(Self.pageCalls(socket) == 4)
        store.setTranscriptAnchor(key, entryID: "entry-50")
        store.setTranscriptAnchor(key, entryID: nil)
        #expect(store.transcript(key).shown.count == TranscriptState.window, "following the newest shrinks the window")
        while store.transcript(key).hidesEarlier { store.revealEarlier(key) }
        #expect(Array(store.transcript(key).shown) == store.transcript(key).entries)
    }

    @Test func cacheEvictsLeastRecentlyOpenedTranscriptsButNotTheVisibleOne() async throws {
        let responder = FakeHost.responder()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            guard let response = responder(frame) else { return nil }
            guard frame["call"]?.stringValue == "transcript_page", let thread = frame["args"]?["threadId"] else { return response }
            var result = response["result"]!.objectValue!
            result["threadId"] = thread
            result["items"] = .array(result["items"]!.arrayValue!.map { item in
                var fields = item.objectValue!
                fields["threadId"] = thread
                return .object(fields)
            })
            return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": .object(result)]
        })
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let visible = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(visible)
        #expect(await eventually { store.transcript(visible).loaded })
        for index in 0..<10 {
            let key = ThreadKey(host: Fixtures.mac, thread: "cached-\(index)")
            let event = RuntimeEvent(kind: "thread", threadId: key.thread, thread: RiverPilotThread(id: key.thread, title: key.thread))
            store.apply(.event(host: key.host, event: "river-pilot-event", payload: try JSONValue(encoding: event)))
            store.ensureTranscript(key)
            #expect(await eventually { store.transcript(key).loaded })
            store.releaseTranscript(key)
        }
        #expect(store.transcript(visible).loaded)
        #expect(!store.transcript(ThreadKey(host: Fixtures.mac, thread: "cached-0")).loaded)
        #expect(!store.transcript(ThreadKey(host: Fixtures.mac, thread: "cached-1")).loaded)
        #expect(store.transcript(ThreadKey(host: Fixtures.mac, thread: "cached-2")).loaded)
        #expect(store.transcripts.count == 9)
        #expect(Self.pageCalls(socket) == 11)
    }

    enum HeldPageKind: CaseIterable {
        case initial, refresh, earlier
    }

    @Test(arguments: HeldPageKind.allCases)
    func inactiveLoadsRespectTheCacheLimitAndEvictedRepliesStayDiscarded(kind: HeldPageKind) async throws {
        let responder: @Sendable (JSONValue) -> JSONValue? = { frame in
            guard frame["call"]?.stringValue == "transcript_page", let thread = frame["args"]?["threadId"] else {
                return FakeHost.responder()(frame)
            }
            return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": [
                "threadId": thread, "before": 100,
                "items": [["id": "recent", "seq": 100, "threadId": thread, "kind": "user", "state": "complete", "text": "Recent"]],
            ]]
        }
        let (store, socket, _) = try await connectedStore(responder: responder)
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let held = (0..<10).map { _ in Held() }
        for index in 0..<10 {
            let key = ThreadKey(host: Fixtures.mac, thread: "slow-\(index)")
            let thread = RiverPilotThread(id: key.thread, title: key.thread, setup: kind == .refresh ? ThreadSetup(state: "preparing", detail: "Copying") : nil)
            store.apply(.event(host: key.host, event: "river-pilot-event", payload: try JSONValue(encoding: RuntimeEvent(kind: "thread", threadId: key.thread, thread: thread))))
            socket.responder = responder
            if kind != .initial {
                store.ensureTranscript(key)
                #expect(await eventually { store.transcript(key).loaded })
            }
            let response = held[index]
            socket.responder = { frame in
                if frame["call"]?.stringValue == "transcript_page" {
                    response.store(responder(frame)!)
                    return nil
                }
                return responder(frame)
            }
            switch kind {
            case .initial:
                store.ensureTranscript(key)
            case .refresh:
                var ready = thread
                ready.setup = nil
                store.apply(.event(host: key.host, event: "river-pilot-event", payload: try JSONValue(encoding: RuntimeEvent(kind: "thread", threadId: key.thread, thread: ready))))
            case .earlier:
                store.loadEarlier(key)
            }
            #expect(await eventually { response.frame != nil })
            #expect(store.transcript(key).loading)
            store.releaseTranscript(key)
            #expect(store.transcripts.count <= 8)
        }
        #expect(store.transcripts.count == 8)
        #expect(store.transcripts.values.allSatisfy { $0.loading })
        let evicted = ThreadKey(host: Fixtures.mac, thread: "slow-0")
        #expect(store.transcripts[evicted] == nil)
        socket.deliver(try #require(held[0].frame))
        let barrier = RuntimeEvent(kind: "thread", threadId: evicted.thread, thread: RiverPilotThread(id: evicted.thread, title: "After evicted reply"))
        socket.deliver(["type": "event", "host": .string(evicted.host), "event": "river-pilot-event", "payload": try JSONValue(encoding: barrier)])
        #expect(await eventually { store.host(evicted.host)?.thread(evicted.thread)?.title == "After evicted reply" })
        #expect(store.transcripts[evicted] == nil)
        socket.responder = responder
        store.ensureTranscript(evicted)
        #expect(await eventually { store.transcript(evicted).loaded && !store.transcript(evicted).loading })
        #expect(Self.pageCalls(socket) == (kind == .initial ? 11 : 21))
    }

    @Test func evictingARefreshWaitingForItsSecondPageReleasesTheStagedPayload() async throws {
        let payloadBytes = 4 * 1_024 * 1_024
        let initialItems = [
            Item(id: "old", seq: 1, threadId: Fixtures.ship, kind: .user, text: "Old prompt", state: .complete),
            Item(id: "recent", seq: 1_000, threadId: Fixtures.ship, kind: .user, text: "Recent prompt", state: .complete),
        ]
        let initial = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: initialItems, before: nil))
        var snapshot = try Fixtures.json("result_snapshot.json")["result"]!.decode(Snapshot.self)
        snapshot.items = []
        let snapshotJSON = try JSONValue(encoding: snapshot)
        let responder = FakeHost.responder()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": snapshotJSON]
            }
            if frame["call"]?.stringValue == "transcript_page" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": initial]
            }
            return responder(frame)
        })
        defer { store.stop() }
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        try #require(await eventually { store.host(key.host)?.syncGeneration == 1 })
        store.ensureTranscript(key)
        try #require(await eventually { store.transcript(key).loaded })
        store.setTranscriptAnchor(key, entryID: "old")
        let held = Held()
        socket.responder = { frame in
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": snapshotJSON]
            }
            if frame["call"]?.stringValue == "transcript_page" {
                if frame["args"]?["before"] != nil {
                    held.store(frame)
                    return nil
                }
                let thread = frame["args"]!["threadId"]!
                let page: JSONValue = [
                    "threadId": thread, "before": 1_000,
                    "items": [["id": "staged", "seq": 1_000, "threadId": thread, "kind": "assistant", "state": "complete", "text": .string(String(repeating: "x", count: payloadBytes))]],
                ]
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": page]
            }
            return responder(frame)
        }
        store.resync(host: key.host)
        try #require(await eventually { held.frame != nil })
        let load = try #require(store.loads[key])
        #expect(load.stagedItems.count == 1)
        #expect(load.stagedItems.first?.text.utf8.count == payloadBytes)
        #expect(load.stagedBytes > payloadBytes)
        #expect(store.transcript(key).items == initialItems)
        store.releaseTranscript(key)
        #expect(store.loads[key] === load)
        let newer = ThreadKey(host: key.host, thread: "newer-cache")
        let thread = RiverPilotThread(id: newer.thread, title: newer.thread)
        store.apply(.event(host: newer.host, event: "river-pilot-event", payload: try JSONValue(encoding: RuntimeEvent(kind: "thread", threadId: newer.thread, thread: thread))))
        store.ensureTranscript(newer)
        try #require(await eventually { store.transcript(newer).loaded })
        store.releaseTranscript(newer)
        #expect(store.transcripts.count == 1)
        #expect(store.transcripts[key] == nil)
        #expect(store.transcripts[newer]?.loaded == true)
        #expect(store.loads[key] == nil)
        #expect(load.task?.isCancelled == true)
        #expect(load.stagedItems.isEmpty)
        #expect(load.stagedBytes == 0)
        let request = try #require(held.frame)
        socket.deliver(["type": "result", "host": request["host"]!, "id": request["id"]!, "result": initial])
        let barrier = RiverPilotThread(id: key.thread, title: "After evicted page")
        socket.deliver(["type": "event", "host": .string(key.host), "event": "river-pilot-event", "payload": try JSONValue(encoding: RuntimeEvent(kind: "thread", threadId: key.thread, thread: barrier))])
        try #require(await eventually { store.host(key.host)?.thread(key.thread)?.title == barrier.title })
        #expect(store.transcripts[key] == nil)
        #expect(load.stagedItems.isEmpty)
        #expect(load.stagedBytes == 0)
    }

    @Test func bufferedEventsCountAgainstTheInactiveCacheBudgetEvenWhenTheyDoNotChangeItems() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let held = Held()
        socket.responder = { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                held.store(frame)
                return nil
            }
            return FakeHost.responder()(frame)
        }
        store.resync(host: key.host)
        #expect(await eventually { held.frame != nil })
        store.releaseTranscript(key)
        let current = try #require(store.transcript(key).items.first { $0.id == "a1" })
        var stale = current
        stale.state = .running
        stale.text = String(repeating: "x", count: 8 * 1_024 * 1_024)
        let event = RuntimeEvent(kind: "item", threadId: key.thread, item: stale)
        #expect(TranscriptReducer.apply([current], event: event) == [current])
        store.apply(.event(host: key.host, event: "river-pilot-event", payload: try JSONValue(encoding: event)))
        #expect(store.transcripts[key] == nil)
    }

    @Test(arguments: [false, true])
    func oversizedInactiveTranscriptIsEvictedWithoutDiscardingPendingSends(loading: Bool) async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        let item = Item(id: "large", seq: 100, threadId: key.thread, kind: .tool, text: "", state: .complete,
                        tool: ToolCall(name: "bash", arguments: [:], output: String(repeating: "x", count: 8 * 1_024 * 1_024)))
        store.apply(.event(host: key.host, event: "river-pilot-event", payload: try JSONValue(encoding: RuntimeEvent(kind: "item", threadId: key.thread, item: item))))
        if loading {
            let held = Held()
            socket.responder = { frame in
                if frame["call"]?.stringValue == "transcript_page" {
                    held.store(frame)
                    return nil
                }
                return FakeHost.responder()(frame)
            }
            store.resync(host: key.host)
            #expect(await eventually { held.frame != nil })
            #expect(store.transcript(key).loading)
        }
        store.send(host: key.host, threadId: key.thread, prompt: "draft", request: "pending-cache-test")
        #expect(store.transcript(key).loaded)
        store.releaseTranscript(key)
        #expect(!store.transcript(key).loaded)
        #expect(store.pending[key]?.first?.id == "pending-cache-test")
    }

    @Test func cachedStateAccessLatencyIsIndependentOfADelayedRefresh() async throws {
        let responder = FakeHost.responder()
        let items = (0..<1_000).map { index in
            Item(id: "history-\(index)", seq: index + 1, threadId: Fixtures.ship,
                 kind: index.isMultiple(of: 100) ? .user : .reasoning,
                 text: String(repeating: "fixture ", count: 128), state: .complete)
        }
        let page = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: items, before: nil))
        let coldPage = Held()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                coldPage.store(["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": page])
                return nil
            }
            return responder(frame)
        })
        defer { store.stop() }
        try #require(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        let coldStart = ContinuousClock.now
        store.ensureTranscript(key)
        let coldFeedback = coldStart.duration(to: .now)
        #expect(store.transcript(key).loading)
        try #require(await eventually { coldPage.frame != nil })
        try await Task.sleep(for: .milliseconds(120))
        socket.deliver(try #require(coldPage.frame))
        try #require(await eventually { store.transcript(key).loaded })
        let coldLoaded = coldStart.duration(to: .now)
        var samples: [Double] = []
        for _ in 0..<50 {
            store.releaseTranscript(key)
            let start = ContinuousClock.now
            store.ensureTranscript(key)
            let cached = store.transcript(key)
            let elapsed = start.duration(to: .now)
            samples.append(Self.milliseconds(elapsed))
            try #require(cached.loaded && cached.items.count == 1_001)
            try #require(cached.entries.count == 20)
        }
        try #require(Self.pageCalls(socket) == 1)
        let held = Held()
        socket.responder = { frame in
            if frame["call"]?.stringValue == "transcript_page" {
                held.store(frame)
                return nil
            }
            return responder(frame)
        }
        store.resync(host: key.host)
        try #require(await eventually { held.frame != nil })
        let staleStart = ContinuousClock.now
        store.ensureTranscript(key)
        let stale = store.transcript(key)
        let staleAccess = staleStart.duration(to: .now)
        try #require(stale.loaded && stale.loading && stale.items.count == 1_001)
        samples.sort()
        let median = samples[samples.count / 2]
        let p95 = samples[samples.count * 95 / 100]
        print("TRANSCRIPT_TIMING cached_state_ms median=\(median) p95=\(p95) samples=\(samples.count) items=\(stale.items.count) page_calls=\(Self.pageCalls(socket)) cold_feedback_ms=\(Self.milliseconds(coldFeedback)) cold_loaded_ms=\(Self.milliseconds(coldLoaded)) fake_delay_ms=120 stale_access_ms=\(Self.milliseconds(staleAccess)) ui_paint=unmeasured")
        #expect(p95 < 16)
    }

    private static func milliseconds(_ duration: Duration) -> Double {
        Double(duration.components.seconds) * 1_000 + Double(duration.components.attoseconds) / 1_000_000_000_000_000
    }

    @Test(arguments: [false, true])
    func latestPagesRetainSnapshotMetadataOutsideTheirHistoryWindow(refresh: Bool) async throws {
        let metadata = [
            Item(id: "alert", seq: 1, threadId: Fixtures.ship, kind: .system, text: "Alert", state: .pending),
            Item(id: "long-tool", seq: 2, threadId: Fixtures.ship, kind: .tool, text: "", state: .running),
            Item(id: "question", seq: 3, threadId: Fixtures.ship, kind: .question, text: "Question", state: .pending),
            Item(id: "approval", seq: 4, threadId: Fixtures.ship, kind: .approval, text: "Approval", state: .pending),
        ]
        let otherThread = Item(id: "other-alert", seq: 5, threadId: Fixtures.janitor, kind: .system, text: "Other", state: .pending)
        let items = (201...300).map { (seq: Int) in
            Item(id: "item-\(seq)", seq: seq, threadId: Fixtures.ship, kind: .assistant, text: "History", state: .complete)
        }
        let page = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: items, before: 201))
        let snapshotItems = try JSONValue(encoding: metadata + [otherThread])
        let responder = FakeHost.responder()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            guard var response = responder(frame)?.objectValue else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                var snapshot = response["result"]!.objectValue!
                snapshot["items"] = snapshotItems
                response["result"] = .object(snapshot)
            } else if frame["call"]?.stringValue == "transcript_page" {
                response["result"] = page
            }
            return .object(response)
        })
        defer { store.stop() }
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        #expect(store.transcript(key).items == metadata)
        try #require(await eventually { store.transcript(key).loaded })
        if refresh {
            store.resync(host: key.host)
            try #require(await eventually { store.transcript(key).generation == 2 })
        }
        #expect(store.transcript(key).items == metadata + items)
        #expect(store.transcript(key).before == 201)
        #expect(Self.pageCalls(socket) == (refresh ? 2 : 1))
        #expect(store.transcript(key).entries.contains { entry in
            if case .work(_, let ids, _) = entry { return ids.contains("long-tool") }
            return false
        })
        #expect(store.transcript(key).entries.contains(.item(metadata[0])))
    }

    @Test(arguments: [false, true])
    func reconnectReconcilesMutableItemsAndLoadsAnsweredRelatedQuestions(inactive: Bool) async throws {
        let tool = Item(id: "old-tool", seq: 2, threadId: Fixtures.ship, kind: .tool, text: "", state: .running,
                        tool: ToolCall(name: "search", arguments: [:], output: nil))
        let alert = Item(id: "old-alert", seq: 3, threadId: Fixtures.ship, kind: .system, text: "Alert", state: .complete)
        let question = Item(id: "old-question", seq: 4, threadId: Fixtures.ship, kind: .question, text: "Choose", state: .pending,
                            request: ItemRequest(id: "request", question: true, questions: [
                                Question(id: "choice", question: "Choose", options: nil, multiple: nil, answer: nil),
                            ], dismissed: nil))
        let approval = Item(id: "old-approval", seq: 5, threadId: Fixtures.ship, kind: .approval, text: "Approve", state: .pending)
        let metadata = [tool, alert, question, approval]
        let prompt = Item(id: "old-prompt", seq: 1, threadId: Fixtures.ship, kind: .user, text: "Earlier prompt", state: .complete)
        let knownAnswer = Item(id: "known-answer", seq: 6, threadId: Fixtures.ship, kind: .question, text: "Earlier choice", state: .resolved,
                               request: ItemRequest(id: "known-request", question: true, questions: [
                                   Question(id: "known-choice", question: "Earlier choice", options: nil, multiple: nil, answer: Answer(text: "Known answer")),
                               ], dismissed: nil))
        let knownTool = Item(id: "known-tool", seq: 7, threadId: Fixtures.ship, kind: .tool, text: "Completed work", state: .complete)
        let knownAlert = Item(id: "known-alert", seq: 8, threadId: Fixtures.ship, kind: .system, text: "Dismissed alert", state: .resolved)
        let knownHistory = [knownAnswer, knownTool, knownAlert]
        let streaming = [
            Item(id: "streaming-assistant", seq: 9, threadId: Fixtures.ship, kind: .assistant, text: "Partial", state: .running),
            Item(id: "streaming-reasoning", seq: 10, threadId: Fixtures.ship, kind: .reasoning, text: "Partial", state: .running),
        ]
        let latest = (201...300).map { (seq: Int) in
            Item(id: "recent-\(seq)", seq: seq, threadId: Fixtures.ship, kind: .assistant, text: "Recent work", state: .complete)
        }
        let initialPage = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: latest, before: 201))
        let initialHistory = try JSONValue(encoding: TranscriptPage(threadId: Fixtures.ship, items: [prompt] + metadata + knownHistory + streaming, before: nil))
        var snapshot = try Fixtures.json("result_snapshot.json")["result"]!.decode(Snapshot.self)
        snapshot.items = metadata
        snapshot.alerts = [Fixtures.ship: 1]
        let initialSnapshot = try JSONValue(encoding: snapshot)
        let responder = FakeHost.responder()
        let (store, first, opener) = try await connectedStore(responder: { frame in
            guard frame["host"]?.stringValue == Fixtures.mac else { return responder(frame) }
            if frame["call"]?.stringValue == "snapshot" {
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": initialSnapshot]
            }
            if frame["call"]?.stringValue == "transcript_page" {
                let page = frame["args"]?["before"] == nil ? initialPage : initialHistory
                return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": page]
            }
            return responder(frame)
        })
        defer { store.stop() }
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        try #require(await eventually { store.host(key.host)?.syncGeneration == 1 })
        store.ensureTranscript(key)
        try #require(await eventually { store.transcript(key).loaded })
        store.loadEarlier(key)
        try #require(await eventually { !store.transcript(key).loading && store.transcript(key).before == nil })
        let cached = store.transcript(key).items
        #expect(cached == [prompt] + metadata + knownHistory + streaming + latest)
        if inactive { store.releaseTranscript(key) }

        var completedTool = tool
        completedTool.state = .complete
        completedTool.tool?.output = "Finished while disconnected"
        var resolvedAlert = alert
        resolvedAlert.state = .resolved
        var answeredQuestion = question
        answeredQuestion.state = .resolved
        answeredQuestion.request?.questions = [
            Question(id: "choice", question: "Choose", options: nil, multiple: nil, answer: Answer(text: "Remote answer")),
        ]
        var resolvedApproval = approval
        resolvedApproval.state = .resolved
        let answer = Item(id: "answer", seq: 300, threadId: key.thread, kind: .user, text: "Remote answer", state: .complete, answerTo: question.id)
        let refreshedItems = Array(latest.dropLast()) + [answer]
        let refreshedPage = try JSONValue(encoding: TranscriptPage(threadId: key.thread, items: refreshedItems, related: [answeredQuestion], before: 201))
        let completedStreams = streaming.map { item in
            var completed = item
            completed.state = .complete
            completed.text = "Completed while disconnected"
            return completed
        }
        let refreshedHistory = try JSONValue(encoding: TranscriptPage(threadId: key.thread, items: [prompt, completedTool, resolvedAlert, answeredQuestion, resolvedApproval] + knownHistory + completedStreams, before: nil))
        snapshot.items = []
        snapshot.alerts = [:]
        let refreshedSnapshot = try JSONValue(encoding: snapshot)
        let heldSnapshot = Held()
        let heldPage = Held()
        let second = ScriptedSocket()
        second.responder = { frame in
            guard frame["host"]?.stringValue == Fixtures.mac else { return responder(frame) }
            if frame["call"]?.stringValue == "snapshot" {
                heldSnapshot.store(["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": refreshedSnapshot])
                return nil
            }
            if frame["call"]?.stringValue == "transcript_page" {
                if frame["args"]?["before"] != nil {
                    return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": refreshedHistory]
                }
                heldPage.store(["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": refreshedPage])
                return nil
            }
            return responder(frame)
        }
        opener.enqueue(second)
        first.drop()
        second.deliver(FakeHost.hostsFrame)
        try #require(await eventually { heldSnapshot.frame != nil })
        #expect(store.transcript(key).loaded)
        #expect(store.transcript(key).items == cached)
        second.deliver(try #require(heldSnapshot.frame))
        try #require(await eventually { store.host(key.host)?.syncGeneration == 2 })
        if inactive { store.ensureTranscript(key) }
        try #require(await eventually { heldPage.frame != nil })
        let refreshing = store.transcript(key)
        #expect(refreshing.loaded && refreshing.loading)
        #expect(refreshing.items == cached)
        second.deliver(try #require(heldPage.frame))
        try #require(await eventually { store.transcript(key).generation == 2 && !store.transcript(key).loading })
        let refreshed = store.transcript(key)
        #expect(refreshed.loaded)
        #expect(refreshed.items == [answeredQuestion] + refreshedItems)
        #expect(refreshed.before == 201)
        #expect(refreshed.items.first { $0.id == question.id }?.request?.questions?.first?.answer == Answer(text: "Remote answer"))
        store.loadEarlier(key)
        try #require(await eventually { !store.transcript(key).loading && store.transcript(key).before == nil })
        #expect(store.transcript(key).items == [prompt, completedTool, resolvedAlert, answeredQuestion, resolvedApproval] + knownHistory + completedStreams + refreshedItems)
        #expect(Self.pageCalls(first) == 2)
        #expect(Self.pageCalls(second) == 2)
    }

    @Test(arguments: [false, true])
    func snapshotRetryRecoversInitialAndCachedThreads(cached: Bool) async throws {
        let (store, socket, _) = try await connectedStore(responder: FakeHost.responder(failing: cached ? [] : ["snapshot"]))
        defer { store.stop() }
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        if cached {
            try #require(await eventually { store.host(key.host)?.syncGeneration == 1 })
            store.ensureTranscript(key)
            try #require(await eventually { store.transcript(key).loaded })
            socket.responder = FakeHost.responder(failing: ["snapshot"])
            store.resync(host: key.host)
        } else {
            store.ensureTranscript(key)
        }
        try #require(await eventually { store.host(key.host)?.error != nil })
        let original = store.transcript(key).items
        let snapshots = socket.sentFrames.filter { $0["call"]?.stringValue == "snapshot" && $0["host"]?.stringValue == key.host }.count
        let heldSnapshot = Held()
        let heldPage = Held()
        let responder = FakeHost.responder()
        socket.responder = { frame in
            guard let response = responder(frame) else { return nil }
            guard frame["host"]?.stringValue == key.host else { return response }
            if frame["call"]?.stringValue == "snapshot" {
                heldSnapshot.store(response)
                return nil
            }
            if frame["call"]?.stringValue == "transcript_page" {
                heldPage.store(response)
                return nil
            }
            return response
        }
        store.resync(host: key.host)
        #expect(store.host(key.host)?.error == nil)
        #expect(store.transcript(key).items == original)
        #expect(store.transcript(key).loaded == cached)
        try #require(await eventually { heldSnapshot.frame != nil })
        #expect(socket.sentFrames.filter { $0["call"]?.stringValue == "snapshot" && $0["host"]?.stringValue == key.host }.count == snapshots + 1)
        socket.deliver(try #require(heldSnapshot.frame))
        try #require(await eventually { heldPage.frame != nil })
        #expect(store.transcript(key).loading)
        #expect(store.transcript(key).loaded == cached)
        if cached { #expect(store.transcript(key).items == original) }
        socket.deliver(try #require(heldPage.frame))
        try #require(await eventually { store.transcript(key).generation == (cached ? 2 : 1) })
        #expect(store.transcript(key).loaded)
        #expect(!store.transcript(key).loading)
        #expect(store.host(key.host)?.error == nil)
        #expect(store.transcript(key).items.map(\.id) == ["u1", "r1", "t1", "a1", "t2"])
    }

    @Test func sidebarMetadataIsReadableAndStaysDeletedAcrossUpdatesAndResync() async throws {
        let (store, socket, _) = try await connectedStore()
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        let replica = RiverPilotThread(id: "replica", title: "Replica", position: 10)
        let row = SidebarThread(thread: replica, host: "peer")
        func batch(_ updates: [SidebarUpdate]) throws -> JSONValue {
            ["type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-event",
             "payload": try JSONValue(encoding: RuntimeEvent(kind: "sidebar", threadId: "", sidebar: updates))]
        }
        socket.deliver(try batch([SidebarUpdate(id: replica.id, thread: row)]))
        #expect(await eventually { store.host(Fixtures.mac)?.thread(replica.id)?.title == replica.title })
        #expect(store.host(Fixtures.mac)?.snapshot?.threads.contains { $0.id == replica.id } == false)
        socket.deliver(try batch([SidebarUpdate(id: replica.id, deleted: true)]))
        #expect(await eventually { store.host(Fixtures.mac)?.thread(replica.id) == nil })
        socket.deliver(try batch([SidebarUpdate(id: replica.id, thread: row)]))
        let generation = store.host(Fixtures.mac)!.syncGeneration
        let encoded = try JSONValue(encoding: row)
        socket.responder = { call in
            guard var response = FakeHost.responder()(call)?.objectValue else { return nil }
            if call["call"]?.stringValue == "snapshot", var result = response["result"]?.objectValue {
                result["sidebarThreads"] = .array((result["sidebarThreads"]?.arrayValue ?? []) + [encoded])
                response["result"] = .object(result)
            }
            return .object(response)
        }
        store.resync(host: Fixtures.mac)
        #expect(await eventually { store.host(Fixtures.mac)!.syncGeneration > generation })
        #expect(store.host(Fixtures.mac)?.thread(replica.id) == nil)
    }

    @Test func bufferedSidebarUpdatesCannotResurrectAGlobalTombstone() async throws {
        let vm = "7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f"
        let held = Held()
        let (store, socket, _) = try await connectedStore(responder: { frame in
            if frame["call"]?.stringValue == "snapshot", frame["host"]?.stringValue == vm {
                held.store(FakeHost.responder()(frame)!)
                return nil
            }
            return FakeHost.responder()(frame)
        })
        defer { store.stop() }
        #expect(await eventually { held.frame != nil && store.host(Fixtures.mac)?.snapshot != nil })
        let row = try #require(store.host(Fixtures.mac)?.snapshot?.sidebarThreads?.first { $0.id == Fixtures.ship })
        socket.deliver([
            "type":"event", "host":.string(vm), "event":"river-pilot-event",
            "payload": try JSONValue(encoding: RuntimeEvent(kind: "sidebar", threadId: "", sidebar: [SidebarUpdate(id: row.id, thread: row)])),
        ])
        socket.deliver([
            "type":"event", "host":.string(Fixtures.mac), "event":"river-pilot-event",
            "payload":["kind":"threadDeleted", "threadId":.string(Fixtures.ship), "deleted":true],
        ])
        #expect(await eventually { store.host(Fixtures.mac)?.thread(Fixtures.ship) == nil })
        socket.deliver(held.frame!)
        #expect(await eventually { store.host(vm)?.snapshot != nil })
        #expect(store.host(vm)?.thread(Fixtures.ship) == nil)
        #expect(store.host(vm)?.snapshot?.sidebarThreads?.contains { $0.id == Fixtures.ship } == false)
    }

    @Test(arguments: [false, true])
    func globalDeletionClearsOfflineOwnerAndDelayedState(sidebarTombstone: Bool) async throws {
        let vm = "7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f"
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        let replicaKey = ThreadKey(host: vm, thread: Fixtures.ship)
        var snapshot = try Fixtures.snapshot()
        var question = try #require(snapshot.items.first { $0.kind == .question })
        question.threadId = Fixtures.ship
        snapshot.items.append(question)
        snapshot.alerts[Fixtures.ship] = 1
        snapshot.outstandingRequests = [
            OutstandingRequest(id: "caller", callerId: Fixtures.ship, threadId: Fixtures.review, state: "running", summary: ""),
            OutstandingRequest(id: "target", callerId: Fixtures.review, threadId: Fixtures.ship, state: "running", summary: ""),
            OutstandingRequest(id: "unrelated", callerId: Fixtures.review, threadId: Fixtures.janitor, state: "running", summary: ""),
        ]
        let ownerSnapshot = try JSONValue(encoding: snapshot)
        var replica = snapshot
        replica.threads.removeAll { $0.id == Fixtures.ship }
        replica.items.removeAll { $0.threadId == Fixtures.ship }
        replica.queued.removeAll { $0.threadId == Fixtures.ship }
        replica.alerts[Fixtures.ship] = nil
        let replicaSnapshot = try JSONValue(encoding: replica)
        var page = try Fixtures.transcriptPage()
        page.before = 1
        page.items.append(question)
        let encodedPage = try JSONValue(encoding: page)
        let responder: @Sendable (JSONValue) -> JSONValue? = { frame in
            guard var reply = FakeHost.responder()(frame)?.objectValue else { return nil }
            if frame["call"]?.stringValue == "snapshot" {
                reply["result"] = frame["host"]?.stringValue == Fixtures.mac ? ownerSnapshot : replicaSnapshot
            } else if frame["call"]?.stringValue == "transcript_page" {
                reply["result"] = encodedPage
            }
            return .object(reply)
        }
        let (store, socket, _) = try await connectedStore(responder: responder)
        defer { store.stop() }
        #expect(await eventually { store.hosts.allSatisfy { $0.snapshot != nil } })
        store.ensureTranscript(key)
        store.ensureTranscript(replicaKey)
        #expect(await eventually { store.transcript(key).loaded && store.transcript(replicaKey).loaded })
        #expect(QuestionInbox.rows(hosts: store.hosts).contains { $0.threadKey == key })
        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "Pending request", request: "deletion-send").value
        #expect(store.pending[key]?.count == 1)

        let earlierPage = Held()
        let delayedSnapshot = Held()
        socket.responder = { frame in
            let reply = responder(frame)
            if frame["call"]?.stringValue == "transcript_page", let reply {
                earlierPage.store(reply)
                return nil
            }
            if frame["call"]?.stringValue == "snapshot", frame["host"]?.stringValue == vm, let reply {
                delayedSnapshot.store(reply)
                return nil
            }
            return reply
        }
        store.loadEarlier(key)
        store.resync(host: vm)
        #expect(await eventually { earlierPage.frame != nil && delayedSnapshot.frame != nil })
        #expect(store.transcript(key).loaded && store.transcript(key).loading)
        let staleThread = try #require(snapshot.threads.first { $0.id == Fixtures.ship })
        let staleSidebar = try #require(snapshot.sidebarThreads?.first { $0.id == Fixtures.ship })
        let staleEvents = [
            RuntimeEvent(kind: "thread", threadId: Fixtures.ship, items: [question], thread: staleThread, outstandingRequests: snapshot.outstandingRequests),
            RuntimeEvent(kind: "item", threadId: Fixtures.ship, item: Item(id: "stale-alert", threadId: Fixtures.ship, kind: .system, text: "Alert", state: .complete)),
            RuntimeEvent(kind: "queue", threadId: Fixtures.ship, queued: snapshot.queued.filter { $0.threadId == Fixtures.ship }),
            RuntimeEvent(kind: "sidebar", threadId: "", sidebar: [SidebarUpdate(id: Fixtures.ship, thread: staleSidebar)]),
        ]
        for event in staleEvents {
            store.apply(.event(host: vm, event: "river-pilot-event", payload: try JSONValue(encoding: event)))
        }
        store.apply(.hosts(try Fixtures.hosts().filter { $0.id == vm }))
        #expect(store.host(Fixtures.mac)?.online == false)
        let ownerGeneration = try #require(store.host(Fixtures.mac)?.syncGeneration)
        let displayGeneration = try #require(store.host(vm)?.syncGeneration)
        let deletion = sidebarTombstone
            ? RuntimeEvent(kind: "sidebar", threadId: "", sidebar: [SidebarUpdate(id: Fixtures.ship, deleted: true)])
            : RuntimeEvent(kind: "threadDeleted", threadId: Fixtures.ship, deleted: true)
        store.apply(.event(host: vm, event: "river-pilot-event", payload: try JSONValue(encoding: deletion)))
        #expect(store.isDeleted(Fixtures.ship))
        for host in store.hosts {
            #expect(host.thread(Fixtures.ship) == nil)
            #expect(host.snapshot?.items.contains { $0.threadId == Fixtures.ship } == false)
            #expect(host.snapshot?.queued.contains { $0.threadId == Fixtures.ship } == false)
            #expect(host.snapshot?.alerts[Fixtures.ship] == nil)
            #expect(host.snapshot?.outstandingRequests?.map(\.id) == ["unrelated"])
        }
        #expect(store.transcripts[key] == nil && store.transcripts[replicaKey] == nil)
        #expect(store.pending[key] == nil)
        #expect(!QuestionInbox.rows(hosts: store.hosts).contains { $0.item.threadId == Fixtures.ship })
        #expect(QuestionInbox.rows(hosts: store.hosts).contains { $0.item.threadId == Fixtures.review })

        let pageCalls = Self.pageCalls(socket)
        store.ensureTranscript(key)
        store.ensureTranscript(replicaKey)
        store.loadEarlier(key)
        socket.deliver(try #require(earlierPage.frame))
        socket.deliver(try #require(delayedSnapshot.frame))
        #expect(await eventually { store.host(vm)!.syncGeneration > displayGeneration })
        store.apply(.event(host: vm, event: "river-pilot-event", payload: try JSONValue(encoding:
            RuntimeEvent(kind: "call", threadId: Fixtures.review, outstandingRequests: snapshot.outstandingRequests))))
        #expect(store.host(Fixtures.mac)?.syncGeneration == ownerGeneration)
        #expect(store.transcripts[key] == nil && store.transcripts[replicaKey] == nil)
        #expect(store.pending[key] == nil)
        #expect(Self.pageCalls(socket) == pageCalls)
        for host in store.hosts {
            #expect(host.thread(Fixtures.ship) == nil)
            #expect(host.snapshot?.items.contains { $0.threadId == Fixtures.ship } == false)
            #expect(host.snapshot?.queued.contains { $0.threadId == Fixtures.ship } == false)
            #expect(host.snapshot?.alerts[Fixtures.ship] == nil)
            #expect(host.snapshot?.outstandingRequests?.map(\.id) == ["unrelated"])
        }
        #expect(!QuestionInbox.rows(hosts: store.hosts).contains { $0.item.threadId == Fixtures.ship })
    }

    @Test func replicaRowsUseOwnerForLiveEventsAndPendingSendEchoes() async throws {
        let vm = "7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f"
        let (store, socket, _) = try await connectedStore(responder: { call in
            guard var response = FakeHost.responder()(call)?.objectValue else { return nil }
            if call["call"]?.stringValue == "snapshot", call["host"]?.stringValue == vm,
                var result = response["result"]?.objectValue {
                result["threads"] = []
                response["result"] = .object(result)
            }
            return .object(response)
        })
        defer { store.stop() }
        #expect(await eventually { store.host(vm)?.snapshot != nil && store.host(Fixtures.mac)?.snapshot != nil })
        let sections = ThreadGrouping.byWarp(hosts: store.hosts, orderingHost: vm)
        let row = try #require(sections.flatMap(\.rows).first { $0.thread.id == Fixtures.ship })
        #expect(row.hostId == Fixtures.mac)
        #expect(sections.first?.hostId == vm)
        let key = ThreadKey(host: row.hostId, thread: row.thread.id)
        store.ensureTranscript(key)
        #expect(await eventually { store.transcript(key).loaded })
        await store.send(host: row.hostId, threadId: row.thread.id, prompt: "A new request", request: "sidebar-send").value
        #expect(store.pending[key]?.count == 1)
        let echo = Item(id: "sidebar-send", seq: 50, threadId: Fixtures.ship, kind: .user, text: "A new request", state: .complete)
        let reply = Item(id: "sidebar-reply", seq: 51, threadId: Fixtures.ship, kind: .assistant, text: "Response", state: .complete)
        for item in [echo, reply] {
            socket.deliver([
                "type":"event", "host":.string(Fixtures.mac), "event":"river-pilot-event",
                "payload":try JSONValue(encoding: RuntimeEvent(kind: "item", threadId: Fixtures.ship, item: item)),
            ])
        }
        #expect(await eventually { store.transcript(key).items.contains { $0.id == reply.id } && store.pending[key] == nil })
        #expect(socket.sentFrames.filter { ["transcript_page", "act"].contains($0["call"]?.stringValue ?? "") }.allSatisfy { $0["host"]?.stringValue == Fixtures.mac })
        let vmInfo = try #require(FakeHost.hostsFrame["hosts"]?.arrayValue?.first { $0["id"]?.stringValue == vm })
        socket.deliver(["type":"hosts", "hosts":[vmInfo]])
        #expect(await eventually { store.host(Fixtures.mac)?.online == false })
        let offlineRow = try #require(ThreadGrouping.byWarp(hosts: store.hosts, orderingHost: vm).flatMap(\.rows).first { $0.thread.id == Fixtures.ship })
        #expect(offlineRow.hostId == Fixtures.mac)
        #expect(!offlineRow.hostOnline)
    }

    @Test func oldHostSidebarRemainsReadableWithoutMutatingCalls() async throws {
        let (store, socket, _) = try await connectedStore(responder: { call in
            guard var response = FakeHost.responder()(call)?.objectValue else { return nil }
            if call["call"]?.stringValue == "snapshot", var result = response["result"]?.objectValue {
                result["capabilities"] = nil
                result["sidebarThreads"] = nil
                response["result"] = .object(result)
            }
            return .object(response)
        })
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        #expect(!socket.sentFrames.contains { $0["call"]?.stringValue == "act" })
        #expect(!ThreadGrouping.byWarp(hosts: store.hosts).isEmpty)
    }

    @Test func coldSnapshotFailuresCanRetryWithoutLosingDiagnostics() async throws {
        let (store, socket, _) = try await connectedStore(responder: FakeHost.responder(failing: ["snapshot"]))
        defer { store.stop() }
        #expect(await eventually { store.host(Fixtures.mac)?.error != nil })
        #expect(store.host(Fixtures.mac)?.snapshot == nil)
        #expect(store.host(Fixtures.mac)?.error?.contains("Could not load threads") == true)
        socket.responder = FakeHost.responder()
        store.resync(host: Fixtures.mac)
        #expect(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        #expect(store.host(Fixtures.mac)?.error == nil)
    }

    @Test func snapshotFailuresSurfaceOnTheHost() async throws {
        let (store, _, _) = try await connectedStore(responder: FakeHost.responder(failing: ["snapshot"]))
        #expect(await eventually { store.host(Fixtures.mac)?.error != nil })
        #expect(store.host(Fixtures.mac)?.error?.contains("Could not load threads") == true)
        store.stop()
    }

    @Test func aSendDuringForegroundResyncQueuesInsteadOfSteering() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let outbox = Outbox(file: root.appendingPathComponent("river-pilot-outbox.json"))
        let held = Held()
        let host = FakeHost.responder()
        let (store, socket, _) = try await connectedStore(outbox: outbox) { frame in
            if frame["call"]?.stringValue == "snapshot",
               frame["host"]?.stringValue == Fixtures.mac {
                held.store(frame)
                return nil
            }
            return host(frame)
        }
        defer { store.stop() }

        try #require(await eventually { held.frame != nil })
        socket.deliver(host(held.frame!)!)
        try #require(await eventually { store.host(Fixtures.mac)?.snapshot != nil })
        #expect(store.isSynced(host: Fixtures.mac))

        store.resync(host: Fixtures.mac)
        #expect(!store.isSynced(host: Fixtures.mac), "resync clears ready")

        await store.send(host: Fixtures.mac, threadId: Fixtures.ship, prompt: "during resync", request: "resync-send-1").value
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        #expect(store.pending[key]?.first?.id == "resync-send-1")
        #expect(store.pending[key]?.first?.command != nil, "queued via outbox command, not bare steer")
        let steerCalls = socket.sentFrames.filter {
            $0["call"]?.stringValue == "act" && $0["args"]?["action"]?["request"]?.stringValue == "resync-send-1"
        }
        #expect(steerCalls.isEmpty, "a send during resync must not go bare; it queues via command")
    }

    @Test func observedSliceIsolatesCaptainThreadFromConcurrentSiblingWorkerChurn() async throws {
        let (store, _, _) = try await connectedStore()
        defer { store.stop() }
        try #require(await eventually { store.host(Fixtures.mac)?.snapshot != nil })

        let captainKey = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        let workerKey = ThreadKey(host: Fixtures.mac, thread: Fixtures.review)
        store.ensureTranscript(captainKey)
        try #require(await eventually { store.transcript(captainKey).loaded })

        let slice = store.observedSlice(for: captainKey)
        let initialHostRev = slice.hostThreadRevision
        let initialTranscriptRev = slice.transcript.revision

        // Sibling worker emits running tool, telemetry, streaming text, and completed tool output:
        // captain slice must not wake on any of them, while snapshot running-tool cleanup still applies.
        let runningWorkerTool = Item(
            id: "worker-tool-1", seq: 500, threadId: workerKey.thread, kind: .tool, text: "", state: .running,
            tool: ToolCall(name: "bash", arguments: ["command": "cargo test"], output: nil))
        store.apply(.event(
            host: Fixtures.mac, event: "river-pilot-event",
            payload: try JSONValue(encoding: RuntimeEvent(kind: "item", threadId: workerKey.thread, item: runningWorkerTool))))
        #expect(store.host(Fixtures.mac)?.snapshot?.items.contains { $0.id == "worker-tool-1" } == true)

        store.apply(.event(
            host: Fixtures.mac, event: "river-pilot-event",
            payload: ["kind": "tools", "threadId": .string(workerKey.thread), "running": ["worker-tool-1"], "waiting": false]))
        store.apply(.event(
            host: Fixtures.mac, event: "river-pilot-event",
            payload: ["kind": "modelItem", "threadId": .string(workerKey.thread)]))
        store.apply(.event(
            host: Fixtures.mac, event: "river-pilot-event",
            payload: ["kind": "item", "threadId": .string(workerKey.thread), "item": [
                "id": "worker-reply", "seq": 501, "threadId": .string(workerKey.thread),
                "kind": "assistant", "state": "running", "text": .string(String(repeating: "delta ", count: 200)),
            ]]))
        store.apply(.event(
            host: Fixtures.mac, event: "river-pilot-event",
            payload: ["kind": "item", "threadId": .string(workerKey.thread), "item": [
                "id": "worker-tool-1", "seq": 500, "threadId": .string(workerKey.thread),
                "kind": "tool", "state": "complete", "text": "",
                "tool": ["name": "bash", "arguments": [:], "output": .string(String(repeating: "log\n", count: 4_000))],
            ]]))

        #expect(store.host(Fixtures.mac)?.snapshot?.items.contains { $0.id == "worker-tool-1" } == false)
        #expect(slice.hostThreadRevision == initialHostRev)
        #expect(slice.transcript.revision == initialTranscriptRev)

        // An event on the captain thread itself that changes its status immediately updates `slice`.
        let nextStatus: ThreadStatus = store.host(Fixtures.mac)?.thread(captainKey.thread)?.status == .running ? .idle : .running
        store.apply(.event(
            host: Fixtures.mac, event: "river-pilot-event",
            payload: try JSONValue(encoding: RuntimeEvent(kind: "status", threadId: captainKey.thread, status: nextStatus))))
        #expect(slice.hostThreadRevision != initialHostRev)
    }

    @Test func scrollAnchorUpdatesKeepRenderRevisionStableUnlessShownWindowMoves() async throws {
        var state = TranscriptState()
        state.items = (1...140).map { (n: Int) in
            Item(id: "m-\(n)", seq: n, threadId: "t1", kind: .assistant, text: "Message \(n)", state: .complete)
        }
        #expect(state.shown.count == TranscriptState.window)
        let beforeRev = state.revision
        let beforeRenderRev = state.renderRevision

        // Anchoring to an entry already inside `shown` (`m-80`) records `scrollAnchor` without bumping `renderRevision`.
        state.scrollAnchor = TranscriptAnchor.capture(entryID: "m-80", items: state.items, entries: state.entries)
        #expect(state.scrollAnchor?.entryID == "m-80")
        #expect(state.revision > beforeRev)
        #expect(state.renderRevision == beforeRenderRev)

        // Anchoring above `shown` (`m-10`) widens `shown` and bumps `renderRevision`.
        state.scrollAnchor = TranscriptAnchor.capture(entryID: "m-10", items: state.items, entries: state.entries)
        #expect(state.shown.first?.id == "m-10")
        #expect(state.renderRevision > beforeRenderRev)
    }
}

final class Held: @unchecked Sendable {
    private let lock = NSLock()
    private var held: JSONValue?
    var frame: JSONValue? { lock.withLock { held } }
    func store(_ frame: JSONValue) {
        lock.withLock { held = frame }
        Changes.shared.record()
    }
}

/// The fixture host, whose transcript page also carries `copied`: the rest
/// of a fork's history, which a page read mid-copy lacked.
private func copiedHost(_ frame: JSONValue) -> JSONValue? {
    guard var response = FakeHost.responder()(frame)?.objectValue else { return nil }
    guard frame["call"]?.stringValue == "transcript_page", var result = response["result"]?.objectValue,
        let items = result["items"]?.arrayValue
    else {
        return .object(response)
    }
    let copied: JSONValue = [
        "id": "copied", "threadId": .string(Fixtures.ship), "kind": "user", "text": "copied",
        "state": "complete", "seq": 100,
    ]
    result["items"] = .array(items + [copied])
    response["result"] = .object(result)
    return .object(response)
}
