import Foundation
import Testing

@testable import RiverPilotKit

/// One attempt to tell a River Pilot this phone forgot it.
@Suite(.timeLimit(.minutes(1)))
struct UnpairingTests {
    private final class Box: @unchecked Sendable {
        private let lock = NSLock()
        private var held: DirectRefusal?
        var value: DirectRefusal? {
            get { lock.withLock { held } }
            set { lock.withLock { held = newValue } }
        }
    }

    /// A connector that refuses every dial as `refusal` says, and reports it.
    private final class Refusing: RiverPilotConnector, @unchecked Sendable {
        let refusal: DirectRefusal
        let box: Box
        private let lock = NSLock()
        private var count = 0
        init(_ refusal: DirectRefusal, _ box: Box) {
            self.refusal = refusal
            self.box = box
        }
        var attempts: Int { lock.withLock { count } }
        func connect() async throws -> any RiverPilotConnection {
            lock.withLock { count += 1 }
            box.value = refusal
            throw refusal
        }
    }

    private static let answersUnpair: @Sendable (JSONValue) -> JSONValue? = { frame in
        guard frame["call"]?.stringValue == "unpair", let id = frame["id"] else { return nil }
        return ["type": "result", "host": "h1", "id": id, "result": [:]]
    }

    @Test func aRiverPilotThatAnswersUnpairHasBeenTold() async throws {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = Self.answersUnpair
        opener.enqueue(socket)
        let box = Box()
        #expect(await Unpairing.tell(host: "h1", through: opener, refusal: { box.value }))
        #expect(socket.sentFrames.map { $0["call"]?.stringValue } == ["unpair"])
        #expect(socket.isClosed)
    }

    @Test(arguments: [Direct.Reason.revoked, Direct.Reason.reset, Direct.Reason.notPaired, ""])
    func aRiverPilotThatNoLongerKnowsThePhoneHasBeenTold(reason: String) async throws {
        let box = Box()
        let connector = Refusing(DirectRefusal(code: Direct.closeNotPaired, reason: reason), box)
        #expect(await Unpairing.tell(host: "h1", through: connector, refusal: { box.value }))
        #expect(connector.attempts == 1)
    }

    @Test func anAttemptThatGetsNowhereEndsAfterOneDial() async throws {
        let opener = ScriptedOpener()
        opener.failures = 100
        let box = Box()
        #expect(await !Unpairing.tell(host: "h1", through: opener, refusal: { box.value }))
        #expect(opener.attempts == 1, "one dial: the next try waits for the app's next event")
    }

    @Test(arguments: [Direct.closeOff, Direct.closeBadHello])
    func anotherRefusalIsNotAnswer(code: Int) async throws {
        let box = Box()
        let connector = Refusing(DirectRefusal(code: code, reason: ""), box)
        #expect(await !Unpairing.tell(host: "h1", through: connector, refusal: { box.value }))
    }

    @Test func anUnpairTheRiverPilotRefusesHasNotBeenTold() async throws {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        socket.responder = FakeHost.responder()
        opener.enqueue(socket)
        let box = Box()
        #expect(await !Unpairing.tell(host: Fixtures.mac, through: opener, refusal: { box.value }))
    }

    @Test func cancellingAnAttemptEndsItsDial() async throws {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        opener.enqueue(socket)
        let box = Box()
        let attempt = Task { await Unpairing.tell(host: "h1", through: opener, refusal: { box.value }) }
        await socket.waitForSent(1)
        attempt.cancel()
        #expect(await !attempt.value)
        #expect(socket.isClosed)
    }

    @Test func unpairingSucceedsWhenABusyRiverPilotSendsEventsAheadOfTheResult() async throws {
        let opener = ScriptedOpener()
        let socket = ScriptedSocket()
        for index in 1...20 {
            socket.deliver(["type": "event", "host": "h1", "event": "tick", "payload": .number(Double(index))])
        }
        socket.responder = { frame in
            guard frame["call"]?.stringValue == "unpair" else { return nil }
            return ["type": "result", "host": frame["host"]!, "id": frame["id"]!, "result": ["ok": true]]
        }
        opener.enqueue(socket)
        let box = Box()
        #expect(await Unpairing.tell(host: "h1", through: opener, refusal: { box.value }))
    }
}
