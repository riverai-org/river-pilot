import Foundation
import Network
import Security

/// Opens WebSockets to a River Pilot daemon with Network framework, trusting
/// exactly the certificate key the pairing pinned.
///
/// Not URLSession: App Transport Security does not let an app accept a
/// self-signed certificate for a domain name through URLSession, whatever
/// its delegate decides, and a phone reaches its River Pilot by name (a Tailscale
/// MagicDNS name, say). ATS does not apply to Network framework, which here
/// runs TLS 1.2 or later with this pin as the only trust: no system roots,
/// no fallback.
public final class NetworkWebSocketOpener: WebSocketOpener {
    /// The largest message the phone takes in: a quarter of its physical
    /// memory, what it can hold with room for decoding. A River Pilot that
    /// announces more ends this one connection instead of the app; any
    /// message the phone can hold is taken.
    public static let maximumMessageSize = Int(clamping: ProcessInfo.processInfo.physicalMemory / 4)

    private let pin: Data

    public init(pin: Data) {
        self.pin = pin
    }

    public func open(_ request: URLRequest) async throws -> any WebSocketConnection {
        guard let url = request.url, url.scheme == "wss", url.host != nil else {
            throw RelayError.insecureURL(request.url ?? URL(fileURLWithPath: "/"))
        }
        let queue = DispatchQueue(label: "ai.river.pilot.direct-socket")
        let rejection = Rejection()
        let tls = NWProtocolTLS.Options()
        sec_protocol_options_set_min_tls_protocol_version(tls.securityProtocolOptions, .TLSv12)
        let pin = self.pin
        sec_protocol_options_set_verify_block(
            tls.securityProtocolOptions,
            { _, trust, complete in
                let reason = ServerTrust.certificate(pin: pin).evaluate(sec_trust_copy_ref(trust).takeRetainedValue())
                if let reason { rejection.set(reason) }
                complete(reason == nil)
            }, queue)
        let websocket = NWProtocolWebSocket.Options()
        websocket.autoReplyPing = true
        websocket.maximumMessageSize = Self.maximumMessageSize
        let parameters = NWParameters(tls: tls)
        parameters.defaultProtocolStack.applicationProtocols.insert(websocket, at: 0)
        let connection = NWConnection(to: .url(url), using: parameters)
        let socket = NetworkWebSocketConnection(connection: connection, queue: queue)
        do {
            try await socket.awaitReady()
        } catch {
            connection.cancel()
            if let reason = rejection.reason { throw RelayError.certificateRejected(reason) }
            throw error
        }
        return socket
    }
}

/// Why the pin refused a certificate, written on the TLS queue.
private final class Rejection: @unchecked Sendable {
    private let lock = NSLock()
    private var held: String?

    var reason: String? { lock.withLock { held } }
    func set(_ reason: String) { lock.withLock { held = reason } }
}

final class NetworkWebSocketConnection: WebSocketConnection, @unchecked Sendable {
    private let connection: NWConnection
    private let queue: DispatchQueue

    init(connection: NWConnection, queue: DispatchQueue) {
        self.connection = connection
        self.queue = queue
    }

    deinit { connection.cancel() }

    /// Starts the connection and returns once the WebSocket is open.
    func awaitReady() async throws {
        let once = Once()
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, any Error>) in
                once.set(continuation)
                connection.stateUpdateHandler = { state in
                    switch state {
                    case .ready: once.resume(nil)
                    case .failed(let error): once.resume(error)
                    case .waiting(let error): once.resume(error)
                    case .cancelled: once.resume(CancellationError())
                    default: break
                    }
                }
                connection.start(queue: queue)
            }
        } onCancel: {
            connection.cancel()
        }
    }

    func send(_ text: String) async throws {
        let metadata = NWProtocolWebSocket.Metadata(opcode: .text)
        let context = NWConnection.ContentContext(identifier: "text", metadata: [metadata])
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, any Error>) in
            connection.send(
                content: Data(text.utf8), contentContext: context, isComplete: true,
                completion: .contentProcessed { error in
                    if let error { continuation.resume(throwing: error) } else { continuation.resume() }
                })
        }
    }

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
            case .text, .binary:
                return String(decoding: data ?? Data(), as: UTF8.self)
            case .close:
                throw WebSocketClosed(
                    code: Self.code(metadata?.closeCode), reason: String(decoding: data ?? Data(), as: UTF8.self))
            case .none:
                // The connection ended without a close frame.
                throw RelayError.closed
            default:
                continue
            }
        }
    }

    private static func code(_ code: NWProtocolWebSocket.CloseCode?) -> Int {
        switch code {
        case .protocolCode(let code): Int(code.rawValue)
        case .applicationCode(let code): Int(code)
        case .privateCode(let code): Int(code)
        case nil: 1005
        @unknown default: 1005
        }
    }

    func ping() async throws {
        let metadata = NWProtocolWebSocket.Metadata(opcode: .ping)
        let once = Once()
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, any Error>) in
            once.set(continuation)
            metadata.setPongHandler(queue) { error in
                once.resume(error)
            }
            let context = NWConnection.ContentContext(identifier: "ping", metadata: [metadata])
            connection.send(
                content: Data(), contentContext: context, isComplete: true,
                completion: .contentProcessed { error in
                    if let error { once.resume(error) }
                })
        }
    }

    func close() {
        connection.cancel()
    }
}

/// A continuation resumed once, however many callbacks try; a result that
/// comes before the continuation is kept for it.
private final class Once: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<Void, any Error>?
    private var done = false
    private var early: (any Error)??

    func set(_ continuation: CheckedContinuation<Void, any Error>) {
        let ready: (any Error)?? = lock.withLock {
            if let early { return early }
            self.continuation = continuation
            return nil
        }
        guard let ready else { return }
        if let error = ready { continuation.resume(throwing: error) } else { continuation.resume() }
    }

    func resume(_ error: (any Error)?) {
        let waiting: CheckedContinuation<Void, any Error>? = lock.withLock {
            guard !done else { return nil }
            done = true
            guard let continuation else {
                early = .some(error)
                return nil
            }
            self.continuation = nil
            return continuation
        }
        guard let waiting else { return }
        if let error { waiting.resume(throwing: error) } else { waiting.resume() }
    }
}
