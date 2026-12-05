import RiverPilotKit
import Foundation
import Testing

@testable import RiverPilot

/// A rollback of a computer first paired over Iroh, inside the app on the
/// simulator, against real daemons: `scripts/ios-test.sh direct` runs this
/// tree's river-pilot-daemon on a chosen address (so it provides a `wss://`
/// fallback for a rollback), answers its Allow, then swaps in a daemon from
/// before Iroh, in the same home, and back. The app and the script take
/// turns through files in `RIVER_PILOT_E2E_ROLLBACK_STEPS` (`TEST_RUNNER_` to
/// xcodebuild), as `IrohMoveE2ETests` does; the script writes the pairing
/// link there as `link`.
@MainActor
@Suite(.serialized, .timeLimit(.minutes(20)))
struct IrohRollbackE2ETests {
    nonisolated private static let steps = ProcessInfo.processInfo.environment["RIVER_PILOT_E2E_ROLLBACK_STEPS"]

    private struct Script {
        let folder: URL

        func say(_ step: String, _ text: String) throws {
            try Data(text.utf8).write(to: folder.appendingPathComponent("phone-\(step)"), options: .atomic)
        }

        /// The contents of `name` once the script has written it, at most `limit`.
        func read(_ name: String, within limit: Duration = .seconds(180)) async throws -> String {
            let file = folder.appendingPathComponent(name)
            let deadline = ContinuousClock.now + limit
            while true {
                if let text = try? String(contentsOf: file, encoding: .utf8) { return text }
                guard ContinuousClock.now < deadline else {
                    Issue.record("the script never wrote \(name)")
                    throw CancellationError()
                }
                try await Task.sleep(for: .milliseconds(200))
            }
        }

        func done(_ step: String) async throws {
            _ = try await read("host-\(step)")
        }
    }

    /// Waits until `condition` holds, at most `limit`; false if it never did.
    private func until(_ limit: Duration, _ condition: () -> Bool) async -> Bool {
        let deadline = ContinuousClock.now + limit
        while !condition() {
            guard ContinuousClock.now < deadline else { return false }
            try? await Task.sleep(for: .milliseconds(100))
        }
        return true
    }

    @Test(.enabled(if: steps != nil, "run through scripts/ios-test.sh direct"))
    func aPhonePairedOverIrohReachesARolledBackComputerThroughItsFallbackAndIsBackOnIrohOnceUpdated() async throws {
        let script = Script(folder: URL(fileURLWithPath: try #require(Self.steps)))
        let pairings = InMemoryDirectPairingStore()
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()), pairings: pairings, transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore())
        model.start()

        // Paired over Iroh with a computer on a chosen address, Allow
        // answered on the computer: its welcome names the fallback.
        model.pair(link: try await script.read("link"))
        #expect(await until(.seconds(120)) { model.pairing != nil && model.store.connection == .open }, "paired over Iroh")
        let device = try #require(model.pairing?.device)
        #expect(model.pairing?.movedToIroh == true)
        #expect(model.pairing?.wss == nil, "a computer that never served wss://")
        let fallback = try #require(model.pairing?.fallback, "the welcome names the rollback's fallback")
        #expect(fallback.url.scheme == "wss" && fallback.url.host == "127.0.0.1" && fallback.pin.count == 32)
        #expect(await until(.seconds(30)) { model.connectionPath?.kind == .direct })
        try script.say("paired", device)

        // Rolled back: Iroh reaches nothing, and the fallback answers.
        try await script.done("rolledBack")
        #expect(
            await until(.seconds(240)) { model.store.connection == .open && model.connectionPath == nil },
            "on the fallback, with no user action")
        #expect(model.pairing?.device == device, "the same pairing: nobody pairs again")
        #expect(model.pairing?.irohPrimary == true, "Iroh still comes first: the fallback never does")
        try script.say("onFallback", device)

        // Updated again: the fallback is no longer served, and Iroh is.
        try await script.done("updatedAgain")
        #expect(
            await until(.seconds(240)) { model.store.connection == .open && model.connectionPath?.kind == .direct },
            "back on Iroh, never stranded on wss://")
        #expect(model.pairing?.device == device)
        #expect(try pairings.load()?.fallback == fallback, "the fallback stays, for the next rollback")
        try script.say("backOnIroh", device)
    }
}
