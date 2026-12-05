import RiverPilotKit
import Foundation
import Testing

@testable import RiverPilot

/// The move from `wss://` to Iroh with no user action, and back on a
/// rollback, inside the app on the simulator, against real daemons:
/// `scripts/ios-test.sh direct` pairs the app over `wss://` with a
/// river-pilot-daemon from before Iroh, then swaps the computer's daemon under
/// it, in the same home: the updated one, the older one again, and the
/// updated one once more. The app and the script take turns through files
/// in `RIVER_PILOT_E2E_MOVE_STEPS` (`TEST_RUNNER_` to xcodebuild): the app writes
/// `phone-<step>` with its device id once it sees what the step expects,
/// and the script answers `host-<step>` once it has swapped the daemon.
@MainActor
@Suite(.serialized, .timeLimit(.minutes(15)))
struct IrohMoveE2ETests {
    nonisolated private static let link = ProcessInfo.processInfo.environment["RIVER_PILOT_E2E_MOVE_LINK"]
    nonisolated private static let steps = ProcessInfo.processInfo.environment["RIVER_PILOT_E2E_MOVE_STEPS"]

    private struct Script {
        let folder: URL

        func say(_ step: String, _ text: String) throws {
            try Data(text.utf8).write(to: folder.appendingPathComponent("phone-\(step)"), options: .atomic)
        }

        /// Waits until the script has done `step`, at most `limit`.
        func done(_ step: String, within limit: Duration = .seconds(180)) async throws {
            let file = folder.appendingPathComponent("host-\(step)")
            let deadline = ContinuousClock.now + limit
            while !FileManager.default.fileExists(atPath: file.path) {
                guard ContinuousClock.now < deadline else {
                    Issue.record("the script never did \(step)")
                    throw CancellationError()
                }
                try await Task.sleep(for: .milliseconds(200))
            }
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

    @Test(.enabled(if: link != nil && steps != nil, "run through scripts/ios-test.sh direct"))
    func aPhonePairedOverWssMovesToIrohByItselfAndBackWhenTheComputerRollsBack() async throws {
        let script = Script(folder: URL(fileURLWithPath: try #require(Self.steps)))
        let pairings = InMemoryDirectPairingStore()
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()), pairings: pairings, transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore())
        model.start()

        // Today's path: a version 1 link, over wss://, to a computer from before Iroh.
        model.pair(link: try #require(Self.link))
        #expect(await until(.seconds(60)) { model.pairing != nil && model.store.connection == .open }, "paired over wss://")
        let device = try #require(model.pairing?.device)
        #expect(model.pairing?.iroh == nil, "a computer from before Iroh offers none")
        #expect(model.pairing?.wss != nil)
        try script.say("wss", device)

        // The computer is updated: its wss:// welcome offers Iroh, and the
        // app moves there once no call is in flight, with nothing asked of
        // the user.
        try await script.done("updated")
        #expect(
            await until(.seconds(180)) { model.pairing?.movedToIroh == true && model.store.connection == .open },
            "moved to Iroh by itself")
        #expect(model.pairing?.device == device, "the same pairing")
        #expect(model.pairing?.wss != nil, "the wss:// address and pin stay, for a rollback")
        #expect(model.pairingState == .idle, "nothing was asked of the user")
        #expect(await until(.seconds(30)) { model.connectionPath?.kind == .direct }, "a direct path on the loopback")
        try script.say("moved", device)

        // The computer is rolled back to before Iroh: Iroh reaches nothing,
        // the pinned wss:// path answers with no offer, and it comes first
        // again.
        try await script.done("rolledBack")
        #expect(
            await until(.seconds(240)) {
                model.pairing != nil && model.pairing?.movedToIroh == false && model.store.connection == .open
            }, "back on wss:// first")
        #expect(model.pairing?.device == device)
        #expect(model.pairing?.iroh != nil, "the endpoint stays known, for when the computer is updated again")
        try script.say("wssAgain", device)

        // Updated again: it moves again.
        try await script.done("updatedAgain")
        #expect(
            await until(.seconds(180)) { model.pairing?.movedToIroh == true && model.store.connection == .open },
            "moved to Iroh again")
        #expect(model.pairing?.device == device)
        #expect(try pairings.load()?.movedToIroh == true, "saved as moved")
        try script.say("movedAgain", device)
    }
}
