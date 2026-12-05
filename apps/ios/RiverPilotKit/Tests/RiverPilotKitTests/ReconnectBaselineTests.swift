import Foundation
import Testing

@testable import RiverPilotKit

/// A hang guard only: the waits here are event-driven, with no polling and
/// no deadline, so a passing test depends on no clock. This names a test
/// whose wait never ends instead of letting it run to the CI job's timeout;
/// a minute is Swift Testing's smallest time limit.
@Suite(.timeLimit(.minutes(1)))
@MainActor
struct ReconnectBaselineTests {
    @Test func shortLivedHandshakesKeepBackoff() async throws {
        let opener = ScriptedOpener()
        let clock = BaselineBackoffClock()
        let sockets = (0..<7).map { _ in ScriptedSocket() }
        for socket in sockets { opener.enqueue(socket) }
        // Time stands still for the client: no handshake lasts long enough to
        // count as a stable connection, however slow the machine.
        let start = ContinuousClock.now
        let relay = RelayClient(connector: opener, sleep: { try await clock.sleep($0) }, now: { start })
        await relay.start()
        #expect(await eventually { opener.attempts == 1 })
        let lowerBounds: [Duration] = [.milliseconds(375), .milliseconds(750), .milliseconds(1500), .seconds(3), .seconds(6), .milliseconds(7500)]
        for (index, lowerBound) in lowerBounds.enumerated() {
            sockets[index].drop()
            guard await eventually({ clock.delays.count > index }) else {
                Issue.record("reconnect did not schedule a bounded retry")
                await relay.close()
                return
            }
            #expect(clock.delays[index] >= lowerBound, "short-lived handshakes must not reset retry delays")
            clock.resume(index)
            #expect(await eventually { opener.attempts == index + 2 })
        }
        await relay.close()
    }

    @Test func reconnectHintsDoNotCancelAnOpeningHandshake() async throws {
        let opener = BaselineHandshakeOpener()
        // The client's timers run on a clock no one moves: its connect
        // timeout cannot end the handshake, however slow the machine.
        let clock = ManualClock()
        let relay = RelayClient(connector: opener, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant })
        await relay.start()
        #expect(await eventually { opener.attempts == 1 })
        for _ in 0..<100 { await relay.reconnectNow() }
        #expect(opener.attempts == 1)
        #expect(opener.cancellations == 0)
        await relay.close()
    }
}

private final class BaselineBackoffClock: @unchecked Sendable {
    private let lock = NSLock()
    private var waits: [(Duration, AsyncStream<Void>.Continuation)] = []

    var delays: [Duration] { lock.withLock { waits.map(\.0) } }

    func sleep(_ duration: Duration) async throws {
        // Longer waits (the connect timeout, pings) last until cancelled: a
        // slow machine must not reach them during a test.
        guard duration <= .seconds(10) else {
            try await ManualClock().sleep(for: duration)
            return
        }
        let (stream, continuation) = AsyncStream<Void>.makeStream()
        lock.withLock { waits.append((duration, continuation)) }
        Changes.shared.record()
        var iterator = stream.makeAsyncIterator()
        _ = await iterator.next()
        try Task.checkCancellation()
    }

    func resume(_ index: Int) {
        let continuation = lock.withLock { waits[index].1 }
        continuation.yield(())
        continuation.finish()
    }
}

private final class BaselineHandshakeOpener: RiverPilotConnector, @unchecked Sendable {
    private let lock = NSLock()
    private var attemptCount = 0
    private var cancellationCount = 0

    var attempts: Int { lock.withLock { attemptCount } }
    var cancellations: Int { lock.withLock { cancellationCount } }

    func connect() async throws -> any RiverPilotConnection {
        lock.withLock { attemptCount += 1 }
        Changes.shared.record()
        do {
            // A handshake that lasts until it is cancelled: its timeout is on
            // a clock no one moves.
            try await ManualClock().sleep(for: RelayTiming().connectTimeout)
            throw URLError(.timedOut)
        } catch {
            if Task.isCancelled {
                lock.withLock { cancellationCount += 1 }
                Changes.shared.record()
            }
            throw error
        }
    }
}
