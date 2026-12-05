#if DEBUG
    import Foundation
    import UIKit
    import os

    /// With the launch argument `-hang-watchdog`, a background thread pings
    /// the main queue every 10 ms and records each ping the main thread
    /// answered more than 100 ms late as a stall that started when the ping
    /// was sent. Each stall is a line of `Library/Caches/hang-watchdog.jsonl`:
    /// `{"start": <seconds since 1970>, "ms": <duration>}`. A stall still
    /// going writes a line with `"open": true` each second, so one the app
    /// never leaves is on disk too. In the background it sends no pings, and
    /// a ping sent before the app went to or came back from the background
    /// counts for nothing: suspension is not a stall. Such a ping that
    /// already wrote open lines writes one with `"dropped": true`, which
    /// withdraws them. Debug builds only.
    nonisolated enum HangWatchdog {
        static let threshold: TimeInterval = 0.1
        static let interval: TimeInterval = 0.01

        @MainActor
        static func startIfRequested(arguments: [String] = CommandLine.arguments) {
            guard arguments.contains("-hang-watchdog") else { return }
            let file = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0].appendingPathComponent("hang-watchdog.jsonl")
            let lifecycle = Lifecycle()
            let center = NotificationCenter.default
            center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: nil) { _ in
                lifecycle.set(background: true)
            }
            center.addObserver(forName: UIApplication.willEnterForegroundNotification, object: nil, queue: nil) { _ in
                lifecycle.set(background: false)
            }
            let thread = Thread { watch(file, lifecycle) }
            thread.name = "ai.river.pilot.hang-watchdog"
            thread.qualityOfService = .userInteractive
            thread.start()
        }

        /// Whether the app is in the background, and how many times that changed.
        nonisolated final class Lifecycle: @unchecked Sendable {
            private let lock = NSLock()
            private var changes = 0
            private var background = false

            func set(background: Bool) {
                lock.withLock {
                    self.background = background
                    changes += 1
                }
            }

            var state: (changes: Int, background: Bool) { lock.withLock { (changes, background) } }
        }

        /// One ping of the main queue: the main thread stamps when it ran it,
        /// so a watchdog thread that wakes late does not lengthen the stall.
        nonisolated final class Ping: @unchecked Sendable {
            let sent = DispatchTime.now().uptimeNanoseconds
            let answered = DispatchSemaphore(value: 0)
            private let lock = NSLock()
            private var at: UInt64 = 0

            func answer() {
                lock.withLock { at = DispatchTime.now().uptimeNanoseconds }
                answered.signal()
            }

            /// Seconds from the ping to the main thread running it.
            var late: TimeInterval { lock.withLock { TimeInterval(at - sent) / 1e9 } }
        }

        /// What an answered ping leaves in the file.
        nonisolated enum Finish: Equatable {
            case nothing
            /// It spanned a move to or from the background after writing open lines, which this withdraws.
            case dropped
            case stall(ms: Int)
        }

        /// The one record a ping answered `late` seconds after it was sent
        /// writes: a ping that `spanned` a move to or from the background is
        /// no stall, and withdraws the open lines it wrote, if any.
        static func finish(late: TimeInterval, spanned: Bool, wroteOpen: Bool) -> Finish {
            if spanned { return wroteOpen ? .dropped : .nothing }
            return late > threshold ? .stall(ms: Int(late * 1000)) : .nothing
        }

        private static func watch(_ file: URL, _ lifecycle: Lifecycle) {
            let log = Logger(subsystem: "ai.river.pilot", category: "hang-watchdog")
            FileManager.default.createFile(atPath: file.path, contents: nil)
            guard let handle = try? FileHandle(forWritingTo: file) else {
                log.error("hang watchdog cannot write \(file.path, privacy: .public); not watching")
                return
            }
            log.info("hang watchdog writing stalls over \(Int(threshold * 1000)) ms to \(file.path, privacy: .public)")
            while true {
                let state = lifecycle.state
                guard !state.background else {
                    Thread.sleep(forTimeInterval: interval)
                    continue
                }
                let sent = Date()
                let ping = Ping()
                DispatchQueue.main.async { ping.answer() }
                var wroteOpen = false
                while ping.answered.wait(timeout: .now() + 1) == .timedOut {
                    guard lifecycle.state.changes == state.changes else { continue }
                    let ms = Int((DispatchTime.now().uptimeNanoseconds - ping.sent) / 1_000_000)
                    handle.write(Data("{\"start\":\(sent.timeIntervalSince1970),\"ms\":\(ms),\"open\":true}\n".utf8))
                    wroteOpen = true
                }
                switch finish(late: ping.late, spanned: lifecycle.state.changes != state.changes, wroteOpen: wroteOpen) {
                case .nothing:
                    break
                case .dropped:
                    handle.write(Data("{\"start\":\(sent.timeIntervalSince1970),\"ms\":0,\"dropped\":true}\n".utf8))
                case .stall(let ms):
                    handle.write(Data("{\"start\":\(sent.timeIntervalSince1970),\"ms\":\(ms)}\n".utf8))
                    log.error("main thread stalled \(ms) ms from \(sent.timeIntervalSince1970)")
                }
                Thread.sleep(forTimeInterval: interval)
            }
        }
    }
#endif
