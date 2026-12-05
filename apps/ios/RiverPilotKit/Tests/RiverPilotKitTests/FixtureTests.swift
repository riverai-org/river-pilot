import Foundation
import Testing

@testable import RiverPilotKit

/// The JSON the Rust side wrote under `apps/ios/Fixtures`.
enum Fixtures {
    static let directory = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()  // RiverPilotKitTests
        .deletingLastPathComponent()  // Tests
        .deletingLastPathComponent()  // RiverPilotKit
        .deletingLastPathComponent()  // ios
        .appendingPathComponent("Fixtures")

    static func data(_ name: String) throws -> Data {
        try Data(contentsOf: directory.appendingPathComponent(name))
    }

    static func decode<T: Decodable>(_ name: String, as type: T.Type = T.self) throws -> T {
        try JSONCoding.decoder.decode(T.self, from: data(name))
    }

    static func json(_ name: String) throws -> JSONValue {
        try decode(name)
    }

    static func snapshot() throws -> Snapshot {
        guard case .result(_, _, let result) = try decode("result_snapshot.json", as: RelayToClient.self) else {
            throw FixtureError.wrongFrame
        }
        return try result.decode(Snapshot.self)
    }

    static func transcriptPage() throws -> TranscriptPage {
        guard case .result(_, _, let result) = try decode("result_transcript_page.json", as: RelayToClient.self) else {
            throw FixtureError.wrongFrame
        }
        return try result.decode(TranscriptPage.self)
    }

    static func events() throws -> [RelayToClient] {
        try decode("events.json")
    }

    static func runtimeEvents() throws -> [RuntimeEvent] {
        try events().compactMap { frame in
            guard case .event(_, "river-pilot-event", let payload) = frame else { return nil }
            return try payload.decode(RuntimeEvent.self)
        }
    }

    static func hosts() throws -> [HostInfo] {
        guard case .hosts(let hosts) = try decode("relay_hosts.json", as: RelayToClient.self) else {
            throw FixtureError.wrongFrame
        }
        return hosts
    }

    static let mac = "0f6a0d1e-6c1f-4f1e-9d58-2a9a8b1c2d3e"
    static let ship = "11111111-1111-4111-8111-111111111111"
    static let review = "22222222-2222-4222-8222-222222222222"
    static let janitor = "33333333-3333-4333-8333-333333333333"
    static let retired = "44444444-4444-4444-8444-444444444444"

    enum FixtureError: Error { case wrongFrame }
}

struct FixtureDecodingTests {
    @Test func writingAnAnswerReplacesASkipButKeepsAChosenOption() {
        // The host refuses an answer that is both skipped and written.
        #expect(Answer(selected: ["Boston"], skipped: true).written("Seattle") == Answer(text: "Seattle"))
        #expect(Answer(selected: ["Boston"]).written("with a test") == Answer(selected: ["Boston"], text: "with a test"))
        #expect(Answer().written("Go").skipped == nil)
    }

    @Test func hostsListMacs() throws {
        let hosts = try Fixtures.hosts()
        #expect(hosts.map(\.name) == ["Ada's MacBook Pro", "Mac mini"])
        #expect(hosts[0].protocolVersion == 1)
    }

    @Test func snapshotCarriesThreadsWarpsControlItemsAndCapabilities() throws {
        let snapshot = try Fixtures.snapshot()
        #expect(snapshot.threads.count == 4)
        #expect(snapshot.threads.first { $0.id == Fixtures.ship }?.title == "River Pilot iOS: first-class native client")
        #expect(snapshot.threads.first { $0.id == Fixtures.ship }?.warp == "a1b2c3d4-0001-4000-8000-000000000001")
        #expect(snapshot.threads.first { $0.id == Fixtures.retired }?.placement == .retired)
        #expect(snapshot.threads.first { $0.id == Fixtures.review }?.status == .waiting)
        #expect(snapshot.threads.first { $0.id == Fixtures.ship }?.runningTools == ["t2"])
        #expect(snapshot.warps?.map(\.name) == ["River Pilot"])
        #expect(snapshot.capabilities?.questionBatches == true)
        #expect(snapshot.capabilities?.warpEdits == true, "the host lets the phone reorder and rename warps")
        #expect(snapshot.capabilities?.steers == true, "the host takes a steer from a phone safely")
        #expect(snapshot.alerts[Fixtures.janitor] == 1)
        #expect(snapshot.queued.map(\.prompt) == ["Also add a settings screen."])
        let kinds = snapshot.items.map(\.kind)
        #expect(kinds.contains(.tool) && kinds.contains(.question) && kinds.contains(.approval) && kinds.contains(.system))
        let question = try #require(snapshot.items.first { $0.kind == .question })
        #expect(question.request?.questions?.first?.options == ["Roots", "Leaf"])
        let approval = try #require(snapshot.items.first { $0.kind == .approval })
        #expect(approval.request?.id == "req-ap1")
        #expect(approval.isPendingRequest)
    }

    @Test func transcriptPageKeepsSeqOrderAndToolCalls() throws {
        let page = try Fixtures.transcriptPage()
        #expect(page.threadId == Fixtures.ship)
        #expect(page.before == nil)
        #expect(page.items.map(\.seq) == page.items.map(\.seq).sorted { ($0 ?? 0) < ($1 ?? 0) })
        let tool = try #require(page.items.first { $0.id == "t1" })
        #expect(tool.tool?.name == "bash")
        #expect(tool.tool?.arguments["command"]?.stringValue == "swift test")
        #expect(tool.tool?.output?.contains("24 tests") == true)
        #expect(page.items.first { $0.id == "t2" }?.state == .running)
    }

    @Test func everyEventDecodesWithItsKind() throws {
        let frames = try Fixtures.events()
        #expect(frames.count == 20)
        let kinds = try Fixtures.runtimeEvents().map(\.kind)
        #expect(kinds.contains("status") && kinds.contains("item") && kinds.contains("notification"))
        #expect(kinds.contains("thread") && kinds.contains("threadDeleted") && kinds.contains("retry"))
        #expect(kinds.contains("tools") && kinds.contains("compacting") && kinds.contains("queue"))
        guard case .event(_, "river-pilot-warps", let warps) = frames[18] else { Issue.record("warps frame"); return }
        #expect(try warps.decode([Warp].self).map(\.name) == ["River Pilot", "Infra"])
        guard case .event(_, "river-pilot-changed", let changed) = frames[19] else { Issue.record("changed frame"); return }
        #expect(changed.stringValue == Fixtures.ship)
    }

    @Test func errorFramesNameTheHost() throws {
        guard case .error(let host, let id, let error) = try Fixtures.decode("result_error.json", as: RelayToClient.self) else {
            Issue.record("error frame")
            return
        }
        #expect(host == Fixtures.mac && id == 3 && error.contains("Thread not found"))
    }

    /// The calls the phone encodes must be byte-for-byte what the host parsed.
    @Test func clientCallsMatchWhatTheHostAccepts() throws {
        let expected = try Fixtures.json("client_calls.json").arrayValue!
        let ship = Fixtures.ship
        let calls: [ClientCall] = [
            ClientCall(host: Fixtures.mac, id: 1, call: "snapshot", args: [:]),
            ClientCall(host: Fixtures.mac, id: 2, call: "transcript_page", args: ["threadId": .string(ship)]),
            ClientCall(host: Fixtures.mac, id: 3, call: "transcript_page", args: ["threadId": .string(ship), "before": 42]),
            ClientCall(host: Fixtures.mac, id: 4, call: "act", args: ["action": Action.send(threadId: ship, request: "5d1a9c2e-0000-4000-8000-000000000005", prompt: "Add a settings screen").json]),
            ClientCall(host: Fixtures.mac, id: 5, call: "act", args: ["action": Action.stop(threadId: ship).json]),
            ClientCall(host: Fixtures.mac, id: 6, call: "act", args: ["action": Action.approve(threadId: Fixtures.janitor, request: "req-ap1", allow: true).json]),
            ClientCall(host: Fixtures.mac, id: 7, call: "act", args: ["action": Action.setUnread(threadId: ship, unread: false).json]),
            ClientCall(host: Fixtures.mac, id: 8, call: "act", args: ["action": Action.cancelTool(threadId: ship, call: "t2").json]),
            ClientCall(host: Fixtures.mac, id: 9, call: "answer_question", args: ["threadId": .string(Fixtures.review), "id": "q1", "answers": try JSONValue(encoding: ["q1": Answer(selected: ["Roots"], text: "")])]),
        ]
        #expect(calls.count == expected.count)
        for (call, want) in zip(calls, expected) {
            let got = try JSONValue(encoding: call)
            #expect(got == want, "call \(call.id) \(call.call)")
        }
    }

    @Test func sendDeliveryAndQueuedSteerStatesDecodeAndEncode() throws {
        let steerAction = Action.send(threadId: Fixtures.ship, request: "r1", prompt: "Now", delivery: .steer).json
        #expect(steerAction["delivery"] == .string("steer"))
        let queueAction = Action.send(threadId: Fixtures.ship, request: "r2", prompt: "Later").json
        #expect(queueAction["delivery"] == .string("queue"))

        #expect(RiverPilotThread(id: "t", title: "T", status: .running).sendDelivery == .steer)
        #expect(RiverPilotThread(id: "t", title: "T", status: .delegating).sendDelivery == .steer)
        #expect(RiverPilotThread(id: "t", title: "T", status: .idle).sendDelivery == .steer)
        #expect(RiverPilotThread(id: "t", title: "T", status: .waiting).sendDelivery == .queue)

        let steering: QueuedMessage = try JSONValue.object([
            "id": "q1", "threadId": "t", "prompt": "Now", "state": "queued", "steer": true,
        ]).decode(QueuedMessage.self)
        #expect(steering.isSteering && !steering.isSending && !steering.isEditing)

        let sending: QueuedMessage = try JSONValue.object([
            "id": "q2", "threadId": "t", "prompt": "Now", "state": "sending",
        ]).decode(QueuedMessage.self)
        #expect(sending.isSteering && sending.isSending)

        let editing: QueuedMessage = try JSONValue.object([
            "id": "q3", "threadId": "t", "prompt": "Draft", "state": "editing", "steer": true,
        ]).decode(QueuedMessage.self)
        #expect(editing.isEditing && !editing.isSteering)

        let waiting: QueuedMessage = try JSONValue.object([
            "id": "q4", "threadId": "t", "prompt": "Later", "state": "queued",
        ]).decode(QueuedMessage.self)
        #expect(!waiting.isSteering && !waiting.isSending && !waiting.isEditing)
    }
}
