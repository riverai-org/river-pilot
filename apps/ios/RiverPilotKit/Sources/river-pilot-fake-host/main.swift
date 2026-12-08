import RiverPilotFixtureHost
import RiverPilotKit
import CryptoKit
import Foundation
import Network
import Security

/// A River Pilot host for tests: serves the app on loopback as a River Pilot daemon
/// does in direct mode, answers calls from `apps/ios/Fixtures`, records
/// every call, and takes orders over a loopback HTTP control port.
///
///     river-pilot-fake-host --identity IDENTITY.p12 --password PASSWORD --pin PIN \
///         [--port N] [--control N] [--ports-file FILE] [--parent-pid PID] [--fixtures DIR] [--synthetic SEED]
///
/// The phone side is the daemon's (`crates/relay-protocol/src/direct.rs`):
/// `wss://127.0.0.1:<port>/client` with the certificate in IDENTITY (a
/// PKCS #12 file `scripts/ios-test.sh` makes with openssl), then a
/// challenge, the phone's signed hello and a welcome, then the client
/// frames. PIN is the base64url SHA-256 of the certificate's
/// SubjectPublicKeyInfo, as openssl computed it; the host refuses to start
/// when RiverPilotKit reads another pin from the certificate. Any device key is
/// admitted whose hello signature verifies over the nonce and that pin; a
/// hello that pairs must carry a code a `/link` minted, once.
///
/// Both ports are ones the system picks unless `--port` and `--control` name
/// them; once both listen, the host logs them and writes them to
/// `--ports-file` as `phone=<port>` and `control=<port>` lines. With
/// `--parent-pid`, the host exits once that process has, even when it was
/// killed outright and could not stop the host: `ios-test.sh` passes its
/// own pid.
///
/// `--synthetic SEED` answers from a `SyntheticHost` made from SEED, a
/// store of a heavy user's shape, instead of the fixtures. A fixtures
/// directory may hold `transcripts.json`, a transcript page for each thread
/// by its ID, served in place of the one fixture page. `move_warp` and
/// `update_warp` change the snapshot it serves, as a desktop's would, and
/// send the events a desktop sends for them, until /reset.
///
/// Control:
///     GET  /link         a pairing link with a fresh code: {"link": "river-pilot://pair?…"}
///     POST /event        body: one `event` frame payload wrapper {"event":..,"payload":..}
///     POST /events/<n>   replays fixture events[0..<n] (events.json order)
///     POST /disconnect   closes every phone's socket and refuses new ones until /connect
///     POST /connect      takes phones again
///     GET  /calls        every call received so far, as a JSON array
///     POST /reset        clears recorded calls
///     POST /fail/<call>  make <call> answer with an error until /reset
///     POST /hold/<call>  keep each answer to <call> until /release, until /reset
///     POST /release      sends the answers /hold kept
///     POST /release/<n>  sends the oldest <n> of them
///     POST /history/<n>  the fixture thread's pages hold <n> replies, 40 a page, and its snapshot no items, until /reset
///     POST /thread/<id>/status/<status>   emits a status event for a fixture thread
///     GET  /synthetic    the synthetic host's ids: {host, largest, live, active}
///     POST /live/<seconds>/<per-minute>   streams synthetic events for that long, at that rate
///     POST /replay       the fixture thread's pages hold `replay/busy-thread.json` but its newest 300 items, until /reset
///     POST /replay/<per-minute>   appends those 300 items to the fixture thread at that rate
///     POST /mark/<name>  records that a scenario step starts now; GET /marks lists them
struct Options {
    var port: UInt16 = 0
    var control: UInt16 = 0
    var portsFile: URL?
    var identity: URL?
    var password = ""
    var pin: Data?
    var fixtures: URL
    var hostId = "0f6a0d1e-6c1f-4f1e-9d58-2a9a8b1c2d3e"
    var name = "Fixture Mac"
    var synthetic: UInt64?
    var parent: pid_t?

    static func parse(_ arguments: [String]) -> Options {
        var options = Options(fixtures: defaultFixtures())
        var iterator = arguments.dropFirst().makeIterator()
        while let argument = iterator.next() {
            switch argument {
            case "--port": options.port = UInt16(iterator.next()!)!
            case "--control": options.control = UInt16(iterator.next()!)!
            case "--ports-file": options.portsFile = URL(fileURLWithPath: iterator.next()!)
            case "--identity": options.identity = URL(fileURLWithPath: iterator.next()!)
            case "--password": options.password = iterator.next()!
            case "--pin": options.pin = Data(base64URL: iterator.next()!)
            case "--fixtures": options.fixtures = URL(fileURLWithPath: iterator.next()!)
            case "--host-id": options.hostId = iterator.next()!
            case "--name": options.name = iterator.next()!
            case "--synthetic": options.synthetic = UInt64(iterator.next()!)!
            case "--parent-pid": options.parent = pid_t(iterator.next()!)!
            default:
                fail("unknown argument \(argument)")
            }
        }
        return options
    }

    static func defaultFixtures() -> URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent("Fixtures")
    }
}

final class Fixtures: @unchecked Sendable {
    let snapshot: JSONValue
    let transcriptPage: JSONValue
    /// Each thread's page, when the directory holds `transcripts.json`.
    let transcripts: [String: JSONValue]
    /// The `dashboard` answer, when the directory holds `dashboard.json`; an empty one otherwise.
    let dashboard: JSONValue?
    let events: [JSONValue]
    /// A long, busy thread's items, oldest first, with invented text.
    let replay: [JSONValue]

    init(directory: URL) throws {
        func load(_ name: String) throws -> JSONValue {
            try JSONCoding.decoder.decode(JSONValue.self, from: Data(contentsOf: directory.appendingPathComponent(name)))
        }
        snapshot = try load("result_snapshot.json")["result"]!
        transcriptPage = try load("result_transcript_page.json")["result"]!
        let pages = directory.appendingPathComponent("transcripts.json")
        transcripts = FileManager.default.fileExists(atPath: pages.path) ? try load("transcripts.json").objectValue ?? [:] : [:]
        let board = directory.appendingPathComponent("dashboard.json")
        dashboard = FileManager.default.fileExists(atPath: board.path) ? try load("dashboard.json") : nil
        events = try load("events.json").arrayValue!
        replay = try load("replay/busy-thread.json").arrayValue!
    }
}

/// The host's side of the phones' sockets.
actor HostSession {
    private let options: Options
    private let fixtures: Fixtures
    /// The pin of the certificate the phones see, which every hello signs.
    private let pin: Data
    /// The port phones connect to, once the listener has one.
    private var phonePort: UInt16 = 0
    /// Sockets still in the handshake, and admitted ones, which events reach.
    private var opening: [ObjectIdentifier: PhoneSocket] = [:]
    private var phones: [ObjectIdentifier: PhoneSocket] = [:]
    /// Whether new sockets are taken: false between /disconnect and /connect.
    private var accepting = true
    /// Pairing codes a `/link` minted and no hello has spent yet.
    private var codes: Set<String> = []
    private(set) var calls: [JSONValue] = []
    private var failing: Set<String> = []
    /// Messages sent to the host, which its transcript pages carry from then on.
    private var accepted: [JSONValue] = []
    /// Replies the fixture thread's transcript pages hold instead of its fixture page; 0 for the fixture page.
    private var history = 0
    private var holding: Set<String> = []
    private var held: [(PhoneSocket, String)] = []
    private var synthetic: SyntheticHost?
    private var live: Task<Void, Never>?
    private(set) var marks: [JSONValue] = []
    /// After /replay, the fixture thread's items; its pages hold the first `replayed`.
    private var replayItems: [JSONValue] = []
    private var replayed = 0
    /// The fixture snapshot after the warp moves and renames the phone sent.
    private var arranged: JSONValue?

    init(options: Options, fixtures: Fixtures, pin: Data) {
        self.options = options
        self.fixtures = fixtures
        self.pin = pin
        synthetic = options.synthetic.map { SyntheticHost(seed: $0, hostId: options.hostId) }
    }

    var syntheticIds: JSONValue {
        guard let synthetic else { return ["error": "this host was not started with --synthetic"] }
        return [
            "host": .string(synthetic.hostId), "largest": .string(synthetic.largest.id),
            "live": .array(synthetic.threads.filter(\.live).map { .string($0.id) }),
            "active": .array(synthetic.threads.filter { $0.placement == "active" }.map { .string($0.id) }),
        ]
    }

    func mark(_ name: String) {
        let at = Date().timeIntervalSince1970
        marks.append(["name": .string(name), "at": .number(at)])
        log("mark \(name) at \(at)")
    }

    /// Streams the synthetic host's events at `perMinute` for `seconds`, and
    /// `river-pilot-sync` each second its head moved, as a host's announcer does.
    func stream(seconds: Double, perMinute: Double) {
        live?.cancel()
        live = Task {
            let gap = 60 / max(perMinute, 1)
            let end = Date().addingTimeInterval(seconds)
            var announced = synthetic?.head ?? 0
            var lastAnnounce = Date()
            while !Task.isCancelled, Date() < end {
                for payload in synthetic?.liveEvents() ?? [] { await emit(event: "river-pilot-event", payload: payload) }
                if Date().timeIntervalSince(lastAnnounce) >= 1, let synthetic, synthetic.head != announced {
                    announced = synthetic.head
                    lastAnnounce = Date()
                    await emit(event: "river-pilot-sync", payload: synthetic.announcement)
                }
                try? await Task.sleep(for: .seconds(gap))
            }
            if let synthetic { await emit(event: "river-pilot-sync", payload: synthetic.announcement) }
            log("live events ended")
        }
    }

    private var hostInfo: JSONValue {
        ["id": .string(options.hostId), "name": .string(options.name), "protocol": 1, "version": "fake 0.0.1"]
    }

    func listening(on port: UInt16) {
        phonePort = port
    }

    /// A `river-pilot://pair` link to this host with a fresh one-time code, as
    /// River Pilot's Settings → Phones shows one.
    func link() -> String {
        let code = randomBytes(Direct.codeBytes).base64URL
        codes.insert(code)
        var components = URLComponents()
        components.scheme = "river-pilot"
        components.host = "pair"
        components.queryItems = [
            URLQueryItem(name: "v", value: "1"),
            URLQueryItem(name: "url", value: "wss://127.0.0.1:\(phonePort)/client"),
            URLQueryItem(name: "pin", value: pin.base64URL),
            URLQueryItem(name: "code", value: code),
            URLQueryItem(name: "host", value: options.hostId),
            URLQueryItem(name: "name", value: options.name),
        ]
        return components.string!
    }

    /// A socket the phone listener accepted: refused while the host is
    /// away, else served until it ends.
    func accept(_ connection: NWConnection) {
        guard accepting else {
            connection.cancel()
            return
        }
        let phone = PhoneSocket(connection)
        opening[ObjectIdentifier(phone)] = phone
        Task { await self.serve(phone) }
    }

    /// The daemon's handshake, then the phone's calls until its socket ends.
    private func serve(_ phone: PhoneSocket) async {
        let key = ObjectIdentifier(phone)
        do {
            try await phone.start()
            let nonce = randomBytes(Direct.nonceBytes)
            await phone.send(encode(["type": "challenge", "protocol": .number(Double(Direct.protocolVersion)), "nonce": .string(nonce.base64URL)]))
            let hello = try await phone.receive()
            guard let device = admit(hello, nonce: nonce, on: phone), opening[key] != nil else {
                opening[key] = nil
                return
            }
            await phone.send(encode(["type": "welcome", "device": .string(device), "host": hostInfo]))
            await phone.send(encode(["type": "hosts", "hosts": [hostInfo]]))
            guard opening.removeValue(forKey: key) != nil else { return }
            phones[key] = phone
            log("phone \(device) admitted")
            while true {
                let text = try await phone.receive()
                await received(text, on: phone)
            }
        } catch {
            log("a phone's socket ended: \(error)")
        }
        opening[key] = nil
        phones[key] = nil
        phone.cancel()
    }

    /// The device id for a hello whose signature verifies over `nonce` and
    /// the pin, with a minted code if it pairs; otherwise closes the socket
    /// with the code the daemon would.
    private func admit(_ text: String, nonce: Data, on phone: PhoneSocket) -> String? {
        guard let hello = try? JSONCoding.decoder.decode(JSONValue.self, from: Data(text.utf8)),
            hello["type"]?.stringValue == "hello",
            let publicKey = hello["publicKey"]?.stringValue.flatMap(Data.init(base64URL:)),
            let signature = hello["signature"]?.stringValue.flatMap(Data.init(base64URL:)),
            let key = try? P256.Signing.PublicKey(x963Representation: publicKey),
            let ecdsa = try? P256.Signing.ECDSASignature(derRepresentation: signature),
            key.isValidSignature(ecdsa, for: Direct.signedMessage(nonce: nonce, pin: pin))
        else {
            log("refused a hello that is malformed or whose signature does not verify")
            phone.close(code: UInt16(Direct.closeBadHello), reason: "")
            return nil
        }
        if let claim = hello["pairing"] {
            guard let code = claim["code"]?.stringValue, codes.remove(code) != nil else {
                log("refused a pairing code no /link minted, or one already spent")
                phone.close(code: UInt16(Direct.closeCodeRefused), reason: "")
                return nil
            }
            log("paired \(claim["name"]?.stringValue ?? "a phone") (\(claim["platform"]?.stringValue ?? "?"))")
        }
        return Data(SHA256.hash(data: publicKey)).prefix(16).map { String(format: "%02x", $0) }.joined()
    }

    /// Takes phones again after /disconnect.
    func connect() {
        accepting = true
    }

    /// The host goes away: every phone's socket closes, and new ones are
    /// refused until /connect.
    func disconnect() {
        accepting = false
        for phone in Array(opening.values) + Array(phones.values) { phone.cancel() }
        opening = [:]
        phones = [:]
    }

    func reset() {
        calls = []
        failing = []
        accepted = []
        history = 0
        live?.cancel()
        replayItems = []
        replayed = 0
        holding = []
        held = []
        arranged = nil
    }

    func hold(_ call: String) {
        holding.insert(call)
    }

    /// Sends the answers /hold kept, oldest first: all of them, or the first `count`.
    func release(first count: Int? = nil) async {
        let answers = Array(held.prefix(count ?? held.count))
        held.removeFirst(answers.count)
        for (phone, text) in answers { await phone.send(text) }
    }

    func setHistory(_ count: Int) {
        history = count
    }

    /// The page of `history` replies that ends before seq `before`, oldest first.
    private func historyPage(thread: String, before: Int?) -> JSONValue {
        let end = min(history, (before ?? history + 1) - 1)
        let start = max(1, end - 39)
        let items: [JSONValue] = end < start ? [] : (start...end).map { seq in
            [
                "id": .string("h-\(seq)"), "threadId": .string(thread), "kind": "assistant", "display": "reply", "state": "complete",
                "seq": .number(Double(seq)), "text": .string("History \(seq)\n\nA reply long enough to wrap onto a second line of the conversation."),
            ]
        }
        return ["threadId": .string(thread), "items": .array(items), "before": start > 1 ? .number(Double(start)) : .null]
    }

    /// The page of the replay's history that ends before seq `before`, 100 items, oldest first.
    private func replayPage(thread: String, before: Int?) -> JSONValue {
        let shown = replayItems.prefix(replayed).filter { item in before.map { Int(item["seq"]?.numberValue ?? 0) < $0 } ?? true }
        let page = Array(shown.suffix(100))
        let cursor = page.count < shown.count ? page.first?["seq"] ?? .null : .null
        return ["threadId": .string(thread), "items": .array(page), "related": [], "before": cursor]
    }

    func loadReplay() {
        replayItems = fixtures.replay
        replayed = max(0, replayItems.count - 300)
    }

    /// Appends the replay's held-back items to the fixture thread at `perMinute`, each
    /// assistant reply first as running with half its text, as a host streams it.
    func streamReplay(perMinute: Double) {
        live?.cancel()
        live = Task {
            let gap = 60 / max(perMinute, 1)
            do {
                while replayed < replayItems.count {
                    let item = replayItems[replayed]
                    if item["kind"]?.stringValue == "assistant", case .object(var running) = item, let text = running["text"]?.stringValue {
                        running["state"] = "running"
                        running["text"] = .string(String(text.prefix(text.count / 2)))
                        await emit(event: "river-pilot-event", payload: ["kind": "item", "threadId": item["threadId"]!, "item": .object(running)])
                        try await Task.sleep(for: .seconds(gap / 2))
                    }
                    try Task.checkCancellation()
                    replayed += 1
                    await emit(event: "river-pilot-event", payload: ["kind": "item", "threadId": item["threadId"]!, "item": item])
                    try await Task.sleep(for: .seconds(gap))
                }
            } catch {
                return
            }
            log("replay ended")
        }
    }

    func fail(_ call: String) {
        failing.insert(call)
    }

    private func received(_ text: String, on phone: PhoneSocket) async {
        guard let frame = try? JSONCoding.decoder.decode(JSONValue.self, from: Data(text.utf8)) else { return }
        switch frame["type"]?.stringValue {
        case "call":
            let call = frame["call"]?.stringValue ?? ""
            let own: JSONValue = .string(options.hostId)
            let id = frame["id"] ?? .null
            guard let host = frame["host"]?.stringValue, host == options.hostId else {
                // As the daemon answers a call for a host it is not.
                let error = "This River Pilot is \(options.hostId); it does not serve host \(frame["host"]?.stringValue ?? "")"
                await phone.send(encode(["type": "error", "host": frame["host"] ?? .null, "id": id, "error": .string(error)]))
                return
            }
            calls.append(frame)
            let reply: JSONValue
            if failing.contains(call) {
                reply = ["type": "error", "host": own, "id": id, "error": .string("\(call) failed on purpose")]
            } else if synthetic != nil, let result = syntheticAnswer(call, frame["args"] ?? [:]) {
                switch result {
                case .success(let result): reply = ["type": "result", "host": own, "id": id, "result": result]
                case .failure(let error): reply = ["type": "error", "host": own, "id": id, "error": .string("\(call) failed: \(error)")]
                }
            } else {
                switch call {
                case "snapshot":
                    var snapshot = arranged ?? fixtures.snapshot
                    if history > 0, case .object(var fields) = snapshot {
                        let thread = fixtures.transcriptPage["threadId"]
                        fields["items"] = .array((fields["items"]?.arrayValue ?? []).filter { $0["threadId"] != thread })
                        snapshot = .object(fields)
                    }
                    reply = ["type": "result", "host": own, "id": id, "result": snapshot]
                case "dashboard":
                    reply = [
                        "type": "result", "host": own, "id": id,
                        "result": fixtures.dashboard ?? ["prs": [], "history": [], "totalPRs": 0, "moreHistory": false, "truncated": false],
                    ]
                case "transcript_page":
                    var page = frame["args"]?["threadId"]?.stringValue.flatMap { fixtures.transcripts[$0] } ?? fixtures.transcriptPage
                    if history > 0, let thread = page["threadId"]?.stringValue, frame["args"]?["threadId"]?.stringValue == thread {
                        page = historyPage(thread: thread, before: frame["args"]?["before"]?.numberValue.map { Int($0) })
                    }
                    if !replayItems.isEmpty, let thread = page["threadId"]?.stringValue, frame["args"]?["threadId"]?.stringValue == thread {
                        page = replayPage(thread: thread, before: frame["args"]?["before"]?.numberValue.map { Int($0) })
                    }
                    if let threadId = frame["args"]?["threadId"]?.stringValue, threadId != page["threadId"]?.stringValue {
                        page = ["threadId": .string(threadId), "items": [], "before": .null]
                    }
                    if case .object(var fields) = page {
                        let thread = fields["threadId"]?.stringValue
                        fields["items"] = .array((fields["items"]?.arrayValue ?? []) + accepted.filter { $0["threadId"]?.stringValue == thread })
                        page = .object(fields)
                    }
                    reply = ["type": "result", "host": own, "id": id, "result": page]
                case "command" where accepted.contains(where: { $0["id"] == frame["args"]?["action"]?["request"] }):
                    reply = ["type": "result", "host": own, "id": id, "result": ["repeated": true]]
                case "create_thread":
                    // As the desktop does: the thread exists and holds its first message before the answer.
                    await start(frame["args"] ?? [:])
                    reply = ["type": "result", "host": own, "id": id, "result": ["id": frame["args"]?["id"] ?? .null]]
                case "act", "command", "answer_question", "dismiss_question":
                    reply = ["type": "result", "host": own, "id": id, "result": [:]]
                case "plans":
                    reply = ["type": "result", "host": own, "id": id, "result": ["plans": [], "threads": []]]
                case "plan":
                    reply = ["type": "result", "host": own, "id": id, "result": .null]
                case "read_brief":
                    reply = ["type": "result", "host": own, "id": id, "result": ["briefs": []]]
                case "directory", "sync", "turns":
                    do {
                        let result = try SyncFixtures.result(call, frame["args"] ?? [:])
                        reply = ["type": "result", "host": own, "id": id, "result": result]
                    } catch {
                        reply = ["type": "error", "host": own, "id": id, "error": .string("\(call) has no fixture: \(error)")]
                    }
                default:
                    reply = ["type": "error", "host": own, "id": id, "error": .string("Unknown remote control call: \(call)")]
                }
            }
            if holding.contains(call) {
                held.append((phone, encode(reply)))
            } else {
                await phone.send(encode(reply))
            }
            if call == "act" || call == "command", !failing.contains(call), let action = frame["args"]?["action"], action["action"]?.stringValue == "send",
                let threadId = action["id"]?.stringValue, let request = action["request"]?.stringValue,
                let prompt = action["prompt"]?.stringValue, !accepted.contains(where: { $0["id"]?.stringValue == request })
            {
                let item: JSONValue =
                    synthetic?.accept(thread: threadId, id: request, text: prompt) ?? [
                        "id": .string(request), "threadId": .string(threadId), "kind": "user", "text": .string(prompt), "state": "complete",
                        "seq": .number(Double(1000 + accepted.count)),
                    ]
                accepted.append(item)
                await emit(event: "river-pilot-event", payload: ["kind": "item", "threadId": .string(threadId), "item": item])
            }
            if call == "act", synthetic == nil, !failing.contains(call), let action = frame["args"]?["action"] {
                await arrange(action)
            }
        default:
            break
        }
    }

    /// Applies a warp move or rename to the served snapshot as the desktop
    /// does and sends its events (`FixtureArrangement`).
    private func arrange(_ action: JSONValue) async {
        guard let change = FixtureArrangement.apply(action, to: arranged ?? fixtures.snapshot, of: options.hostId) else {
            log("\(action["action"]?.stringValue ?? "act"): nothing arranged")
            return
        }
        for (event, payload) in change.events { await emit(event: event, payload: payload) }
        arranged = change.snapshot
    }

    /// Starts the thread a phone asks for, as the desktop does, and sends its
    /// events (`FixtureNewThread`).
    private func start(_ args: JSONValue) async {
        guard let change = FixtureNewThread.start(args, in: arranged ?? fixtures.snapshot, of: options.hostId, seq: 1000 + accepted.count) else { return }
        arranged = change.snapshot
        accepted.append(change.item)
        for (event, payload) in change.events { await emit(event: event, payload: payload) }
    }

    private func syntheticAnswer(_ call: String, _ args: JSONValue) -> Result<JSONValue, any Error>? {
        do {
            guard let result = try synthetic?.answer(call, args) else { return nil }
            return .success(result)
        } catch {
            return .failure(error)
        }
    }

    func emit(event: String, payload: JSONValue) async {
        let text = encode(["type": "event", "host": .string(options.hostId), "event": .string(event), "payload": payload])
        for phone in phones.values { await phone.send(text) }
    }

    func replay(count: Int) async {
        for frame in fixtures.events.prefix(count) {
            await emit(event: frame["event"]!.stringValue!, payload: frame["payload"]!)
        }
    }
}

func encode(_ value: JSONValue) -> String {
    String(decoding: try! JSONCoding.encoder.encode(value), as: UTF8.self)
}

func log(_ message: String) {
    FileHandle.standardError.write(Data("river-pilot-fake-host: \(message)\n".utf8))
}

func fail(_ message: String) -> Never {
    log(message)
    exit(2)
}

func randomBytes(_ count: Int) -> Data {
    var generator = SystemRandomNumberGenerator()
    return Data((0..<count).map { _ in UInt8.random(in: .min ... .max, using: &generator) })
}

/// The identity in a PKCS #12 file, loaded into memory only: nothing goes
/// into a keychain.
func loadIdentity(_ file: URL, password: String) -> SecIdentity {
    guard #available(macOS 15.0, *) else { fail("loading an identity without a keychain needs macOS 15 or later") }
    let data: Data
    do {
        data = try Data(contentsOf: file)
    } catch {
        fail("cannot read \(file.path): \(error.localizedDescription)")
    }
    let options: [String: Any] = [kSecImportExportPassphrase as String: password, kSecImportToMemoryOnly as String: true]
    var items: CFArray?
    let status = SecPKCS12Import(data as CFData, options as CFDictionary, &items)
    guard status == errSecSuccess, let item = (items as? [[String: Any]])?.first, let identity = item[kSecImportItemIdentity as String]
    else { fail("cannot load the identity in \(file.path): \(SecCopyErrorMessageString(status, nil) as String? ?? "OSStatus \(status)")") }
    return identity as! SecIdentity
}

/// The pin RiverPilotKit reads from `identity`'s certificate, the one the app
/// checks the certificate against.
func certificatePin(of identity: SecIdentity) -> Data? {
    var certificate: SecCertificate?
    guard SecIdentityCopyCertificate(identity, &certificate) == errSecSuccess, let certificate else { return nil }
    return certificatePin(der: SecCertificateCopyData(certificate) as Data)
}

/// One phone's socket, TLS and WebSocket from Network framework.
final class PhoneSocket: @unchecked Sendable {
    private let connection: NWConnection
    private let queue = DispatchQueue(label: "river-pilot-fake-host.phone")

    struct Ended: Error, CustomStringConvertible {
        let description: String
    }

    init(_ connection: NWConnection) {
        self.connection = connection
    }

    /// Returns once the TLS and WebSocket handshakes are done.
    func start() async throws {
        let once = Once()
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, any Error>) in
            once.set(continuation)
            connection.stateUpdateHandler = { state in
                switch state {
                case .ready: once.resume(nil)
                case .failed(let error), .waiting(let error): once.resume(error)
                case .cancelled: once.resume(Ended(description: "cancelled before it opened"))
                default: break
                }
            }
            connection.start(queue: queue)
        }
    }

    /// Sends one text frame; a socket that has ended drops it.
    func send(_ text: String) async {
        let metadata = NWProtocolWebSocket.Metadata(opcode: .text)
        let context = NWConnection.ContentContext(identifier: "text", metadata: [metadata])
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            connection.send(
                content: Data(text.utf8), contentContext: context, isComplete: true,
                completion: .contentProcessed { _ in continuation.resume() })
        }
    }

    /// The next text frame; throws once the socket ends.
    func receive() async throws -> String {
        while true {
            let (data, metadata) = try await withCheckedThrowingContinuation {
                (continuation: CheckedContinuation<(Data?, NWProtocolWebSocket.Metadata?), any Error>) in
                connection.receiveMessage { data, context, _, error in
                    if let error {
                        continuation.resume(throwing: error)
                        return
                    }
                    let metadata = context?.protocolMetadata(definition: NWProtocolWebSocket.definition) as? NWProtocolWebSocket.Metadata
                    continuation.resume(returning: (data, metadata))
                }
            }
            switch metadata?.opcode {
            case .text, .binary: return String(decoding: data ?? Data(), as: UTF8.self)
            case .close: throw Ended(description: "the phone closed it")
            case .none: throw Ended(description: "it ended without a close")
            default: continue
            }
        }
    }

    /// Closes with a close frame carrying `code`, as the daemon refuses a hello.
    func close(code: UInt16, reason: String) {
        let metadata = NWProtocolWebSocket.Metadata(opcode: .close)
        metadata.closeCode = .privateCode(code)
        let context = NWConnection.ContentContext(identifier: "close", metadata: [metadata])
        connection.send(
            content: Data(reason.utf8), contentContext: context, isComplete: true,
            completion: .contentProcessed { [connection] _ in connection.cancel() })
    }

    /// Drops the socket with no close frame, as a host that went away.
    func cancel() {
        connection.cancel()
    }
}

/// A continuation resumed once, however many state changes try.
final class Once: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<Void, any Error>?
    private var done = false

    func set(_ continuation: CheckedContinuation<Void, any Error>) {
        lock.withLock { self.continuation = continuation }
    }

    func resume(_ error: (any Error)?) {
        let waiting: CheckedContinuation<Void, any Error>? = lock.withLock {
            guard !done, let continuation else { return nil }
            done = true
            self.continuation = nil
            return continuation
        }
        if let error { waiting?.resume(throwing: error) } else { waiting?.resume() }
    }
}

/// The two ports, logged and written to `--ports-file` once both listeners
/// have one: the file appears whole, never half written.
final class Ports: @unchecked Sendable {
    private let lock = NSLock()
    private var phone: UInt16?
    private var control: UInt16?
    private let file: URL?

    init(file: URL?) {
        self.file = file
    }

    func ready(phone: UInt16? = nil, control: UInt16? = nil) {
        let both: (UInt16, UInt16)? = lock.withLock {
            if let phone { self.phone = phone }
            if let control { self.control = control }
            guard let phone = self.phone, let control = self.control else { return nil }
            return (phone, control)
        }
        guard let both else { return }
        log("phones on wss://127.0.0.1:\(both.0)/client, control on http://127.0.0.1:\(both.1)")
        guard let file else { return }
        let partial = file.appendingPathExtension("partial")
        do {
            try Data("phone=\(both.0)\ncontrol=\(both.1)\n".utf8).write(to: partial)
            guard rename(partial.path, file.path) == 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        } catch {
            fail("cannot write \(file.path): \(error)")
        }
    }
}

/// Listens for phones on `wss://127.0.0.1:<port>/client` with `identity`'s
/// certificate, TLS 1.2 or later, as the daemon does.
final class PhoneListener: @unchecked Sendable {
    let listener: NWListener
    let session: HostSession
    private let queue = DispatchQueue(label: "river-pilot-fake-host.phones")

    let ports: Ports

    init(port: UInt16, identity: SecIdentity, session: HostSession, ports: Ports) throws {
        let tls = NWProtocolTLS.Options()
        sec_protocol_options_set_local_identity(tls.securityProtocolOptions, sec_identity_create(identity)!)
        sec_protocol_options_set_min_tls_protocol_version(tls.securityProtocolOptions, .TLSv12)
        let websocket = NWProtocolWebSocket.Options()
        websocket.autoReplyPing = true
        // The daemon refuses an upgrade with an Origin: only a web page sends one.
        websocket.setClientRequestHandler(queue) { _, headers in
            let origin = headers.contains { $0.name.lowercased() == "origin" }
            if origin { log("refused an upgrade with an Origin header") }
            return NWProtocolWebSocket.Response(status: origin ? .reject : .accept, subprotocol: nil)
        }
        let parameters = NWParameters(tls: tls)
        parameters.defaultProtocolStack.applicationProtocols.insert(websocket, at: 0)
        parameters.requiredLocalEndpoint = .hostPort(host: .ipv4(.loopback), port: NWEndpoint.Port(rawValue: port)!)
        parameters.allowLocalEndpointReuse = true
        listener = try NWListener(using: parameters)
        self.session = session
        self.ports = ports
    }

    func start() {
        listener.newConnectionHandler = { [session] connection in
            Task { await session.accept(connection) }
        }
        listener.stateUpdateHandler = { [self] state in
            switch state {
            case .ready:
                guard let port = listener.port?.rawValue else { fail("the phone listener became ready without a port") }
                Task {
                    await session.listening(on: port)
                    ports.ready(phone: port)
                    log("pair with \(await session.link())")
                }
            case .failed(let error), .waiting(let error):
                log("phone listener failed: \(error)")
                exit(1)
            default:
                break
            }
        }
        listener.start(queue: queue)
    }
}

/// A minimal HTTP/1.1 server for the control port.
final class ControlServer: @unchecked Sendable {
    let listener: NWListener
    let session: HostSession

    let ports: Ports

    init(port: UInt16, session: HostSession, ports: Ports) throws {
        let parameters = NWParameters.tcp
        parameters.requiredLocalEndpoint = .hostPort(host: .ipv4(.loopback), port: NWEndpoint.Port(rawValue: port)!)
        listener = try NWListener(using: parameters)
        self.session = session
        self.ports = ports
    }

    func start() {
        listener.newConnectionHandler = { [self] connection in
            connection.start(queue: .global())
            receive(connection, buffer: Data())
        }
        listener.stateUpdateHandler = { [self] state in
            switch state {
            case .ready:
                guard let port = listener.port?.rawValue else { fail("the control listener became ready without a port") }
                ports.ready(control: port)
            case .failed(let error), .waiting(let error):
                log("control listener failed: \(error)")
                exit(1)
            default:
                break
            }
        }
        listener.start(queue: .global())
    }

    private func receive(_ connection: NWConnection, buffer: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 1 << 20) { [self] data, _, complete, error in
            var buffer = buffer
            if let data { buffer.append(data) }
            if let request = parse(buffer) {
                Task {
                    let (status, body) = await handle(request)
                    let head = "HTTP/1.1 \(status)\r\nContent-Type: application/json\r\nContent-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n"
                    connection.send(content: Data((head + body).utf8), completion: .contentProcessed { _ in connection.cancel() })
                }
            } else if complete || error != nil {
                connection.cancel()
            } else {
                receive(connection, buffer: buffer)
            }
        }
    }

    struct Request {
        let method: String
        let path: String
        let body: Data
    }

    private func parse(_ buffer: Data) -> Request? {
        guard let split = buffer.range(of: Data("\r\n\r\n".utf8)) else { return nil }
        let head = String(decoding: buffer[..<split.lowerBound], as: UTF8.self)
        let lines = head.components(separatedBy: "\r\n")
        let parts = lines[0].split(separator: " ")
        guard parts.count >= 2 else { return nil }
        let length = lines.dropFirst().compactMap { line -> Int? in
            let pair = line.split(separator: ":", maxSplits: 1)
            guard pair.count == 2, pair[0].lowercased() == "content-length" else { return nil }
            return Int(pair[1].trimmingCharacters(in: .whitespaces))
        }.first ?? 0
        let body = buffer[split.upperBound...]
        guard body.count >= length else { return nil }
        return Request(method: String(parts[0]), path: String(parts[1]), body: Data(body.prefix(length)))
    }

    private func handle(_ request: Request) async -> (String, String) {
        let segments = request.path.split(separator: "/").map(String.init)
        switch (request.method, segments.first) {
        case ("GET", "link"):
            return ("200 OK", encode(["link": .string(await session.link())]))
        case ("GET", "calls"):
            return ("200 OK", encode(.array(await session.calls)))
        case ("GET", "synthetic"):
            return ("200 OK", encode(await session.syntheticIds))
        case ("GET", "marks"):
            return ("200 OK", encode(.array(await session.marks)))
        case ("POST", "mark") where segments.count == 2:
            await session.mark(segments[1])
        case ("POST", "live") where segments.count == 3:
            guard let seconds = Double(segments[1]), let perMinute = Double(segments[2]) else {
                return ("400 Bad Request", "{\"error\":\"use /live/<seconds>/<per-minute>\"}")
            }
            await session.stream(seconds: seconds, perMinute: perMinute)
        case ("POST", "replay") where segments.count == 1:
            await session.loadReplay()
        case ("POST", "replay") where segments.count == 2:
            await session.streamReplay(perMinute: Double(segments[1]) ?? 20)
        case ("POST", "reset"):
            await session.reset()
        case ("POST", "connect"):
            await session.connect()
        case ("POST", "disconnect"):
            await session.disconnect()
        case ("POST", "fail") where segments.count == 2:
            await session.fail(segments[1])
        case ("POST", "hold") where segments.count == 2:
            await session.hold(segments[1])
        case ("POST", "release") where segments.count == 2:
            await session.release(first: Int(segments[1]) ?? 0)
        case ("POST", "release"):
            await session.release()
        case ("POST", "history") where segments.count == 2:
            await session.setHistory(Int(segments[1]) ?? 0)
        case ("POST", "events") where segments.count == 2:
            await session.replay(count: Int(segments[1]) ?? 0)
        case ("POST", "event"):
            guard let frame = try? JSONCoding.decoder.decode(JSONValue.self, from: request.body),
                let event = frame["event"]?.stringValue, let payload = frame["payload"]
            else { return ("400 Bad Request", "{\"error\":\"body must be {event, payload}\"}") }
            await session.emit(event: event, payload: payload)
        case ("POST", "thread") where segments.count == 4 && segments[2] == "status":
            await session.emit(event: "river-pilot-event", payload: ["kind": "status", "threadId": .string(segments[1]), "status": .string(segments[3])])
            await session.emit(event: "river-pilot-event", payload: [
                "kind": "sidebar", "threadId": "",
                "sidebar": [["id": .string(segments[1]), "status": .string(segments[3])]],
            ])
        default:
            return ("404 Not Found", "{\"error\":\"unknown route \(request.method) \(request.path)\"}")
        }
        return ("200 OK", "{}")
    }
}

let options = Options.parse(CommandLine.arguments)
// Watches the parent before anything else, so a parent that dies while the
// fixtures load still ends the host; the check after registering covers one
// that died before.
let parentWatch = options.parent.map { parent in
    let watch = DispatchSource.makeProcessSource(identifier: parent, eventMask: .exit, queue: .main)
    watch.setEventHandler { fail("the process that started it (\(parent)) ended") }
    watch.resume()
    if kill(parent, 0) != 0, errno == ESRCH { fail("the process that started it (\(parent)) is not running") }
    return watch
}
guard let identityFile = options.identity, let pin = options.pin, pin.count == Direct.pinBytes else {
    fail("usage: river-pilot-fake-host --identity IDENTITY.p12 --password PASSWORD --pin PIN [--port N] [--control N] [--ports-file FILE] [--parent-pid PID] [--fixtures DIR] [--synthetic SEED]")
}
let identity = loadIdentity(identityFile, password: options.password)
guard let read = certificatePin(of: identity), read == pin else {
    fail("the certificate's pin is \(certificatePin(of: identity)?.base64URL ?? "unreadable") to RiverPilotKit and \(pin.base64URL) to --pin")
}
let fixtures = try Fixtures(directory: options.fixtures)
let session = HostSession(options: options, fixtures: fixtures, pin: pin)
let ports = Ports(file: options.portsFile)
let phones = try PhoneListener(port: options.port, identity: identity, session: session, ports: ports)
phones.start()
let control = try ControlServer(port: options.control, session: session, ports: ports)
control.start()
dispatchMain()
