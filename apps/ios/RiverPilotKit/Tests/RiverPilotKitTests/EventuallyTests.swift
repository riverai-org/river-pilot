import Foundation
import Observation
import Testing

/// A hang guard only: the waits here are event-driven, with no polling and
/// no deadline, so a passing test depends on no clock. This names a test
/// whose wait never ends instead of letting it run to the CI job's timeout;
/// a minute is Swift Testing's smallest time limit.
@Suite(.timeLimit(.minutes(1)))
@MainActor
struct EventuallyTests {
    @Observable
    @MainActor
    final class Model {
        var value = 0
    }

    /// A change that lands while the condition is being read, after the
    /// read saw the old value, still wakes the wait: the count of changes is
    /// taken before the read, so the wait for the next one returns at once.
    @Test func aChangeMadeWhileTheConditionIsReadWakesTheWait() async {
        var reads = 0
        let held = await eventually {
            reads += 1
            if reads == 1 { Changes.shared.record() }
            return reads > 1
        }
        #expect(held)
        #expect(reads == 2, "read once more, at once, for the change made during the first read")
    }

    /// An observable model changed while the wait is suspended wakes it,
    /// with no fake recording anything.
    @Test func aChangeToAnObservableModelWakesTheWait() async {
        let model = Model()
        Task { @MainActor in model.value = 1 }
        #expect(await eventually { model.value == 1 })
    }

    /// A change a fake records wakes the wait.
    @Test func aChangeAFakeRecordsWakesTheWait() async throws {
        let socket = ScriptedSocket()
        let send = Task.detached { try await socket.send("{}") }
        #expect(await eventually { socket.sentFrames.count == 1 })
        try await send.value
    }

    /// A wait whose task is cancelled, as a suite's time limit cancels it,
    /// returns false: before it waits, and while it waits.
    @Test func aCancelledWaitReturnsFalse() async {
        let early = Task { @MainActor in await eventually { false } }
        early.cancel()
        #expect(await early.value == false)
        let changes = Changes()
        let waiting = Task { @MainActor in await eventually(on: changes) { false } }
        await changes.someoneWaits()
        waiting.cancel()
        #expect(await waiting.value == false)
    }
}
