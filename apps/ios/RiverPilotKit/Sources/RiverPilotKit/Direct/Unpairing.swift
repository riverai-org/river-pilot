import Foundation

/// Tells a River Pilot this phone forgot it: one dial with the key alone, then
/// the `unpair` call. Each attempt is one dial and ends when that dial
/// does; nothing here retries, and nothing waits on a clock of its own
/// beyond what the connection already has (`RelayClient`'s on the
/// `wss://` path, QUIC's idle timeout on Iroh).
public enum Unpairing {
    /// Whether the River Pilot now knows this phone is gone: it answered
    /// `unpair`, or refused the phone as not paired (4001).
    public static func tell(host: String, through connector: any RiverPilotConnector, refusal: @escaping @Sendable () -> DirectRefusal?)
        async -> Bool
    {
        let relay = RelayClient(connector: connector)
        let updates = relay.updates
        let told: Bool = await withTaskCancellationHandler {
            await relay.start()
            // Keep draining `updates` while `unpair` is in flight so a busy
            // River Pilot's events never fill the bounded update buffer ahead of
            // the `unpair` result frame.
            let (ready, signal) = AsyncStream<Bool>.makeStream()
            let drain = Task {
                var signalled = false
                for await update in updates {
                    guard !signalled else { continue }
                    switch update {
                    case .state(.open):
                        signalled = true
                        signal.yield(true)
                        signal.finish()
                    case .state(.offline):
                        signalled = true
                        signal.yield(false)
                        signal.finish()
                    default:
                        continue
                    }
                }
                if !signalled { signal.finish() }
            }
            defer { drain.cancel() }
            var wait = ready.makeAsyncIterator()
            guard await wait.next() == true else {
                return refusal()?.code == Direct.closeNotPaired
            }
            do {
                _ = try await relay.call(host: host, "unpair")
                return true
            } catch {
                return refusal()?.code == Direct.closeNotPaired
            }
        } onCancel: {
            Task { await relay.close() }
        }
        await relay.close()
        return told
    }
}
