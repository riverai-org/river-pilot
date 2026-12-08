#if os(macOS)
import Foundation
import Testing

@testable import RiverPilotKit

/// The library's phone client against a real river-pilot-daemon over Iroh, on
/// this Mac: `scripts/ios-test.sh direct` starts a daemon in a home of its
/// own with phones allowed on the loopback only (no relays, no lookup), and
/// passes the daemon and that home in `RIVER_PILOT_E2E_IROH_DAEMON` and
/// `RIVER_PILOT_E2E_IROH_HOME`. Each test opens its own code with
/// `river-pilot-daemon pair --json` and answers Allow or Deny on its standard
/// input, as the computer's user does.
@Suite(.serialized, .timeLimit(.minutes(3)))
struct IrohDaemonE2ETests {
    nonisolated static let daemon = ProcessInfo.processInfo.environment["RIVER_PILOT_E2E_IROH_DAEMON"]
    nonisolated static let home = ProcessInfo.processInfo.environment["RIVER_PILOT_E2E_IROH_HOME"]

    private let device = PhoneDeviceInfo(platform: "ios", model: "RiverPilotKit e2e", os: "macOS", appVersion: "e2e")

    private func computer() throws -> TestDaemon {
        TestDaemon(binary: URL(fileURLWithPath: try #require(Self.daemon)), home: URL(fileURLWithPath: try #require(Self.home)))
    }

    /// A phone of its own: a new device key and transport key.
    private func phone() throws -> (client: any IrohClient, key: any DeviceKey) {
        let key = SoftwareDeviceKey()
        return (try PhoneCore.live.makeClient(PhoneCore.live.newTransportSecret(), key, device), key)
    }

    private func link(_ offer: [String: Any]) throws -> IrohPairingLink {
        let text = try #require(offer["link"] as? String)
        guard case .v2(let link) = try PhoneCore.live.parseLink(text) else {
            Issue.record("the daemon's pairing link is not version 2")
            throw CancellationError()
        }
        return link
    }

    /// Dials with `claim` until the computer waits for Allow, and checks
    /// the phone shows the digits the computer shows.
    private func awaitingApproval(
        _ dial: any IrohDial, pairing: PairingSession
    ) async throws -> (digits: String, attempt: String) {
        guard case .awaitingApproval(let digits) = try await dial.next() else {
            Issue.record("the dial was welcomed before Allow")
            throw CancellationError()
        }
        let state = try await pairing.until("awaitingApproval")
        #expect(digits.count == 6 && digits.allSatisfy(\.isNumber), "six digits")
        #expect(state["digits"] as? String == digits, "the phone shows the computer's digits")
        #expect(state["name"] as? String == "RiverPilotKit Iroh e2e")
        #expect(state["platform"] as? String == "ios")
        #expect(state["model"] as? String == device.model)
        return (digits, try #require(state["attempt"] as? String))
    }

    private func refusal(_ dial: any IrohDial) async -> PhoneCoreError? {
        do {
            _ = try await dial.next()
            return nil
        } catch {
            return error as? PhoneCoreError
        }
    }

    @Test(.enabled(if: daemon != nil && home != nil, "run through scripts/ios-test.sh direct"))
    func allowedOnTheComputerItPairsShowingTheSameDigitsThenAnswersWithItsKeyAloneUntilRevoked() async throws {
        let computer = try computer()
        let pairing = try computer.pair()
        defer { pairing.end() }
        let link = try link(try await pairing.offer())
        #expect(!link.daemon.addrs.isEmpty, "with no relays, the link names the computer's addresses")
        let (client, _) = try phone()
        defer { client.shutdown() }

        let dial = client.connect(link.daemon, claim: IrohClaim(code: link.code, name: "RiverPilotKit Iroh e2e"))
        _ = try await awaitingApproval(dial, pairing: pairing)
        pairing.answer("allow")
        guard case .welcomed(let session, let welcome) = try await dial.next() else {
            Issue.record("Allow did not welcome the phone")
            return
        }
        // Kept open, unread, until the computer ends it (below).
        defer { session.shutdown() }
        #expect(!session.hasEnded, "a live session has not ended")
        let paired = try await pairing.until("paired")
        #expect(paired["device"] as? String == welcome.device)
        #expect(welcome.hostId == link.host)
        #expect(welcome.relays.isEmpty, "the computer's own settings: no relays")
        #expect(welcome.lookup == .none)
        #expect(welcome.addrs.contains { link.daemon.addrs.contains($0) }, "its direct addresses")
        #expect(welcome.wss == nil, "a computer that never served wss:// serves none")
        // On a chosen address, it provides for a rollback: where a build from
        // before Iroh would serve wss://, on the endpoint's port, pinned.
        let fallback = try #require(welcome.fallback, "a computer on a chosen address names a rollback's fallback")
        #expect(fallback.url.scheme == "wss" && fallback.url.host == "127.0.0.1")
        #expect(link.daemon.addrs.contains("127.0.0.1:\(fallback.url.port ?? 0)"), "on the endpoint's port")
        #expect(fallback.pin.count == 32)

        // From then on its key alone, as the app's store dials.
        let refusals = Refusals()
        let connector = IrohConnector(client: client, daemon: { link.daemon }, refused: { refusals.add($0) })
        let relay = RelayClient(connector: connector)
        await relay.start()
        try await relay.waitUntilConnected()
        let snapshot = try await relay.call(host: link.host, "snapshot", args: ["retired": false])
        #expect(snapshot["threads"]?.arrayValue != nil)

        let listed = try #require(try computer.phones().first { $0["id"] as? String == welcome.device })
        print("e2e: the daemon lists the phone:", listed.filter { ["platform", "model", "os", "appVersion", "connected", "path", "ip"].contains($0.key) })
        #expect(listed["platform"] as? String == "ios")
        #expect(listed["model"] as? String == device.model)
        #expect(listed["connected"] as? Bool == true)
        #expect(listed["path"] as? String == "direct")

        // Revoked on the computer while connected: closed at once with
        // 4001 `revoked`, which stops the client retrying.
        try computer.run(["phones", "revoke", welcome.device])
        #expect(await waitUntil(.seconds(20)) { refusals.all.contains(DirectRefusal(code: Direct.closeNotPaired, reason: "revoked")) })
        #expect(refusals.all.allSatisfy { $0.code == Direct.closeNotPaired }, "\(refusals.all)")
        await relay.close()
        #expect(try computer.phones().allSatisfy { $0["id"] as? String != welcome.device }, "its row is gone")
        #expect(await waitUntil(.seconds(20)) { session.hasEnded }, "a session the computer closed reads as ended, unread")

        // And its key is not taken again.
        // And its key is not taken again: the computer keeps nothing of it.
        let again = client.connect(link.daemon, claim: nil)
        #expect(await refusal(again) == .closed(code: Direct.closeNotPaired, reason: Direct.Reason.notPaired))
    }

    @Test(.enabled(if: daemon != nil && home != nil, "run through scripts/ios-test.sh direct"))
    func deniedOnTheComputerTheDialEndsWith4005Denied() async throws {
        let computer = try computer()
        let pairing = try computer.pair()
        defer { pairing.end() }
        let link = try link(try await pairing.offer())
        let (client, _) = try phone()
        defer { client.shutdown() }

        let dial = client.connect(link.daemon, claim: IrohClaim(code: link.code, name: "RiverPilotKit Iroh e2e"))
        _ = try await awaitingApproval(dial, pairing: pairing)
        pairing.answer("deny")
        #expect(await refusal(dial) == .closed(code: Direct.closeDenied, reason: Direct.Reason.denied))
        #expect(try computer.phones().isEmpty, "nothing was paired")
    }

    @Test(.enabled(if: daemon != nil && home != nil, "run through scripts/ios-test.sh direct"))
    func cancelledOnThePhoneTheComputerSaysSoAndTheCodeReadsExpired() async throws {
        let computer = try computer()
        let pairing = try computer.pair()
        defer { pairing.end() }
        let link = try link(try await pairing.offer())
        let (client, _) = try phone()
        defer { client.shutdown() }
        let claim = IrohClaim(code: link.code, name: "RiverPilotKit Iroh e2e")

        let dial = client.connect(link.daemon, claim: claim)
        _ = try await awaitingApproval(dial, pairing: pairing)
        dial.cancel()  // closes with 4007 while the connection is open
        // The computer says so at once, with nothing typed.
        _ = try await pairing.until("cancelled")

        // The attempt ended and the code closed: the same code again is
        // refused as expired.
        let again = client.connect(link.daemon, claim: claim)
        #expect(await refusal(again) == .closed(code: Direct.closeCodeRefused, reason: Direct.Reason.expired))
        #expect(try computer.phones().isEmpty)
    }

    @Test(.enabled(if: daemon != nil && home != nil, "run through scripts/ios-test.sh direct"))
    func aSecondPhoneWithTheSameCodeEndsBothWith4005Leaked() async throws {
        let computer = try computer()
        let pairing = try computer.pair()
        defer { pairing.end() }
        let link = try link(try await pairing.offer())
        let (first, _) = try phone()
        defer { first.shutdown() }
        let (second, _) = try phone()
        defer { second.shutdown() }

        let waiting = first.connect(link.daemon, claim: IrohClaim(code: link.code, name: "RiverPilotKit Iroh e2e"))
        _ = try await awaitingApproval(waiting, pairing: pairing)
        let other = second.connect(link.daemon, claim: IrohClaim(code: link.code, name: "Someone else"))
        #expect(await refusal(other) == .closed(code: Direct.closeDenied, reason: Direct.Reason.leaked))
        #expect(await refusal(waiting) == .closed(code: Direct.closeDenied, reason: Direct.Reason.leaked))
        _ = try await pairing.until("leaked")
        #expect(try computer.phones().isEmpty)
    }

    /// Polls an asynchronous real-daemon condition (driven by Rust QUIC I/O,
    /// outside Swift test fakes' `Changes`).
    private func waitUntil(_ limit: Duration, _ condition: @Sendable () -> Bool) async -> Bool {
        let deadline = ContinuousClock.now + limit
        while ContinuousClock.now < deadline {
            if condition() { return true }
            try? await Task.sleep(for: .milliseconds(20))
        }
        return condition()
    }
}

/// Refusals an `IrohConnector` reported, from any thread.
final class Refusals: @unchecked Sendable {
    private let lock = NSLock()
    private var seen: [DirectRefusal] = []

    func add(_ refusal: DirectRefusal) {
        lock.withLock { seen.append(refusal) }
        Changes.shared.record()
    }
    var all: [DirectRefusal] { lock.withLock { seen } }
}

/// A river-pilot-daemon in a home of the test's own, run as its command line.
struct TestDaemon {
    let binary: URL
    let home: URL

    var environment: [String: String] {
        var environment = ProcessInfo.processInfo.environment
        environment["HOME"] = home.path
        environment["RIVER_PILOT_CONFIG_DIR"] = home.appendingPathComponent("config").path
        environment["RIVER_PILOT_DATA_DIR"] = home.appendingPathComponent("data").path
        environment["XDG_STATE_HOME"] = home.appendingPathComponent("state").path
        environment["XDG_RUNTIME_DIR"] = home.appendingPathComponent("run").path
        return environment
    }

    /// Runs `arguments` to the end and returns what it printed; one that
    /// fails throws, with what it said.
    @discardableResult
    func run(_ arguments: [String]) throws -> Data {
        let process = Process()
        process.executableURL = binary
        process.arguments = arguments
        process.environment = environment
        let output = Pipe()
        let errors = Pipe()
        process.standardOutput = output
        process.standardError = errors
        // Its exit as Foundation reports it, at most a minute after it
        // closed its output: a test fails rather than waits for good.
        let exited = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in exited.signal() }
        try process.run()
        let printed = output.fileHandleForReading.readDataToEndOfFile()
        let said = errors.fileHandleForReading.readDataToEndOfFile()
        guard exited.wait(timeout: .now() + 60) == .success else {
            throw DaemonFailed(arguments: arguments, said: "no exit reported a minute after its output ended")
        }
        guard process.terminationStatus == 0 else {
            throw DaemonFailed(arguments: arguments, said: String(decoding: said, as: UTF8.self))
        }
        return printed
    }

    /// The paired phones, as `river-pilot-daemon phones --json` lists them.
    func phones() throws -> [[String: Any]] {
        let status = try JSONSerialization.jsonObject(with: try run(["phones", "--json"])) as? [String: Any]
        return status?["phones"] as? [[String: Any]] ?? []
    }

    /// `river-pilot-daemon pair --json`, running until `end`.
    func pair() throws -> PairingSession {
        try PairingSession(self)
    }

    struct DaemonFailed: Error, CustomStringConvertible {
        let arguments: [String]
        let said: String
        var description: String { "river-pilot-daemon \(arguments.joined(separator: " ")) failed: \(said)" }
    }
}

/// One `river-pilot-daemon pair --json`: its JSON lines as they come, and the
/// answers the test types on its standard input. Read by one test at a
/// time.
final class PairingSession: @unchecked Sendable {
    private let process = Process()
    private let input = Pipe()
    private var lines: AsyncThrowingStream<String, any Error>.Iterator
    private let reader: Task<Void, Never>

    init(_ daemon: TestDaemon) throws {
        let output = Pipe()
        process.executableURL = daemon.binary
        process.arguments = ["pair", "--json"]
        process.environment = daemon.environment
        process.standardInput = input
        process.standardOutput = output
        process.standardError = FileHandle.standardError
        let (stream, continuation) = AsyncThrowingStream<String, any Error>.makeStream()
        lines = stream.makeAsyncIterator()
        try process.run()
        let handle = output.fileHandleForReading
        reader = Task.detached {
            do {
                for try await line in handle.bytes.lines { continuation.yield(line) }
                continuation.finish()
            } catch {
                continuation.finish(throwing: error)
            }
        }
    }

    /// Every line it printed so far, for a failure to show.
    private var printed: [String] = []

    /// The next JSON object it printed; the end of its output is an error.
    func next() async throws -> [String: Any] {
        while true {
            var iterator = lines
            let line = try await iterator.next()
            lines = iterator
            guard let line else { throw Ended(printed: printed) }
            printed.append(line)
            if let object = try? JSONSerialization.jsonObject(with: Data(line.utf8)) as? [String: Any] { return object }
        }
    }

    /// The offer, its first line.
    func offer() async throws -> [String: Any] {
        let line = try await next()
        guard line["link"] != nil else { throw Unexpected(line: "\(line)") }
        return line
    }

    /// Reads lines until the offer reaches `state`; an error is a failure.
    func until(_ state: String) async throws -> [String: Any] {
        while true {
            let line = try await next()
            if line["error"] != nil { throw Unexpected(line: "\(line)") }
            if line["state"] as? String == state { return line }
        }
    }

    /// Types `word` and a newline, as the computer's user answers.
    func answer(_ word: String) {
        input.fileHandleForWriting.write(Data("\(word)\n".utf8))
    }

    /// Closes its input, which denies anything still waiting, and stops it
    /// if it still runs. It does not wait for the exit: Foundation reaps it.
    func end() {
        try? input.fileHandleForWriting.close()
        if process.isRunning { process.terminate() }
        reader.cancel()
    }

    struct Ended: Error, CustomStringConvertible {
        let printed: [String]
        var description: String { "river-pilot-daemon pair --json ended after printing \(printed)" }
    }
    struct Unexpected: Error, CustomStringConvertible {
        let line: String
        var description: String { "river-pilot-daemon pair --json printed \(line)" }
    }
}
#endif
