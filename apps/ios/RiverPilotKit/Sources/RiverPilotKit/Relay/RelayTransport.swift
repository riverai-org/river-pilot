import Foundation

/// Transport abstraction consumed by `ThreadStore` and `TurnCache`, implemented by both
/// single-computer `RelayClient` and multi-computer `MultiRelay`.
public protocol RelayTransport: Sendable {
    var updates: AsyncStream<RelayUpdate> { get }
    /// Per-host live connection states (for multi-computer transports). Single-computer
    /// transports may leave this stream empty, in which case `ThreadStore` falls back to its
    /// aggregate `connection` state.
    var hostConnections: AsyncStream<[String: ConnectionState]> { get }
    func start() async
    func close() async
    func reconnectNow() async
    func call(host: String, _ name: String, args: JSONValue) async throws -> JSONValue
}

public extension RelayTransport {
    var hostConnections: AsyncStream<[String: ConnectionState]> {
        AsyncStream { $0.finish() }
    }

    func call(host: String, _ name: String) async throws -> JSONValue {
        try await call(host: host, name, args: [:])
    }
}

/// FIFO async mutex used to serialize multi-step `await` sections inside Swift actors
/// (such as route-transition host-list boundaries and event forwarding in `MultiRelay`).
public final class AsyncMutex: @unchecked Sendable {
    private let lock = NSLock()
    private var locked = false
    private var waiters: [CheckedContinuation<Void, Never>] = []

    public init() {}

    public func withLock<T: Sendable>(
        isolation: isolated (any Actor)? = #isolation,
        _ body: () async throws -> T
    ) async rethrows -> T {
        await acquire()
        defer { release() }
        return try await body()
    }

    private func acquire() async {
        let immediate = lock.withLock {
            if !locked {
                locked = true
                return true
            }
            return false
        }
        if immediate { return }
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            let resumeNow = lock.withLock {
                if !locked {
                    locked = true
                    return true
                }
                waiters.append(continuation)
                return false
            }
            if resumeNow { continuation.resume() }
        }
    }

    private func release() {
        let next: CheckedContinuation<Void, Never>? = lock.withLock {
            if waiters.isEmpty {
                locked = false
                return nil
            }
            return waiters.removeFirst()
        }
        next?.resume()
    }
}
