import Foundation
import os

/// Sends to hosts that list `commands`, kept in one file outside the cache
/// until their host answers, so they outlive the app and no cache limit or
/// Clear cache removes them.
public final class Outbox: Sendable {
    struct Entry: Codable, Equatable, Sendable {
        var host: String
        var send: PendingSend
    }

    static let log = Logger(subsystem: "ai.river.pilot", category: "outbox")

    public let file: URL
    private let writes = DispatchQueue(label: "ai.river.pilot.outbox")
    /// Runs on the writer queue before each write; tests hold a write with it.
    private let beforeWrite: (@Sendable () -> Void)?

    public convenience init(file: URL) {
        self.init(file: file, beforeWrite: nil)
    }

    init(file: URL, beforeWrite: (@Sendable () -> Void)?) {
        self.file = file
        self.beforeWrite = beforeWrite
    }

    /// The sends the file holds, read at launch. A store that replaces
    /// another starts from that store's sends in memory instead
    /// (`ThreadStore.stopHandingOver()`), so it never waits on a write. A
    /// file that does not decode is moved aside, so the next save cannot
    /// replace it, and the error names where.
    func load() throws -> [Entry] {
        guard FileManager.default.fileExists(atPath: file.path) else { return [] }
        let data = try Data(contentsOf: file)
        do {
            return try JSONDecoder().decode([Entry].self, from: data)
        } catch {
            let aside = file.appendingPathExtension("unreadable-\(Int(Date().timeIntervalSince1970))")
            try FileManager.default.moveItem(at: file, to: aside)
            throw OutboxError.unreadable(aside: aside.path, reason: String(describing: error))
        }
    }

    /// Replaces the file off the main thread, so Send shows on the next
    /// frame. Writes land in the order made; `done` hears each one's error,
    /// or `nil`.
    func save(_ entries: [Entry], done: @escaping @Sendable ((any Error)?) -> Void) {
        writes.async { [file, beforeWrite] in
            beforeWrite?()
            do {
                try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
                try JSONEncoder().encode(entries).write(to: file, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
                var values = URLResourceValues()
                values.isExcludedFromBackup = true
                var excluded = file
                try excluded.setResourceValues(values)
                done(nil)
            } catch {
                Self.log.error("writing the outbox \(file.path, privacy: .public): \(String(describing: error), privacy: .public)")
                done(error)
            }
        }
    }

    /// Waits for every write made so far.
    func flushed() async {
        await withCheckedContinuation { continuation in writes.async { continuation.resume() } }
    }
}

enum OutboxError: Error, CustomStringConvertible {
    case unreadable(aside: String, reason: String)

    var description: String {
        switch self {
        case .unreadable(let aside, let reason): "Unsent messages could not be read and were kept in \(aside): \(reason)"
        }
    }
}
