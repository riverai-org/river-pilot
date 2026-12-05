import Foundation

/// The paired River Pilot's two paths, picked on each dial. A pairing that moved
/// to Iroh (`.irohFirst`) dials Iroh, and only when no path reaches the
/// daemon there does the same dial try the older pinned `wss://` path,
/// bounded by its own connect deadline, as today's. A pairing on the older
/// path (`.wss`) dials only that path; the move to Iroh happens beside it
/// (`RelayClient.adopt`). A refusal on Iroh is final for the dial: the older
/// path is never a way around it. An Iroh welcome for another computer or
/// device is treated as Iroh reaching nothing.
public final class PairedConnector: RiverPilotConnector {
    public enum Route: Sendable, Equatable {
        case irohFirst
        case wss
    }

    private let route: @Sendable () -> Route
    private let iroh: @Sendable () -> (any RiverPilotConnector)?
    private let olderPath: @Sendable () -> (any RiverPilotConnector)?
    private let fellBack: @Sendable () -> Void
    private let timing: RelayTiming
    private let sleep: @Sendable (Duration) async throws -> Void

    /// `route`, `iroh` and `olderPath` are asked on each dial, so a path
    /// learned meanwhile (a welcome naming where `wss://` is) is used
    /// without a new store. `fellBack` hears, before the older path is
    /// dialled, that Iroh reached nothing.
    public init(
        route: @escaping @Sendable () -> Route,
        iroh: @escaping @Sendable () -> (any RiverPilotConnector)?,
        olderPath: @escaping @Sendable () -> (any RiverPilotConnector)?,
        fellBack: @escaping @Sendable () -> Void = {},
        timing: RelayTiming = RelayTiming(),
        sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) }
    ) {
        self.route = route
        self.iroh = iroh
        self.olderPath = olderPath
        self.fellBack = fellBack
        self.timing = timing
        self.sleep = sleep
    }

    /// The same, with an older path that does not change.
    public convenience init(
        route: @escaping @Sendable () -> Route,
        iroh: @escaping @Sendable () -> (any RiverPilotConnector)?,
        wss: (any RiverPilotConnector)?,
        fellBack: @escaping @Sendable () -> Void = {},
        timing: RelayTiming = RelayTiming(),
        sleep: @escaping @Sendable (Duration) async throws -> Void = { try await Task.sleep(for: $0) }
    ) {
        self.init(route: route, iroh: iroh, olderPath: { wss }, fellBack: fellBack, timing: timing, sleep: sleep)
    }

    /// `.transport` while Iroh comes first: `RelayClient` sets no deadline,
    /// and the older path, when tried, brings its own.
    public var liveness: Liveness {
        route() == .irohFirst && iroh() != nil ? .transport : .pinged
    }

    public func connect() async throws -> any RiverPilotConnection {
        let wss = olderPath()
        if route() == .irohFirst, let iroh = iroh() {
            do {
                return try await iroh.connect()
            } catch PhoneCoreError.unreachable(let reason) {
                guard let wss else { throw PhoneCoreError.unreachable(reason) }
                fellBack()
                return try await withDeadline(timing.connectTimeout) { try await wss.connect() }
            } catch PhoneCoreError.invalidInput(let reason) {
                // A saved Iroh address the library refuses to dial must never
                // skip the pinned wss:// fallback or brick reconnects when one
                // exists. Refusals (4001/4004/4005) are `.closed` and stay final.
                guard let wss else { throw PhoneCoreError.invalidInput(reason) }
                fellBack()
                return try await withDeadline(timing.connectTimeout) { try await wss.connect() }
            } catch let mismatch as IrohWelcomeMismatch {
                // Iroh reached a computer, but not this pairing's: as when it
                // reaches nothing, the older path, and Iroh waits.
                guard let wss else { throw mismatch }
                fellBack()
                return try await withDeadline(timing.connectTimeout) { try await wss.connect() }
            }
        }
        guard let wss else { throw PhoneCoreError.invalidInput("This phone’s pairing names no way to reach its River Pilot. Pair again.") }
        return try await wss.connect()
    }

    public func resume(_ connection: any RiverPilotConnection) async throws -> (any RiverPilotConnection)? {
        if connection.liveness == .transport, let iroh = iroh() {
            return try await iroh.resume(connection)
        }
        try await connection.ping()
        return nil
    }

    private func withDeadline<T: Sendable>(_ limit: Duration, _ work: @escaping @Sendable () async throws -> T) async throws -> T {
        try await withThrowingTaskGroup(of: T.self) { group in
            defer { group.cancelAll() }
            group.addTask { try await work() }
            group.addTask { [sleep] in
                try await sleep(limit)
                throw RelayError.connectTimedOut(seconds: Int(limit.components.seconds))
            }
            return try await group.next()!
        }
    }
}
