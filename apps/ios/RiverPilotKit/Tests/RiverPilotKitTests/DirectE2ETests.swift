import Foundation
import Testing

@testable import RiverPilotKit

/// Against a real river-pilot-daemon with a pairing code open: `scripts/ios-test.sh
/// direct` starts one and passes its link in `RIVER_PILOT_E2E_DIRECT_LINK`. It
/// proves that the daemon accepts this app's hello, signed with CryptoKit,
/// and that the Network framework transport trusts the daemon's self-signed
/// certificate through the pin alone, by name as by address.
struct DirectE2ETests {
    private static let link = ProcessInfo.processInfo.environment["RIVER_PILOT_E2E_DIRECT_LINK"]

    private final class Claim: @unchecked Sendable {
        private let lock = NSLock()
        private var held: PairingClaim?
        private(set) var welcomes: [DirectHandshake.Welcome] = []

        init(_ claim: PairingClaim?) { held = claim }

        var claim: PairingClaim? { lock.withLock { held } }

        func welcomed(_ welcome: DirectHandshake.Welcome) {
            lock.withLock {
                held = nil
                welcomes.append(welcome)
            }
        }
    }

    private func client(_ link: PairingLink, key: any DeviceKey, claim: Claim) throws -> RelayClient {
        RelayClient(
            connector: try DirectOpener(
                url: link.url, transport: NetworkWebSocketOpener(pin: link.pin), key: key, pin: link.pin,
                claim: { claim.claim }, welcomed: { claim.welcomed($0) }))
    }

    @Test(.enabled(if: link != nil, "run through scripts/ios-test.sh direct"))
    func pairsWithARiverPilotThenReconnectsWithItsKeyAlone() async throws {
        let link = try PairingLink(parsing: try #require(Self.link))
        let key = SoftwareDeviceKey()

        let pairing = Claim(PairingClaim(code: link.code, name: "RiverPilotKit e2e"))
        let first = try client(link, key: key, claim: pairing)
        await first.start()
        try await first.waitUntilConnected()
        #expect(pairing.welcomes.map(\.host.id) == [link.host])
        #expect(pairing.claim == nil, "the code is spent")
        let snapshot = try await first.call(host: link.host, "snapshot", args: ["retired": false])
        #expect(snapshot["threads"]?.arrayValue != nil)
        await first.close()

        // The code is spent: the same key now gets in by itself.
        let keyOnly = Claim(nil)
        let again = try client(link, key: key, claim: keyOnly)
        await again.start()
        try await again.waitUntilConnected()
        #expect(keyOnly.welcomes.first?.device == pairing.welcomes.first?.device)
        _ = try await again.call(host: link.host, "snapshot", args: ["retired": false])
        await again.close()

        // Another key, with no code, is refused as not paired.
        let stranger = try DirectOpener(
            url: link.url, transport: NetworkWebSocketOpener(pin: link.pin), key: SoftwareDeviceKey(), pin: link.pin)
        do {
            _ = try await stranger.connect()
            Issue.record("a key the River Pilot never paired got in")
        } catch let refusal as DirectRefusal {
            #expect(refusal.code == Direct.closeNotPaired)
            #expect(refusal.stopsRetrying)
            #expect(refusal.reason.contains("not paired"))
        }

        // By name, as a phone reaches its River Pilot through MagicDNS: `localhost`
        // stands in for the name here.
        if var named = URLComponents(url: link.url, resolvingAgainstBaseURL: false), named.host == "127.0.0.1" {
            named.host = "localhost"
            let byName = RelayClient(
                connector: try DirectOpener(
                    url: try #require(named.url), transport: NetworkWebSocketOpener(pin: link.pin), key: key, pin: link.pin))
            await byName.start()
            try await byName.waitUntilConnected()
            await byName.close()
        }

        // A certificate other than the pinned one is never trusted.
        var otherPin = link.pin
        otherPin[0] ^= 1
        let impostor = try DirectOpener(
            url: link.url, transport: NetworkWebSocketOpener(pin: otherPin), key: key, pin: otherPin)
        await #expect(throws: DirectRefusal(code: Direct.certificateChanged, reason: "")) {
            _ = try await impostor.connect()
        }
    }
}
