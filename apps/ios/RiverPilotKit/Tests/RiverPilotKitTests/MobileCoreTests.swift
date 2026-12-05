import RiverPilotSync
import CryptoKit
import Foundation
import Testing

@testable import RiverPilotKit

/// A device key that counts every time it is asked, and can be made to fail.
final class CountingKey: DeviceKey, @unchecked Sendable {
    private let key = SoftwareDeviceKey()
    private let lock = NSLock()
    private var asked = 0
    let fails: Bool

    init(fails: Bool = false) {
        self.fails = fails
    }

    struct Refused: Error {}

    var calls: Int { lock.withLock { asked } }

    var publicKey: Data {
        lock.withLock { asked += 1 }
        return key.publicKey
    }

    func sign(_ message: Data) throws -> Data {
        lock.withLock { asked += 1 }
        if fails { throw Refused() }
        return try key.sign(message)
    }
}

/// A UDP port on the loopback that nothing answers on, held until `close`.
final class SilentPort {
    private let socket: Int32
    let port: UInt16

    init() throws {
        let socket = Darwin.socket(AF_INET, SOCK_DGRAM, 0)
        var address = sockaddr_in()
        address.sin_family = sa_family_t(AF_INET)
        address.sin_addr.s_addr = inet_addr("127.0.0.1")
        address.sin_port = 0
        var length = socklen_t(MemoryLayout<sockaddr_in>.size)
        let bound = withUnsafeMutablePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(socket, $0, length) == 0 && getsockname(socket, $0, &length) == 0
            }
        }
        try #require(socket >= 0 && bound)
        self.socket = socket
        port = UInt16(bigEndian: address.sin_port)
    }

    func close() { Darwin.close(socket) }
}

private func base64URL(_ data: Data) -> String {
    data.base64EncodedString().replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
        .replacingOccurrences(of: "=", with: "")
}

private let device = PhoneDeviceInfo(platform: "ios", model: "iPhone 17 Pro", os: "iOS 27.1", appVersion: "1.0.1 (1)")

/// `PhoneCore.live`: the app's types over the generated binding of
/// `river-pilot-mobile-ffi`, and the library itself where no computer is needed.
@Suite(.timeLimit(.minutes(1)))
struct MobileCoreTests {
    @Test func aRealDialToASilentAddressEndsWhenCancelledAndNeverAsksTheKey() async throws {
        let key = CountingKey()
        let client = try PhoneCore.live.makeClient(PhoneCore.live.newTransportSecret(), key, device)
        defer { client.shutdown() }
        // A real endpoint id, so the dial gets past reading the address.
        let other = try PhoneCore.live.makeClient(PhoneCore.live.newTransportSecret(), CountingKey(), device)
        defer { other.shutdown() }
        let silent = try SilentPort()
        defer { silent.close() }
        let daemon = IrohDaemonAddress(
            endpointId: other.transportId, relays: [], lookup: .none, addrs: ["127.0.0.1:\(silent.port)"])

        let dial = client.connect(daemon, claim: IrohClaim(code: "test-code", name: "Test"))
        let waiting = Task { try await dial.next() }
        dial.cancel()
        await #expect(throws: PhoneCoreError.cancelled) { _ = try await waiting.value }
        // Cancelling again, or a late await, changes nothing.
        dial.cancel()
        await #expect(throws: PhoneCoreError.cancelled) { _ = try await dial.next() }
        #expect(key.calls == 0, "a cancelled dial never asks the device key")
    }

    @Test func aShutDownEndpointEndsItsDialsAtOnce() async throws {
        let client = try PhoneCore.live.makeClient(PhoneCore.live.newTransportSecret(), CountingKey(), device)
        let other = try PhoneCore.live.makeClient(PhoneCore.live.newTransportSecret(), CountingKey(), device)
        defer { other.shutdown() }
        let silent = try SilentPort()
        defer { silent.close() }
        let dial = client.connect(
            IrohDaemonAddress(endpointId: other.transportId, relays: [], lookup: .none, addrs: ["127.0.0.1:\(silent.port)"]),
            claim: nil)
        let waiting = Task { try await dial.next() }
        client.shutdown()
        do {
            _ = try await waiting.value
            Issue.record("a dial of a shut-down endpoint went on")
        } catch let error as PhoneCoreError {
            switch error {
            case .cancelled, .closed: break
            default: Issue.record("ended with \(error), not cancelled or closed")
            }
        }
    }

    @Test func anEndpointNamesItsTransportIdAndNothingSecret() throws {
        let secret = PhoneCore.live.newTransportSecret()
        #expect(secret.count == 32)
        #expect(secret != PhoneCore.live.newTransportSecret(), "each secret is fresh")
        let client = try PhoneCore.live.makeClient(secret, CountingKey(), device)
        defer { client.shutdown() }
        let diagnostics = client.diagnostics()
        #expect(!client.transportId.isEmpty)
        #expect(diagnostics.transportId == client.transportId)
        let hex = secret.map { String(format: "%02x", $0) }.joined()
        #expect(!"\(diagnostics)".contains(hex), "the diagnostics never hold the transport key")
        #expect(!client.transportId.contains(hex))
    }

    @Test func aTransportSecretOfTheWrongSizeIsRefused() {
        #expect(throws: PhoneCoreError.self) {
            _ = try PhoneCore.live.makeClient(Data(repeating: 1, count: 16), CountingKey(), device)
        }
        do {
            _ = try PhoneCore.live.makeClient(Data(repeating: 1, count: 16), CountingKey(), device)
        } catch let error as PhoneCoreError {
            guard case .invalidInput = error else {
                Issue.record("refused as \(error), not invalid input")
                return
            }
        } catch {
            Issue.record("refused with \(error)")
        }
    }

    @Test func aVersion2LinkReadsThroughTheLibrary() throws {
        let computer = try PhoneCore.live.makeClient(PhoneCore.live.newTransportSecret(), CountingKey(), device)
        defer { computer.shutdown() }
        let id = computer.transportId
        let link = try PhoneCore.live.parseLink(
            "river-pilot://pair?v=2&node=\(id)&relay=https%3A%2F%2Frelay.example.com&addr=192.0.2.1%3A7842&code=c0de&host=h1&name=Desk")
        guard case .v2(let read) = link else {
            Issue.record("read as \(link)")
            return
        }
        #expect(read.daemon.endpointId == id)
        #expect(read.daemon.relays.map { $0.host() } == ["relay.example.com"])
        #expect(read.daemon.addrs == ["192.0.2.1:7842"])
        #expect(read.daemon.lookup == .none, "without lookup=, the first dial uses the hints alone")
        #expect(read.code == "c0de")
        #expect(read.host == "h1")
        #expect(read.name == "Desk")
    }

    @Test func aVersion1LinkReadsThroughTheLibrary() throws {
        let pin = Data(repeating: 7, count: Direct.pinBytes)
        let code = base64URL(Data(repeating: 9, count: Direct.codeBytes))
        let text = "river-pilot://pair?v=1&url=wss%3A%2F%2F192.0.2.1%3A7842%2Fclient&pin=\(base64URL(pin))&code=\(code)&host=h1&name=Desk"
        let expected = RiverPilotKit.PairingLink(
            url: URL(string: "wss://192.0.2.1:7842/client")!, pin: pin, code: code, host: "h1", name: "Desk")
        #expect(try PhoneCore.live.parseLink(text) == .v1(expected))
        #expect(try RiverPilotKit.PairingLink(parsing: text) == expected)
        // A link that is not one says what to do instead.
        #expect(throws: PairingLinkProblem.notALink) { _ = try PhoneCore.live.parseLink("https://example.com") }
        let noPin = "river-pilot://pair?v=1&url=wss%3A%2F%2F192.0.2.1%3A7842%2Fclient&code=\(code)&host=h1&name=Desk"
        #expect(throws: PairingLinkProblem.refused("the link has no pin")) { _ = try PhoneCore.live.parseLink(noPin) }
        #expect(
            PairingLinkProblem.refused("the link has no pin").errorDescription
                == "The link has no pin. Make a new code in River Pilot’s Settings → Phones.", "says what to do")
    }

    @Test func aLinkTheLibraryRefusesReadsAsASentence() {
        do {
            _ = try PhoneCore.live.parseLink("river-pilot://pair?v=9&code=c&host=h&name=n")
            Issue.record("a version 9 link was read")
        } catch {
            #expect(error.localizedDescription == "This pairing link is version 9; update the River Pilot app.")
        }
        do {
            _ = try PhoneCore.live.parseLink("river-pilot://pair?v=2&node=not-an-id&code=c&host=h&name=n")
            Issue.record("a link with a bad endpoint id was read")
        } catch {
            guard case .refused = error as? PairingLinkProblem else {
                Issue.record("refused as \(error)")
                return
            }
            #expect(error.localizedDescription.first?.isUppercase == true)
        }
    }

    @Test func theSignerGivesTheKeysPointAndAVerifiableDERSignature() throws {
        let key = SoftwareDeviceKey()
        let signer = MobileSigner(key)
        #expect(try signer.publicKey() == key.publicKey)
        #expect(try signer.publicKey().count == 65)
        let message = Data("bound to this connection".utf8)
        let signature = try P256.Signing.ECDSASignature(derRepresentation: try signer.sign(message: message))
        let point = try P256.Signing.PublicKey(x963Representation: key.publicKey)
        #expect(point.isValidSignature(signature, for: message))
    }

    @Test func aKeyThatCannotSignReadsAsFailedWithItsErrorsTypeOnly() {
        let signer = MobileSigner(CountingKey(fails: true))
        #expect(throws: SignerError.Failed(reason: "Refused")) { _ = try signer.sign(message: Data([1, 2, 3])) }
    }

    @Test(arguments: [
        (RiverPilotSync.PhoneError.Closed(code: 4001, reason: "revoked"), PhoneCoreError.closed(code: 4001, reason: "revoked")),
        (.Closed(code: 4005, reason: "leaked"), .closed(code: 4005, reason: "leaked")),
        (.Unreachable(reason: "no path"), .unreachable("no path")),
        (.Cancelled, .cancelled),
        (.Protocol(reason: "bad frame"), .protocolError("bad frame")),
        (.Signer(reason: "Refused"), .signer("Refused")),
        (.InvalidInput(reason: "bad id"), .invalidInput("bad id")),
    ])
    func everyLibraryErrorMapsToTheAppsOwn(library: RiverPilotSync.PhoneError, app: PhoneCoreError) {
        #expect(MobileCore.mapped(library) == app)
    }

    @Test func aCloseFromTheLibraryReadsAsTheRefusalItIs() {
        let lifted = PhoneCoreError.lifted(MobileCore.mapped(RiverPilotSync.PhoneError.Closed(code: 4001, reason: "reset")))
        #expect(lifted as? DirectRefusal == DirectRefusal(code: 4001, reason: "reset"))
        #expect(PhoneCoreError.lifted(MobileCore.mapped(RiverPilotSync.PhoneError.Cancelled)) is CancellationError)
    }

    @Test func aWelcomeKeepsOnlyWhatTheAppCanUse() {
        let pin = Data(repeating: 3, count: 32)
        let welcome = IrohWelcome(
            RiverPilotSync.Welcome(
                device: "d1", hostId: "h1", hostName: "Desk", relays: ["https://relay.example.com/", "not a url", "http://plain.example.com/"],
                lookup: .custom(url: "https://dns.example.com/"), addrs: ["192.0.2.1:7842"],
                wss: RiverPilotSync.WssAddress(url: "wss://192.0.2.1:7842/client", pin: pin),
                fallback: RiverPilotSync.WssAddress(url: "wss://100.64.0.7:7842/client", pin: pin)))
        #expect(welcome.device == "d1")
        #expect(welcome.hostId == "h1")
        #expect(welcome.hostName == "Desk")
        #expect(welcome.relays == [URL(string: "https://relay.example.com/")!])
        #expect(welcome.lookup == .custom(URL(string: "https://dns.example.com/")!))
        #expect(welcome.addrs == ["192.0.2.1:7842"])
        #expect(welcome.wss == WssDetails(url: URL(string: "wss://192.0.2.1:7842/client")!, pin: pin))
        #expect(welcome.fallback == WssDetails(url: URL(string: "wss://100.64.0.7:7842/client")!, pin: pin), "kept apart")

        // A rollback address it could not pin, or a lookup it cannot read,
        // is not used: never an unpinned path, never the public lookup.
        let odd = IrohWelcome(
            RiverPilotSync.Welcome(
                device: "d1", hostId: "h1", hostName: "Desk", relays: [], lookup: .custom(url: "not a url"), addrs: [],
                wss: RiverPilotSync.WssAddress(url: "wss://192.0.2.1:7842/client", pin: Data(repeating: 3, count: 16)),
                fallback: RiverPilotSync.WssAddress(url: "https://100.64.0.7:7842/client", pin: pin)))
        #expect(odd.wss == nil)
        #expect(odd.fallback == nil, "a fallback that is not a pinned wss:// address is not taken")
        #expect(odd.lookup == .none)
        #expect(IrohLookup(.custom(url: "http://dns.example.com/")) == .none, "a lookup is https only")
        #expect(
            WssDetails(RiverPilotSync.WssAddress(url: "https://192.0.2.1:7842/client", pin: pin)) == nil,
            "only wss:// is a rollback path")
    }

    @Test func anAddressGoesToTheLibraryAsItIs() {
        let address = IrohDaemonAddress(
            endpointId: "e1", relays: [URL(string: "https://relay.example.com/")!],
            lookup: .custom(URL(string: "https://dns.example.com/")!), addrs: ["192.0.2.1:7842"])
        #expect(
            address.library
                == RiverPilotSync.DaemonAddress(
                    endpointId: "e1", relays: ["https://relay.example.com/"], lookup: .custom(url: "https://dns.example.com/"),
                    addrs: ["192.0.2.1:7842"]))
        #expect(IrohDaemonAddress(address.library) == address)
        #expect(IrohLookup.public.library == .public)
        #expect(IrohLookup.none.library == RiverPilotSync.Lookup.none)
    }

    /// Every way a record shows itself: its description, its debug
    /// description, an interpolation, and a dump of its mirror.
    private func shown(_ value: Any) -> [String] {
        var dumped = ""
        dump(value, to: &dumped)
        return [String(describing: value), String(reflecting: value), "\(value)", dumped]
    }

    @Test func noRecordThatHoldsACodeShowsIt() throws {
        let code = "c0de-never-shown"
        let pin = Data(repeating: 7, count: Direct.pinBytes)
        let url = URL(string: "wss://192.0.2.1:7842/client")!
        let daemon = IrohDaemonAddress(endpointId: "e1", relays: [], lookup: .none, addrs: ["192.0.2.1:7842"])
        let v1 = RiverPilotKit.PairingLink(url: url, pin: pin, code: code, host: "h1", name: "Desk")
        let v2 = IrohPairingLink(daemon: daemon, code: code, host: "h1", name: "Desk")
        let records: [Any] = [
            IrohClaim(code: code, name: "Desk"),
            RiverPilotKit.PairingClaim(code: code, name: "Desk"),
            v1, v2, AnyPairingLink.v1(v1), AnyPairingLink.v2(v2),
            RiverPilotSync.PairingClaim(code: code, name: "Desk"),
            RiverPilotSync.PairingLink.v1(url: url.absoluteString, pin: pin, code: code, host: "h1", name: "Desk"),
            RiverPilotSync.PairingLink.v2(daemon: daemon.library, code: code, host: "h1", name: "Desk"),
        ]
        for record in records {
            for text in shown(record) {
                #expect(!text.contains(code), "\(type(of: record)) shows its code")
                #expect(text.contains("Desk"), "\(type(of: record)) still says whose it is")
            }
        }
        // Nor does an error the library gives for a link that holds one.
        do {
            _ = try PhoneCore.live.parseLink("river-pilot://pair?v=2&node=not-an-id&code=\(code)&host=h&name=n")
            Issue.record("a link with a bad endpoint id was read")
        } catch {
            for text in shown(error) + [error.localizedDescription] { #expect(!text.contains(code)) }
        }
    }

    @Test func aSessionEventMapsOneForOne() {
        guard case .frame("{}") = IrohSessionEvent(.frame(text: "{}")) else {
            Issue.record("a frame read as something else")
            return
        }
        guard case .pathChanged(let path) = IrohSessionEvent(.pathChanged(path: PathInfo(kind: .relayed, remote: "r1")))
        else {
            Issue.record("a path change read as something else")
            return
        }
        #expect(path == IrohPath(kind: .relayed, remote: "r1"))
        guard
            case .settingsChanged(let relays, let lookup, let addrs) = IrohSessionEvent(
                .settingsChanged(relays: ["https://relay.example.com/"], lookup: .public, addrs: ["192.0.2.2:7842"]))
        else {
            Issue.record("a settings change read as something else")
            return
        }
        #expect(relays == [URL(string: "https://relay.example.com/")!])
        #expect(lookup == .public)
        #expect(addrs == ["192.0.2.2:7842"])
    }

    @Test func aWelcomeAndSettingsChangeDropMalformedAndDuplicateRelaysAndAddrs() {
        let endpoint = "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6"
        let dirtyRelays = [
            "https://relay.example.com/",
            "https://RELAY.EXAMPLE.COM:443",
            "https://relay.example.com",
            "http://plain.example.com/",
            "not a url",
            "https://relay.example.com:99999/",
            "https://[2001:db8:0:0::1]:443",
            "https://[2001:db8::1]/",
        ]
        let dirtyAddrs = [
            "192.0.2.1:7842",
            "192.0.2.1:7842",
            "not-an-addr",
            "evil.example:7842",
            "192.0.2.1",
            "192.0.2.1:99999",
            "0127.0.0.1:7842",
            "127.0.0.1:07842",
            "[fe80::1%en0]:7842",
            "[fd7a:115c:a1e0::1]:8722",
            "[fd7a:115c:a1e0::1]:8722",
            "",
        ]
        let expectedRelays = [
            URL(string: "https://relay.example.com/")!,
            URL(string: "https://[2001:db8:0:0::1]:443")!,
        ]
        let expectedAddrs = ["192.0.2.1:7842", "[fd7a:115c:a1e0::1]:8722"]

        let welcome = IrohWelcome(
            RiverPilotSync.Welcome(
                device: "d1", hostId: "h1", hostName: "Desk", relays: dirtyRelays,
                lookup: .custom(url: "http://plain.example.com/"), addrs: dirtyAddrs, wss: nil, fallback: nil))
        #expect(welcome.relays == expectedRelays)
        #expect(welcome.lookup == .none)
        #expect(welcome.addrs == expectedAddrs)
        #expect(
            MobileCore.dialable(
                IrohDaemonAddress(
                    endpointId: endpoint, relays: welcome.relays, lookup: welcome.lookup, addrs: welcome.addrs)),
            "sanitized welcome settings pass the library's own DaemonAddress::check")

        guard
            case .settingsChanged(let relays, let lookup, let addrs) = IrohSessionEvent(
                .settingsChanged(relays: dirtyRelays, lookup: .custom(url: "https://dns.example.com:99999/"), addrs: dirtyAddrs))
        else {
            Issue.record("expected settingsChanged")
            return
        }
        #expect(relays == expectedRelays)
        #expect(lookup == .none)
        #expect(addrs == expectedAddrs)
        #expect(
            MobileCore.dialable(
                IrohDaemonAddress(endpointId: endpoint, relays: relays, lookup: lookup, addrs: addrs)),
            "sanitized settingsChanged passes the library's own DaemonAddress::check")

        let daemon = IrohDaemonAddress(
            RiverPilotSync.DaemonAddress(
                endpointId: endpoint, relays: dirtyRelays, lookup: .none, addrs: dirtyAddrs))
        #expect(daemon.relays == expectedRelays)
        #expect(daemon.addrs == expectedAddrs)
        #expect(MobileCore.dialable(daemon))
    }

    @Test func aPendingRemovalOmitsItsTransportSecretInEveryDescriptionAndMirror() {
        let secret = Data("secret-transport-key-32-bytes!!!".utf8)
        let pairing = DirectPairing(
            iroh: IrohDaemonAddress(endpointId: "e1", relays: [], lookup: .none, addrs: ["192.0.2.1:7842"]),
            wss: nil, hostId: "h1", hostName: "Ada's Mac", device: "d1")
        let mark = PendingRemoval(pairing: pairing, transportSecret: secret)
        for text in shown(mark) {
            #expect(text.contains("Ada's Mac"))
            #expect(text.contains("h1"))
            #expect(!text.contains("transportSecret"), "must not name or expose transportSecret")
            #expect(!text.contains("32 bytes"), "must not expose secret byte count via Data description")
            #expect(!text.contains("secret-transport-key"), "must not expose secret contents")
            #expect(!text.contains(secret.base64EncodedString()))
        }
        let mirror = Mirror(reflecting: mark)
        #expect(!mirror.children.contains { $0.label == "transportSecret" })
        #expect(!mirror.children.contains { ($0.value as? Data) == secret })
    }

    @Test func externalConfirmationPromptsStripControlAndBidiCharacters() {
        let url = URL(string: "wss://ada-mac.tail1234.ts.net:8722/client")!
        let pin = Data(repeating: 7, count: Direct.pinBytes)
        let daemon = IrohDaemonAddress(endpointId: "e1", relays: [], lookup: .none, addrs: ["192.0.2.1:7842"])
        let poisoned = "Ada\u{202E}caM\u{202D}s\u{202C}\u{2066}\u{2067}\u{2068}\u{2069}\u{200E}\u{200F}\u{0000}\n\r\t\u{0007}\u{001B}\u{007F}\u{0085}\u{2028}\u{2029}Mac"
        let v1 = AnyPairingLink.v1(RiverPilotKit.PairingLink(url: url, pin: pin, code: "c", host: "h1", name: poisoned))
        let v2 = AnyPairingLink.v2(IrohPairingLink(daemon: daemon, code: "c", host: "h1", name: poisoned))
        #expect(v1.promptName == "AdacaMsMac")
        #expect(v1.confirmationTitle == "Pair with AdacaMsMac?")
        #expect(v1.displayName == "AdacaMsMac")
        #expect(v2.promptName == "AdacaMsMac")
        #expect(v2.confirmationTitle == "Pair with AdacaMsMac?")
        #expect(v2.displayName == "AdacaMsMac")

        let onlyControls = AnyPairingLink.v2(
            IrohPairingLink(daemon: daemon, code: "c", host: "h1", name: " \u{202E}\u{202D}\u{0007}\n\t "))
        #expect(onlyControls.promptName.isEmpty)
        #expect(onlyControls.confirmationTitle == "Pair with this River Pilot?")
        #expect(onlyControls.displayName == "River Pilot")

        let clean = AnyPairingLink.v2(
            IrohPairingLink(daemon: daemon, code: "c", host: "h1", name: "Ada's 💻"))
        #expect(clean.confirmationTitle == "Pair with Ada's 💻?")
    }
}
