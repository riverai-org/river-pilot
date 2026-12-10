import Foundation
import Testing

@testable import RiverPilotKit

@Suite(.timeLimit(.minutes(1)))
@MainActor
struct ComposerDraftTests {
    private func connectedStore(
        outbox: Outbox? = nil,
        responder: @escaping @Sendable (JSONValue) -> JSONValue? = FakeHost.responder()
    ) async throws -> (ThreadStore, ScriptedSocket) {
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
        try #require(await eventually { store.connection == .open })
        socket.deliver(FakeHost.hostsFrame)
        try #require(await eventually { store.host(Fixtures.mac)?.syncGeneration == 1 })
        return (store, socket)
    }

    @Test func staleSessionCallbacksAfterSendCannotRestoreSentText() {
        var draft = ComposerDraft()
        let firstSession = draft.generation

        let acceptedInitial = draft.update("  check this mid-turn  ", from: firstSession)
        #expect(acceptedInitial)
        #expect(draft.text(for: firstSession) == "  check this mid-turn  ")

        let prompt = draft.takeForSend()
        #expect(prompt == "check this mid-turn")
        #expect(draft.isEmpty)
        #expect(draft.generation != firstSession)

        // Late UIKit textViewDidChange callbacks during resignFirstResponder /
        // autocorrect commit / marked-text flush / dictation teardown arrive
        // bound to the dismantled session and must be ignored.
        let rejectedExact = draft.update("check this mid-turn", from: firstSession)
        let rejectedAutocorrect = draft.update("check this mid term", from: firstSession)
        #expect(!rejectedExact)
        #expect(!rejectedAutocorrect)
        #expect(draft.isEmpty)
        #expect(draft.text(for: firstSession).isEmpty)

        // Subsequent typing in the new session works and cannot be clobbered by
        // an even-later async flush from the old session.
        let secondSession = draft.generation
        let acceptedNext = draft.update("follow-up message", from: secondSession)
        #expect(acceptedNext)
        #expect(draft.text == "follow-up message")

        let rejectedLateDictation = draft.update("late dictation flush", from: firstSession)
        #expect(!rejectedLateDictation)
        #expect(draft.text == "follow-up message")
        #expect(draft.text(for: firstSession).isEmpty)
    }

    @Test func normalEditingAndBackspacingPreserveSession() {
        var draft = ComposerDraft()
        let session = draft.generation

        let first = draft.update("hello", from: session)
        #expect(first)
        #expect(draft.generation == session)

        let second = draft.update("hello world", from: session)
        #expect(second)
        #expect(draft.generation == session)

        let clearedByBackspace = draft.update("", from: session)
        #expect(clearedByBackspace)
        #expect(draft.isEmpty)
        #expect(draft.generation == session, "backspacing to empty must not tear down the TextField or keyboard")
    }

    @Test func doubleTapAndWhitespaceOnlySendsAreIgnored() {
        var draft = ComposerDraft()
        let initial = draft.generation

        let acceptedSpaces = draft.update("   \n\t  ", from: initial)
        #expect(acceptedSpaces)
        let blankSend = draft.takeForSend()
        #expect(blankSend == nil)
        #expect(draft.generation == initial)

        let acceptedPrompt = draft.update("ship it", from: initial)
        #expect(acceptedPrompt)
        let firstSend = draft.takeForSend()
        #expect(firstSend == "ship it")
        let cleared = draft.generation
        #expect(cleared != initial)

        let duplicateSend = draft.takeForSend()
        #expect(duplicateSend == nil, "a same-frame second tap cannot send a duplicate")
        #expect(draft.generation == cleared)
    }

    @Test func clearIfUnchangedResetsSessionOnlyWhenDraftMatchesSubmitted() {
        var draft = ComposerDraft()
        let session = draft.generation
        let accepted = draft.update("  keep the flag  ", from: session)
        #expect(accepted)

        // If the user typed new text while an async question answer was in flight,
        // keep the newer text and do not disrupt the editing session.
        let edited = draft.update("keep the flag, and add a metric", from: session)
        #expect(edited)
        let clearedAfterEdit = draft.clearIfUnchanged(matchingTrimmed: "keep the flag")
        #expect(!clearedAfterEdit)
        #expect(draft.text == "keep the flag, and add a metric")
        #expect(draft.generation == session)

        // When unchanged, clear and advance generation so stale callbacks drop.
        let clearedWhenMatching = draft.clearIfUnchanged(matchingTrimmed: "keep the flag, and add a metric")
        #expect(clearedWhenMatching)
        #expect(draft.isEmpty)
        #expect(draft.generation != session)

        let rejectedStale = draft.update("keep the flag, and add a metric", from: session)
        #expect(!rejectedStale)
        #expect(draft.isEmpty)
    }

    @Test func restoreOpensFreshSessionAndRejectsEarlierCallbacks() {
        var draft = ComposerDraft()
        let s0 = draft.generation
        let accepted0 = draft.update("retry me", from: s0)
        #expect(accepted0)
        let sent = draft.takeForSend()
        #expect(sent == "retry me")
        let s1 = draft.generation

        draft.restore("retry me")
        let s2 = draft.generation
        #expect(s2 != s0 && s2 != s1)
        #expect(draft.text == "retry me")

        let rejectedS0 = draft.update("stale from s0", from: s0)
        let rejectedS1 = draft.update("stale from s1", from: s1)
        #expect(!rejectedS0)
        #expect(!rejectedS1)
        #expect(draft.text == "retry me")

        let acceptedS2 = draft.update("retry me edited", from: s2)
        #expect(acceptedS2)
        #expect(draft.text == "retry me edited")
    }

    @Test func midTurnThinkingSteerClearsDraftAndIgnoresLateWritebacksDuringStreaming() async throws {
        let (store, socket) = try await connectedStore()
        defer { store.stop() }
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        try #require(await eventually { store.transcript(key).loaded })

        // Model is actively mid-turn / thinking and streaming deltas.
        let events = try Fixtures.json("events.json").arrayValue!
        socket.deliver(events[0])
        socket.deliver([
            "type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-event",
            "payload": [
                "kind": "item", "threadId": .string(Fixtures.ship),
                "item": [
                    "id": "r-stream", "threadId": .string(Fixtures.ship), "kind": "reasoning",
                    "text": "Inspecting composer teardown...", "state": "running", "seq": 40,
                ],
            ],
        ])
        try #require(await eventually { store.transcript(key).items.contains { $0.id == "r-stream" } })
        let thread = try #require(store.host(Fixtures.mac)?.thread(Fixtures.ship))
        #expect(thread.isRunning)
        #expect(thread.sendDelivery == .steer)

        var draft = ComposerDraft()
        let sessionBeforeSend = draft.generation
        let accepted = draft.update("check the lock order too", from: sessionBeforeSend)
        #expect(accepted)

        let rawPrompt = draft.takeForSend()
        let prompt = try #require(rawPrompt)
        let task = store.send(
            host: Fixtures.mac, threadId: Fixtures.ship, prompt: prompt, request: "steer-midturn",
            delivery: thread.sendDelivery)

        // Interleave streaming deltas and stale UIKit textViewDidChange writebacks.
        socket.deliver(events[1])
        let rejectedExact = draft.update("check the lock order too", from: sessionBeforeSend)
        #expect(!rejectedExact)
        socket.deliver(events[2])
        let rejectedAutocorrect = draft.update("check the lock order to", from: sessionBeforeSend)
        #expect(!rejectedAutocorrect)
        #expect(draft.isEmpty)

        await task.value
        let sent = socket.sentFrames.last { $0["call"]?.stringValue == "act" }?["args"]?["action"]
        #expect(sent?["request"] == .string("steer-midturn"))
        #expect(sent?["prompt"] == .string("check the lock order too"))
        #expect(sent?["delivery"] == .string("steer"))

        socket.deliver([
            "type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-event",
            "payload": [
                "kind": "queue", "threadId": .string(Fixtures.ship),
                "queued": [[
                    "id": "steer-midturn", "threadId": .string(Fixtures.ship),
                    "prompt": "check the lock order too", "state": "queued", "steer": true,
                ]],
            ],
        ])
        #expect(await eventually { store.pending[key] == nil })
        #expect(draft.isEmpty)
        #expect(store.host(Fixtures.mac)?.snapshot?.queued.contains { $0.id == "steer-midturn" && $0.isSteering } == true)
    }

    @Test func idleQueuedAndFailedSendsPreserveExpectedDraftBehavior() async throws {
        let outbox = Outbox(
            file: FileManager.default.temporaryDirectory
                .appendingPathComponent(UUID().uuidString)
                .appendingPathComponent("river-pilot-outbox.json"))
        let (store, socket) = try await connectedStore(outbox: outbox)
        defer { store.stop() }
        let key = ThreadKey(host: Fixtures.mac, thread: Fixtures.ship)
        store.ensureTranscript(key)
        try #require(await eventually { store.transcript(key).loaded })

        // 1. Normal send on an idle thread clears draft and echoes cleanly.
        let events = try Fixtures.json("events.json").arrayValue!
        socket.deliver(events[10])
        try #require(await eventually { store.host(Fixtures.mac)?.thread(Fixtures.ship)?.status == .idle })
        let idleThread = try #require(store.host(Fixtures.mac)?.thread(Fixtures.ship))
        #expect(idleThread.sendDelivery == .steer)

        var draft = ComposerDraft()
        let idleSession = draft.generation
        let acceptedIdle = draft.update("idle message", from: idleSession)
        #expect(acceptedIdle)
        let rawIdlePrompt = draft.takeForSend()
        let idlePrompt = try #require(rawIdlePrompt)
        await store.send(
            host: Fixtures.mac, threadId: Fixtures.ship, prompt: idlePrompt, request: "idle-1",
            delivery: idleThread.sendDelivery).value
        let rejectedIdleStale = draft.update("idle message", from: idleSession)
        #expect(!rejectedIdleStale)
        #expect(draft.isEmpty)
        socket.deliver([
            "type": "event", "host": .string(Fixtures.mac), "event": "river-pilot-event",
            "payload": [
                "kind": "item", "threadId": .string(Fixtures.ship),
                "item": ["id": "idle-1", "threadId": .string(Fixtures.ship), "kind": "user", "text": "idle message", "state": "complete", "seq": 60],
            ],
        ])
        #expect(await eventually { store.pending[key] == nil })

        // 2. Queued (send-after-turn) delivery clears draft and delivers via outbox command.
        let queueSession = draft.generation
        let acceptedQueue = draft.update("after turn message", from: queueSession)
        #expect(acceptedQueue)
        let rawQueuePrompt = draft.takeForSend()
        let queuePrompt = try #require(rawQueuePrompt)
        await store.send(
            host: Fixtures.mac, threadId: Fixtures.ship, prompt: queuePrompt, request: "queue-1",
            delivery: .queue).value
        let rejectedQueueStale = draft.update("after turn message", from: queueSession)
        #expect(!rejectedQueueStale)
        #expect(draft.isEmpty)
        #expect(await eventually { store.pending[key] == nil })
        #expect(socket.sentFrames.contains { $0["call"]?.stringValue == "command" && $0["args"]?["action"]?["request"] == .string("queue-1") })

        // 3. Genuine send failure keeps error on PendingSend and Restore returns exact text.
        socket.responder = FakeHost.responder(failing: ["act"])
        let failSession = draft.generation
        let acceptedFail = draft.update("preserve on failure", from: failSession)
        #expect(acceptedFail)
        let rawFailPrompt = draft.takeForSend()
        let failPrompt = try #require(rawFailPrompt)
        await store.send(
            host: Fixtures.mac, threadId: Fixtures.ship, prompt: failPrompt, request: "fail-1",
            delivery: .steer).value
        let failed = try #require(store.pending[key]?.first { $0.id == "fail-1" })
        #expect(failed.error != nil)
        #expect(draft.isEmpty)

        draft.restore(failed.item.text)
        store.discardPending(key, id: failed.id)
        #expect(draft.text == "preserve on failure")
        #expect(store.pending[key] == nil)
    }
}
