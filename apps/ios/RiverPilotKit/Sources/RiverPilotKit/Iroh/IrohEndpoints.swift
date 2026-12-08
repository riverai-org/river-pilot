import Foundation

/// Manages this phone's running Iroh endpoints (`IrohClient`), one per paired daemon endpoint ID,
/// along with per-endpoint live `IrohPath` tracking and thread-safe `NWPathMonitor` fan-out.
public final class IrohEndpoints: @unchecked Sendable {
    private let lock = NSLock()
    private let core: PhoneCore
    private let transportKeys: any TransportKeyStore
    private let device: PhoneDeviceInfo
    private let onPathsChanged: @Sendable ([String: IrohPath]) -> Void
    private var running: [String: any IrohClient] = [:]
    private var pairingClient: (any IrohClient)?
    private var pathsByEndpoint: [String: IrohPath] = [:]

    public init(
        core: PhoneCore,
        transportKeys: any TransportKeyStore,
        device: PhoneDeviceInfo,
        onPathsChanged: @escaping @Sendable ([String: IrohPath]) -> Void = { _ in }
    ) {
        self.core = core
        self.transportKeys = transportKeys
        self.device = device
        self.onPathsChanged = onPathsChanged
    }

    /// Returns the running endpoint for `endpointId`, creating one lazily from its per-endpoint
    /// transport key (or generating and persisting a fresh transport key when none is stored).
    public func endpoint(for endpointId: String, key: any DeviceKey) throws -> any IrohClient {
        if let existing = lock.withLock({ running[endpointId] }) {
            return existing
        }
        let secret: Data
        if let saved = try transportKeys.load(endpointId: endpointId) {
            secret = saved
        } else {
            secret = core.newTransportSecret()
            try transportKeys.save(secret, endpointId: endpointId)
        }
        let created = try core.makeClient(secret, key, device)
        let winner: (chosen: any IrohClient, redundant: (any IrohClient)?) = lock.withLock {
            if let existing = running[endpointId] {
                return (existing, created)
            }
            running[endpointId] = created
            return (created, nil)
        }
        winner.redundant?.shutdown()
        return winner.chosen
    }

    /// Installs an already-created `client` (e.g. from a welcomed pairing attempt) as the active
    /// endpoint for `endpointId`. Returns any distinct previous client so the caller can shut it
    /// down once its replaced slot finishes draining.
    @discardableResult
    public func adopt(_ client: any IrohClient, for endpointId: String) -> (any IrohClient)? {
        lock.withLock {
            if pairingClient === client { pairingClient = nil }
            let previous = running[endpointId]
            running[endpointId] = client
            if let previous, previous !== client {
                return previous
            }
            return nil
        }
    }

    /// Registers or clears the active pairing attempt's temporary endpoint so network changes
    /// reach it while waiting for Allow.
    @discardableResult
    public func setPairingClient(_ client: (any IrohClient)?) -> (any IrohClient)? {
        lock.withLock {
            let previous = pairingClient
            pairingClient = client
            if let previous, previous !== client {
                return previous
            }
            return nil
        }
    }

    /// Returns the currently running endpoint for `endpointId`, if any, without creating one.
    public func existing(for endpointId: String) -> (any IrohClient)? {
        lock.withLock { running[endpointId] }
    }

    /// Live Iroh path map keyed by daemon `endpointId`.
    public var paths: [String: IrohPath] {
        lock.withLock { pathsByEndpoint }
    }

    public func path(for endpointId: String) -> IrohPath? {
        lock.withLock { pathsByEndpoint[endpointId] }
    }

    public func recordPath(_ path: IrohPath, for endpointId: String) {
        let snapshot: [String: IrohPath]? = lock.withLock {
            guard pathsByEndpoint[endpointId] != path else { return nil }
            pathsByEndpoint[endpointId] = path
            return pathsByEndpoint
        }
        if let snapshot { onPathsChanged(snapshot) }
    }

    /// Clears the recorded Iroh path for `endpointId` (e.g. after falling back to `wss://`).
    public func leftIroh(endpointId: String) {
        let snapshot: [String: IrohPath]? = lock.withLock {
            guard pathsByEndpoint.removeValue(forKey: endpointId) != nil else { return nil }
            return pathsByEndpoint
        }
        if let snapshot { onPathsChanged(snapshot) }
    }

    public func diagnostics(for endpointId: String) -> IrohDiagnostics? {
        let client = lock.withLock { running[endpointId] }
        return client?.diagnostics()
    }

    /// Notifies every running endpoint (settled pairings and any in-flight pairing attempt) of a
    /// network change. Safe to invoke directly from `NWPathMonitor`'s background queue.
    public func networkChange() {
        let clients: [any IrohClient] = lock.withLock {
            var all: [any IrohClient] = Array(running.values)
            if let pairingClient, !all.contains(where: { $0 === pairingClient }) {
                all.append(pairingClient)
            }
            return all
        }
        for client in clients {
            client.networkChange()
        }
    }

    /// Shuts down the running endpoint for `endpointId` while preserving its transport key.
    public func release(endpointId: String) {
        let result: (client: (any IrohClient)?, snapshot: [String: IrohPath]?) = lock.withLock {
            let removed = running.removeValue(forKey: endpointId)
            let pathChanged = pathsByEndpoint.removeValue(forKey: endpointId) != nil
            return (removed, pathChanged ? pathsByEndpoint : nil)
        }
        if let snapshot = result.snapshot { onPathsChanged(snapshot) }
        result.client?.shutdown()
    }

    /// Shuts down every running endpoint except those whose IDs are in `keeping`, preserving their
    /// transport keys (used when pausing idle connections in the background).
    public func releaseAll(keeping: Set<String> = []) {
        let result: (clients: [any IrohClient], snapshot: [String: IrohPath]?) = lock.withLock {
            let ids = running.keys.filter { !keeping.contains($0) }
            var stopped: [any IrohClient] = []
            var pathChanged = false
            for id in ids {
                if let client = running.removeValue(forKey: id) { stopped.append(client) }
                if pathsByEndpoint.removeValue(forKey: id) != nil { pathChanged = true }
            }
            return (stopped, pathChanged ? pathsByEndpoint : nil)
        }
        if let snapshot = result.snapshot { onPathsChanged(snapshot) }
        for client in result.clients {
            client.shutdown()
        }
    }

    /// Shuts down the endpoint for `endpointId` and deletes its per-endpoint transport key.
    public func forget(endpointId: String) throws {
        release(endpointId: endpointId)
        try transportKeys.clear(endpointId: endpointId)
    }
}
