import RiverPilotKit
import Foundation
import Testing

@testable import RiverPilot

/// The app's own transport against a real river-pilot-daemon, from inside the app
/// on the simulator, where App Transport Security applies to URLSession:
/// `scripts/ios-test.sh direct` opens a second pairing code and passes its
/// link in `RIVER_PILOT_E2E_DIRECT_APP_LINK` (`TEST_RUNNER_` to xcodebuild). The
/// app dials the daemon by name, as it dials a MagicDNS name, and trusts the
/// daemon's self-signed certificate through the pin alone.
struct DirectAppE2ETests {
    nonisolated private static let link = ProcessInfo.processInfo.environment["RIVER_PILOT_E2E_DIRECT_APP_LINK"]

    nonisolated private final class Welcomes: @unchecked Sendable {
        private let lock = NSLock()
        private var hosts: [String] = []

        func add(_ welcome: DirectHandshake.Welcome) { lock.withLock { hosts.append(welcome.host.id) } }
        var all: [String] { lock.withLock { hosts } }
    }

    @Test(.enabled(if: link != nil, "run through scripts/ios-test.sh direct"))
    func theAppsTransportPairsByNameInsideTheApp() async throws {
        let link = try PairingLink(parsing: try #require(Self.link))
        var named = try #require(URLComponents(url: link.url, resolvingAgainstBaseURL: false))
        try #require(named.host == "127.0.0.1", "the direct tier listens on 127.0.0.1")
        named.host = "localhost"
        let url = try #require(named.url)

        let welcomes = Welcomes()
        let claim = PairingClaim(code: link.code, name: "River Pilot app e2e")
        let client = RelayClient(
            connector: try DirectOpener(
                url: url, transport: AppModel.opener(for: .certificate(pin: link.pin)), key: SoftwareDeviceKey(), pin: link.pin,
                claim: { claim }, welcomed: { welcomes.add($0) }))
        await client.start()
        try await client.waitUntilConnected()
        #expect(welcomes.all == [link.host])
        let snapshot = try await client.call(host: link.host, "snapshot", args: ["retired": false])
        #expect(snapshot["threads"]?.arrayValue != nil)
        await client.close()

        // Another pin is refused by the same transport, by name as well.
        var otherPin = link.pin
        otherPin[0] ^= 1
        let impostor = try DirectOpener(
            url: url, transport: AppModel.opener(for: .certificate(pin: otherPin)), key: SoftwareDeviceKey(), pin: otherPin)
        await #expect(throws: DirectRefusal(code: Direct.certificateChanged, reason: "")) {
            _ = try await impostor.connect()
        }
    }
}
