import CryptoKit
import Foundation
import Security
import Testing

@testable import RiverPilotKit

/// A socket that hands out `incoming` in order and then fails as
/// `ending` says: a close frame, or a dropped connection.
private final class HandshakeSocket: WebSocketConnection, @unchecked Sendable {
    private let lock = NSLock()
    private var incoming: [String]
    private let ending: any Error
    private(set) var sent: [String] = []
    private(set) var closed = false

    init(_ incoming: [String], ending: any Error = RelayError.closed) {
        self.incoming = incoming
        self.ending = ending
    }

    func send(_ text: String) async throws {
        lock.withLock { sent.append(text) }
        Changes.shared.record()
    }

    func receive() async throws -> String {
        let next: String? = lock.withLock { incoming.isEmpty ? nil : incoming.removeFirst() }
        guard let next else { throw ending }
        return next
    }

    func ping() async throws {}
    func close() {
        lock.withLock { closed = true }
        Changes.shared.record()
    }
}

private final class OneSocketOpener: WebSocketOpener, @unchecked Sendable {
    let socket: HandshakeSocket
    private(set) var request: URLRequest?

    init(_ socket: HandshakeSocket) { self.socket = socket }

    func open(_ request: URLRequest) async throws -> any WebSocketConnection {
        self.request = request
        return socket
    }
}

private struct DirectFixture {
    let json: JSONValue

    init() throws { json = try Fixtures.json("direct.json") }

    func text(_ key: String) throws -> String {
        let value = try #require(json[key])
        return String(decoding: try JSONCoding.encoder.encode(value), as: UTF8.self)
    }

    func bytes(_ key: String) throws -> Data {
        let text = try #require(json[key]?.stringValue)
        return try #require(Data(base64URL: text))
    }
}

/// A socket admitted with `incoming`, whose receive and ping then each wait
/// for the test to end them, in the order the test picks. Closing it does
/// not end a receive still waiting, as a close frame already on its way
/// would still arrive.
private final class GatedSocket: WebSocketConnection, @unchecked Sendable {
    private let lock = NSLock()
    private var incoming: [String]
    private var receiving: CheckedContinuation<String, any Error>?
    private var pinging: CheckedContinuation<Void, any Error>?
    private var receiveEnding: (any Error)?
    private var pingEnding: (any Error)?

    init(_ incoming: [String]) { self.incoming = incoming }

    var waitingToPing: Bool { lock.withLock { pinging != nil } }

    func send(_ text: String) async throws {}

    func receive() async throws -> String {
        try await withCheckedThrowingContinuation { continuation in
            let ready: Result<String, any Error>? = lock.withLock {
                if !incoming.isEmpty { return .success(incoming.removeFirst()) }
                if let receiveEnding { return .failure(receiveEnding) }
                receiving = continuation
                return nil
            }
            if let ready { continuation.resume(with: ready) }
        }
    }

    func ping() async throws {
        try await withCheckedThrowingContinuation { continuation in
            let ready: (any Error)? = lock.withLock {
                if let pingEnding { return pingEnding }
                pinging = continuation
                return nil
            }
            Changes.shared.record()
            if let ready { continuation.resume(throwing: ready) }
        }
    }

    func endReceive(_ error: any Error) {
        let waiting = lock.withLock {
            receiveEnding = error
            defer { receiving = nil }
            return receiving
        }
        waiting?.resume(throwing: error)
    }

    func endPing(_ error: any Error) {
        let waiting = lock.withLock {
            pingEnding = error
            defer { pinging = nil }
            return pinging
        }
        waiting?.resume(throwing: error)
    }

    func close() {}
}

private final class CountingOpener: WebSocketOpener, @unchecked Sendable {
    let socket: GatedSocket
    let attempts = Captured<Int>()
    init(_ socket: GatedSocket) { self.socket = socket }
    func open(_ request: URLRequest) async throws -> any WebSocketConnection {
        attempts.add(1)
        guard attempts.all.count == 1 else { throw URLError(.cannotConnectToHost) }
        return socket
    }
}

private func hex(_ data: Data) -> String { data.map { String(format: "%02x", $0) }.joined() }

private final class Captured<T>: @unchecked Sendable {
    private let lock = NSLock()
    private var values: [T] = []
    func add(_ value: T) {
        lock.withLock { values.append(value) }
        Changes.shared.record()
    }
    var all: [T] { lock.withLock { values } }
}

/// A hang guard only: the waits here are event-driven, with no polling and
/// no deadline, so a passing test depends on no clock. This names a test
/// whose wait never ends instead of letting it run to the CI job's timeout;
/// a minute is Swift Testing's smallest time limit.
@Suite(.timeLimit(.minutes(1)))
struct DirectTests {
    @Test func theRustFixtureDecodesAndItsSignatureVerifiesWithCryptoKit() throws {
        let fixture = try DirectFixture()
        let nonce = try fixture.bytes("nonce")
        let pin = try fixture.bytes("pin")
        #expect(hex(Direct.signedMessage(nonce: nonce, pin: pin)) == fixture.json["signedMessage"]?.stringValue)

        let challenge = try JSONCoding.decoder.decode(DaemonFrame.self, from: Data(try fixture.text("challenge").utf8))
        #expect(challenge == .challenge(protocolVersion: Direct.protocolVersion, nonce: nonce))
        let welcome = try JSONCoding.decoder.decode(DaemonFrame.self, from: Data(try fixture.text("welcome").utf8))
        guard case .welcome(let device, let host, _) = welcome else {
            Issue.record("welcome")
            return
        }
        #expect(device == "9bda95bda1ef8f1b61f6d47223f4a119")
        #expect(host.name == "Ada's MacBook Pro")

        let hello = try #require(fixture.json["hello"])
        let keyText = try #require(hello["publicKey"]?.stringValue)
        let signatureText = try #require(hello["signature"]?.stringValue)
        let key = try P256.Signing.PublicKey(x963Representation: try #require(Data(base64URL: keyText)))
        let signature = try P256.Signing.ECDSASignature(derRepresentation: try #require(Data(base64URL: signatureText)))
        #expect(key.isValidSignature(signature, for: Direct.signedMessage(nonce: nonce, pin: pin)))
        #expect(!key.isValidSignature(signature, for: Direct.signedMessage(nonce: pin, pin: nonce)))
        #expect(hello["pairing"]?["platform"]?.stringValue == "ios")
    }

    /// What the phone takes in is what it can hold: a quarter of its
    /// memory, past the 64 MiB an older build allowed.
    @Test func theLargestMessageIsAQuarterOfThePhonesMemory() {
        let physical = ProcessInfo.processInfo.physicalMemory
        #expect(NetworkWebSocketOpener.maximumMessageSize == Int(clamping: physical / 4))
        #expect(NetworkWebSocketOpener.maximumMessageSize > 64 * 1024 * 1024)
    }

    @Test func aPairingLinkCarriesTheAddressPinCodeAndHost() throws {
        let fixture = try DirectFixture()
        let link = try PairingLink(parsing: " \(try #require(fixture.json["link"]?.stringValue))\n")
        #expect(link.url == URL(string: "wss://ada-mac.tail1234.ts.net:8722/client"))
        #expect(link.pin == (try fixture.bytes("pin")))
        #expect(link.code == fixture.json["code"]?.stringValue)
        #expect(link.host == "7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f")
        #expect(link.name == "Ada's MacBook Pro")
    }

    /// The daemon's own welcome with its Iroh offer, as `crates/relay-protocol`
    /// writes it (`welcomeWithIroh`): the endpoint, relays, lookup and direct
    /// addresses the phone moves to.
    @Test func theDaemonsWelcomeWithItsIrohOfferReads() throws {
        let fixture = try DirectFixture()
        let frame = try JSONCoding.decoder.decode(DaemonFrame.self, from: Data(try fixture.text("welcomeWithIroh").utf8))
        guard case .welcome(let device, let host, .endpoint(let offer)) = frame else {
            Issue.record("read as \(frame)")
            return
        }
        #expect(device == "9bda95bda1ef8f1b61f6d47223f4a119")
        #expect(host.id == "7b2c9e40-5a3d-4c8e-b1f2-0d9e8c7b6a5f")
        #expect(offer.endpointId == "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6")
        #expect(
            offer.relays.map(\.absoluteString) == [
                "https://relay-a.example./", "https://relay-b.example./",
            ])
        #expect(offer.lookup == .public)
        #expect(offer.addrs == ["192.168.1.20:8722", "[fd7a:115c:a1e0::1]:8722"])
        // The welcome without it is a computer from before Iroh.
        let older = try JSONCoding.decoder.decode(DaemonFrame.self, from: Data(try fixture.text("welcome").utf8))
        guard case .welcome(_, _, .absent) = older else {
            Issue.record("read as \(older)")
            return
        }
    }

    /// A saved fallback that does not read as a pinned `wss://` address is
    /// dropped, never the pairing; a good one, and a pairing saved before
    /// fallbacks, read as saved.
    @Test func aSavedFallbackThatDoesNotReadIsDroppedWithoutLosingThePairing() throws {
        let saved = DirectPairing(
            iroh: IrohDaemonAddress(
                endpointId: "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6", relays: [], lookup: .none, addrs: []),
            wss: nil, hostId: "h1", hostName: "Ada's Mac", device: "d1")
        func read(_ fallback: String?) throws -> DirectPairing {
            var object = try #require(try JSONSerialization.jsonObject(with: try JSONEncoder().encode(saved)) as? [String: Any])
            if let fallback {
                object["fallback"] = try JSONSerialization.jsonObject(with: Data(fallback.utf8), options: .fragmentsAllowed)
            }
            return try JSONDecoder().decode(DirectPairing.self, from: try JSONSerialization.data(withJSONObject: object))
        }
        let pin = Data(repeating: 0xF1, count: 32).base64EncodedString()
        let good = try read(#"{"url":"wss://100.101.102.103:8722/client","pin":"\#(pin)"}"#)
        #expect(good.fallback == WssDetails(url: URL(string: "wss://100.101.102.103:8722/client")!, pin: Data(repeating: 0xF1, count: 32)))
        #expect(try read(nil).fallback == nil, "a pairing saved before fallbacks")
        for bad in [
            #"{"url":"https://100.101.102.103:8722/client","pin":"\#(pin)"}"#,
            #"{"url":"wss://100.101.102.103:8722/client","pin":"AAAA"}"#,
            #"{"url":7,"pin":"\#(pin)"}"#,
            #""a word""#,
            // Of the wrong JSON type: an object or an array for a string.
            #"{"url":{"host":"100.101.102.103"},"pin":"\#(pin)"}"#,
            #"{"url":["wss://100.101.102.103:8722/client"],"pin":"\#(pin)"}"#,
            #"{"url":"wss://100.101.102.103:8722/client","pin":{"bytes":32}}"#,
            #"{"url":"wss://100.101.102.103:8722/client","pin":["\#(pin)"]}"#,
            #"[{"url":"wss://100.101.102.103:8722/client","pin":"\#(pin)"}]"#,
        ] {
            let pairing = try read(bad)
            #expect(pairing.fallback == nil, "dropped: \(bad)")
            #expect(pairing.hostId == "h1" && pairing.device == "d1" && pairing.iroh != nil, "the pairing stays")
        }
        // Written and read back, it is the same pairing.
        let back = try JSONDecoder().decode(DirectPairing.self, from: try JSONEncoder().encode(good))
        #expect(back == good)
    }

    @Test func aSavedPairingDropsPoisonedIrohRelaysAndAddrsWithoutLosingThePairing() throws {
        let json = """
        {
          "hostId": "h1",
          "hostName": "Ada's Mac",
          "device": "d1",
          "irohPrimary": true,
          "iroh": {
            "endpointId": "ae58ff8833241ac82d6ff7611046ed67b5072d142c588d0063e942d9a75502b6",
            "relays": [
              "https://relay.example.com/",
              "https://RELAY.EXAMPLE.COM:443",
              "http://plain.example.com/",
              "not a url",
              42
            ],
            "lookup": {"custom": {"_0": "http://bad.example.com/"}},
            "addrs": [
              "192.0.2.1:7842",
              "192.0.2.1:7842",
              "not-an-addr",
              "evil.example:7842",
              "0127.0.0.1:7842",
              "[fe80::1%en0]:7842",
              "[fd7a:115c:a1e0::1]:8722",
              7
            ]
          }
        }
        """
        let pairing = try JSONDecoder().decode(DirectPairing.self, from: Data(json.utf8))
        #expect(pairing.hostId == "h1" && pairing.device == "d1")
        let iroh = try #require(pairing.iroh)
        #expect(iroh.relays == [URL(string: "https://relay.example.com/")!])
        #expect(iroh.lookup == .none)
        #expect(iroh.addrs == ["192.0.2.1:7842", "[fd7a:115c:a1e0::1]:8722"])
    }

    @Test func aMalformedPairingLinkIsRefused() throws {
        let pin = Data(repeating: 1, count: 32).base64URL
        let code = Data(repeating: 2, count: 32).base64URL
        let url = "wss%3A%2F%2F192.168.1.20%3A8722%2Fclient"
        func refusal(_ text: String) -> PairingLinkProblem? {
            do {
                _ = try PairingLink(parsing: text)
                return nil
            } catch {
                return error as? PairingLinkProblem
            }
        }
        #expect(refusal("river-pilot://pair?v=1&url=\(url)&pin=\(pin)&code=\(code)&host=h&name=n") == nil)
        #expect(refusal("https://example.com/?v=1") == .notALink)
        #expect(refusal("river-pilot://pair?v=3&url=\(url)&pin=\(pin)&code=\(code)&host=h") == .refused("this pairing link is version 3; update the River Pilot app"))
        for malformed in [
            "river-pilot://pair?v=1&url=ws%3A%2F%2Fh%3A1%2Fclient&pin=\(pin)&code=\(code)&host=h",
            "river-pilot://pair?v=1&url=\(url)&pin=AAAA&code=\(code)&host=h",
            "river-pilot://pair?v=1&url=\(url)&pin=\(pin)&code=bad!&host=h",
            "river-pilot://pair?v=1&url=\(url)&pin=\(pin)&code=\(code)",
        ] {
            guard case .refused(let reason) = refusal(malformed) else {
                Issue.record("a malformed link was not refused by the reader")
                continue
            }
            #expect(!reason.contains(code), "a refusal never names the code")
        }
    }

    @Test func theHandshakeSignsTheChallengeAndThePinAndPairsWithTheCode() async throws {
        let fixture = try DirectFixture()
        let pin = try fixture.bytes("pin")
        let socket = HandshakeSocket([try fixture.text("challenge"), try fixture.text("welcome")])
        let key = SoftwareDeviceKey()
        let welcome = try await DirectHandshake.run(
            on: socket, key: key, pin: pin, claim: PairingClaim(code: "the-code", name: "Ada’s iPhone"))
        #expect(welcome.device == "9bda95bda1ef8f1b61f6d47223f4a119")

        let hello = try JSONCoding.decoder.decode(JSONValue.self, from: Data(try #require(socket.sent.first).utf8))
        #expect(hello["type"]?.stringValue == "hello")
        #expect(hello["publicKey"]?.stringValue == key.publicKey.base64URL)
        #expect(key.publicKey.count == 65)
        #expect(hello["pairing"]?["code"]?.stringValue == "the-code")
        #expect(hello["pairing"]?["platform"]?.stringValue == "ios")
        let signatureText = try #require(hello["signature"]?.stringValue)
        let signature = try P256.Signing.ECDSASignature(derRepresentation: try #require(Data(base64URL: signatureText)))
        let message = Direct.signedMessage(nonce: try fixture.bytes("nonce"), pin: pin)
        #expect(key.signer.publicKey.isValidSignature(signature, for: message))
        #expect(!PairingClaim(code: "the-code", name: "x").description.contains("the-code"))
    }

    @Test(arguments: [
        (Direct.closeNotPaired, true), (Direct.closeCodeRefused, false), (Direct.closeBadHello, false), (Direct.closeOff, true),
    ])
    func aRefusalSaysWhyAndWhetherRetryingHelps(code: Int, stops: Bool) async throws {
        let fixture = try DirectFixture()
        let socket = HandshakeSocket(
            [try fixture.text("challenge")], ending: WebSocketClosed(code: code, reason: "Said by River Pilot"))
        await #expect(throws: DirectRefusal(code: code, reason: "Said by River Pilot")) {
            try await DirectHandshake.run(on: socket, key: SoftwareDeviceKey(), pin: try fixture.bytes("pin"), claim: nil)
        }
        #expect(DirectRefusal(code: code, reason: "").stopsRetrying == stops)
        #expect(DirectRefusal(code: code, reason: "").errorDescription?.isEmpty == false)
    }

    /// A revoked phone's later dials read 4001 `not paired`: the computer
    /// keeps nothing of a phone it removed. It is said in the app's words,
    /// never as the token.
    @Test func notPairedIsSaidInTheAppsWords() {
        let refusal = DirectRefusal(code: Direct.closeNotPaired, reason: Direct.Reason.notPaired)
        #expect(refusal.stopsRetrying)
        #expect(refusal.errorDescription == "This phone isn’t paired with this River Pilot. Pair it again.")
    }

    @Test func aChallengeOfAnotherProtocolIsNotAnswered() async throws {
        let socket = HandshakeSocket([#"{"type":"challenge","protocol":2,"nonce":"\#(Data(count: 32).base64URL)"}"#])
        await #expect(throws: DirectRefusal.self) {
            try await DirectHandshake.run(on: socket, key: SoftwareDeviceKey(), pin: Data(count: 32), claim: nil)
        }
        #expect(socket.sent.isEmpty, "no hello for a protocol this app does not speak")
    }

    @Test func theOpenerSendsNoOriginAndClosesARefusedSocket() async throws {
        let fixture = try DirectFixture()
        let welcomed = Captured<DirectHandshake.Welcome>()
        let refused = Captured<DirectRefusal>()
        let url = URL(string: "wss://ada-mac.tail1234.ts.net:8722/client")!
        let good = OneSocketOpener(HandshakeSocket([try fixture.text("challenge"), try fixture.text("welcome")]))
        let opener = try DirectOpener(
            url: url, transport: good, key: SoftwareDeviceKey(), pin: try fixture.bytes("pin"),
            welcomed: { welcomed.add($0) }, refused: { refused.add($0) })
        _ = try await opener.connect()
        #expect(good.request?.url == url)
        #expect(good.request?.value(forHTTPHeaderField: "Origin") == nil, "the daemon refuses a request with an Origin")
        #expect(welcomed.all.map(\.device) == ["9bda95bda1ef8f1b61f6d47223f4a119"])

        let bad = OneSocketOpener(
            HandshakeSocket([try fixture.text("challenge")], ending: WebSocketClosed(code: Direct.closeNotPaired, reason: "")))
        let refusing = try DirectOpener(
            url: url, transport: bad, key: SoftwareDeviceKey(), pin: try fixture.bytes("pin"), refused: { refused.add($0) })
        await #expect(throws: DirectRefusal.self) { try await refusing.connect() }
        #expect(bad.socket.closed)
        #expect(refused.all.map(\.code) == [Direct.closeNotPaired])
    }

    @Test func theOpenerRefusesAnyURLButWss() throws {
        for url in ["ws://relay.test/client", "ws://127.0.0.1:8787/client", "https://relay.test/client"] {
            #expect(throws: RelayError.insecureURL(URL(string: url)!)) {
                try DirectOpener(url: URL(string: url)!, transport: OneSocketOpener(HandshakeSocket([])), key: SoftwareDeviceKey(), pin: Data(count: 32))
            }
        }
    }

    @Test func aRemovedPhoneStopsRetryingUntilAskedAgain() async throws {
        let fixture = try DirectFixture()
        let attempts = Captured<Int>()
        final class Refusing: WebSocketOpener, @unchecked Sendable {
            let challenge: String
            let attempts: Captured<Int>
            init(_ challenge: String, _ attempts: Captured<Int>) {
                self.challenge = challenge
                self.attempts = attempts
            }
            func open(_ request: URLRequest) async throws -> any WebSocketConnection {
                attempts.add(1)
                return HandshakeSocket([challenge], ending: WebSocketClosed(code: Direct.closeNotPaired, reason: "Removed"))
            }
        }
        var timing = RelayTiming()
        timing.firstBackoff = .milliseconds(1)
        timing.maxBackoff = .milliseconds(1)
        // The client's timers run on a clock no one moves: a slow machine
        // cannot time its handshake out.
        let clock = ManualClock()
        let client = RelayClient(
            connector: try DirectOpener(
                url: URL(string: "wss://ada-mac.tail1234.ts.net:8722/client")!,
                transport: Refusing(try fixture.text("challenge"), attempts), key: SoftwareDeviceKey(),
                pin: try fixture.bytes("pin")),
            timing: timing, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant })
        let forwarding = forwardUpdates(of: client)
        defer { forwarding.cancel() }
        await client.start()
        #expect(await settled { await client.state != .connecting })
        #expect(await client.state == .offline("Removed"))
        #expect(await !client.isRetryScheduled, "a removed phone does not knock again by itself")
        #expect(attempts.all.count == 1)
        await client.reconnectNow()
        #expect(await settled { attempts.all.count == 2 }, "the user asking connects again")
        await client.close()
    }

    @Test(arguments: [Direct.closeNotPaired, Direct.closeOff])
    func aTerminalCloseAfterTheWelcomeStopsRetryingAndSaysSo(code: Int) async throws {
        let fixture = try DirectFixture()
        let refused = Captured<DirectRefusal>()
        let socket = HandshakeSocket(
            [try fixture.text("challenge"), try fixture.text("welcome"), #"{"type":"hosts","hosts":[]}"#],
            ending: WebSocketClosed(code: code, reason: "Closed by River Pilot"))
        var timing = RelayTiming()
        timing.firstBackoff = .milliseconds(1)
        timing.maxBackoff = .milliseconds(1)
        // The client's timers run on a clock no one moves: a slow machine
        // cannot time its handshake out.
        let clock = ManualClock()
        let client = RelayClient(
            connector: try DirectOpener(
                url: URL(string: "wss://ada-mac.tail1234.ts.net:8722/client")!,
                transport: OneSocketOpener(socket), key: SoftwareDeviceKey(), pin: try fixture.bytes("pin"),
                refused: { refused.add($0) }),
            timing: timing, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant })
        let forwarding = forwardUpdates(of: client)
        defer { forwarding.cancel() }
        await client.start()
        #expect(await settled { await client.state == .offline("Closed by River Pilot") })
        #expect(await !client.isRetryScheduled, "removed, or phones off: no retry until the user asks")
        #expect(refused.all.map(\.code) == [code])
        await client.close()
    }

    enum Race: String, CaseIterable, CustomTestStringConvertible {
        case pingFailsFirst, refusalFirst, pingSeesTheRefusal
        var testDescription: String { rawValue }
    }

    @Test(arguments: Race.allCases)
    func phonesOffStaysOffWhicheverOfThePingAndTheReceiveFailsFirst(race: Race) async throws {
        let fixture = try DirectFixture()
        let refused = Captured<DirectRefusal>()
        let socket = GatedSocket([try fixture.text("challenge"), try fixture.text("welcome"), #"{"type":"hosts","hosts":[]}"#])
        let opener = CountingOpener(socket)
        var timing = RelayTiming()
        timing.pingEvery = .milliseconds(10)
        timing.pongTimeout = .seconds(60)
        timing.firstBackoff = .seconds(60)
        timing.maxBackoff = .seconds(60)
        let ping = timing.pingEvery
        // The client's timers run on a clock the test moves: the ping starts
        // when the test moves it, and a retry once scheduled stays pending.
        let clock = ManualClock()
        let client = RelayClient(
            connector: try DirectOpener(
                url: URL(string: "wss://ada-mac.tail1234.ts.net:8722/client")!,
                transport: opener, key: SoftwareDeviceKey(), pin: try fixture.bytes("pin"), refused: { refused.add($0) }),
            timing: timing, sleep: { try await clock.sleep(for: $0) }, now: { clock.instant })
        let forwarding = forwardUpdates(of: client)
        defer { forwarding.cancel() }
        await client.start()
        #expect(await settled { await client.state == .open })
        #expect(await settled { clock.sleeping.contains(ping) })
        clock.advance(by: ping)
        #expect(await settled { socket.waitingToPing })
        let off = WebSocketClosed(code: Direct.closeOff, reason: "Phones are off")
        switch race {
        case .pingFailsFirst:
            socket.endPing(URLError(.networkConnectionLost))
            #expect(await settled { await client.isRetryScheduled }, "the failed ping scheduled a retry")
            socket.endReceive(off)
        case .refusalFirst:
            socket.endReceive(off)
            #expect(await settled { await client.state == .offline("Phones are off") })
            socket.endPing(URLError(.networkConnectionLost))
        case .pingSeesTheRefusal:
            socket.endPing(off)
            #expect(await settled { await client.state == .offline("Phones are off") })
            socket.endReceive(off)
        }
        #expect(await settled {
            let scheduled = await client.isRetryScheduled
            return refused.all.count == 1 && !scheduled
        })
        #expect(await client.state == .offline("Phones are off"))
        #expect(refused.all.map(\.code) == [Direct.closeOff], "reported once")
        #expect(opener.attempts.all.count == 1, "no reconnect until the user asks")
        await client.close()
    }

    @Test func cancellingTheHandshakeClosesTheSocketAndSendsNoHello() async throws {
        let socket = HandshakeSocket([])
        let held = Task {
            try await DirectHandshake.run(on: socket, key: SoftwareDeviceKey(), pin: Data(count: 32), claim: PairingClaim(code: "c", name: "n"))
        }
        held.cancel()
        _ = await held.result
        #expect(socket.closed)
        #expect(socket.sent.isEmpty)
    }

    @Test func aCertificatePinTrustsExactlyThatKey() throws {
        let der = try PinningTests.certificate("self-signed")
        let certificate = try #require(SecCertificateCreateWithData(nil, der as CFData))
        var made: SecTrust?
        #expect(SecTrustCreateWithCertificates(certificate, SecPolicyCreateSSL(true, "anything" as CFString), &made) == errSecSuccess)
        let trust = try #require(made)
        let pin = try #require(certificatePin(der: der))
        #expect(ServerTrust.certificate(pin: pin).evaluate(trust) == nil, "a self-signed certificate with the pinned key")
        var other = pin
        other[0] ^= 1
        #expect(ServerTrust.certificate(pin: other).evaluate(trust)?.contains("certificate changed") == true)
    }

    @Test func base64URLRoundTripsWithoutPadding() {
        for count in 0..<40 {
            let data = Data((0..<count).map { UInt8(truncatingIfNeeded: $0 &* 37 &+ 250) })
            #expect(!data.base64URL.contains("=") && !data.base64URL.contains("+") && !data.base64URL.contains("/"))
            #expect(Data(base64URL: data.base64URL) == data)
        }
        #expect(Data(base64URL: "a+b/") == nil)
    }

    @Test func theDeviceKeyIsMadeOnceAndForgottenOnReset() throws {
        let store = InMemoryDeviceKeyStore()
        let first = try store.loadOrCreate()
        #expect(try store.loadOrCreate().publicKey == first.publicKey)
        try store.reset()
        #expect(try store.loadOrCreate().publicKey != first.publicKey)
    }
}
