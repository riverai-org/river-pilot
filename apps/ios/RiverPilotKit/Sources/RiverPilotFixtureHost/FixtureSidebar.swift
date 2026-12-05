import RiverPilotKit
import Foundation

/// The desktop's sidebar rows (`sidebar_thread`) in a snapshot the fake host
/// serves, kept in step with its threads.
enum FixtureSidebar {
    /// The thread fields a sidebar row carries, besides its host.
    private static let fields = ["id", "title", "placement", "position", "warp", "parent", "status", "unread", "compacting"]

    /// Gives each of `threads`, all of them `host`'s own, a row as the
    /// desktop does: an existing row takes the thread's fields and keeps its
    /// owner, and an active or backlog thread without one gets one, owned by
    /// `host`. Returns the sidebar batch the desktop sends phones for the
    /// change (`SidebarChanges`); `nil` when the snapshot has no sidebar rows
    /// or no row changed.
    static func follow(_ threads: [JSONValue], of host: String, in snapshot: inout [String: JSONValue]) -> JSONValue? {
        guard case .array(var rows)? = snapshot["sidebarThreads"] else { return nil }
        var updates: [JSONValue] = []
        for case .object(let thread) in threads {
            guard let id = thread["id"]?.stringValue else { continue }
            let index = rows.firstIndex { $0["id"]?.stringValue == id }
            var row: [String: JSONValue] = ["host": .string(host)]
            if let index, case .object(let existing) = rows[index] {
                row = existing
            } else if !["active", "backlog"].contains(thread["placement"]?.stringValue ?? "active") {
                continue
            }
            for field in fields { if let value = thread[field] { row[field] = value } }
            if let index {
                guard rows[index] != .object(row) else { continue }
                rows[index] = .object(row)
            } else {
                rows.append(.object(row))
            }
            updates.append(["id": .string(id), "thread": .object(row)])
        }
        snapshot["sidebarThreads"] = .array(rows)
        return updates.isEmpty ? nil : ["kind": "sidebar", "threadId": "", "sidebar": .array(updates)]
    }
}
