import RiverPilotKit
import Foundation

/// What `river-pilot-fake-host` does with a warp move or rename the phone sends:
/// it changes the snapshot it serves as the desktop does
/// (`Store::reorder_warp`, `update_warp`) and lists the events the desktop
/// sends for it, each as its event name and payload.
public enum FixtureArrangement {
    public struct Change: Sendable {
        public var snapshot: JSONValue
        public var events: [(event: String, payload: JSONValue)]
    }

    /// The snapshot `host` serves after `action`, and its events; `nil` for
    /// an action that arranges nothing, or names a thread outside the warp it
    /// moves.
    public static func apply(_ action: JSONValue, to served: JSONValue, of host: String) -> Change? {
        guard case .object(var snapshot) = served, let warp = action["warp"]?.stringValue else { return nil }
        var events: [(event: String, payload: JSONValue)] = []
        switch action["action"]?.stringValue {
        case "move_warp":
            let placement = action["placement"]?.stringValue ?? "active"
            var threads = snapshot["threads"]?.arrayValue ?? []
            let inPlacement = threads.indices
                .filter { (threads[$0]["placement"]?.stringValue ?? "active") == placement }
                .sorted {
                    (threads[$0]["position"]?.numberValue ?? 0, threads[$0]["id"]?.stringValue ?? "")
                        < (threads[$1]["position"]?.numberValue ?? 0, threads[$1]["id"]?.stringValue ?? "")
                }
            let members = inPlacement.filter { threads[$0]["warp"]?.stringValue == warp }
            var rest = inPlacement.filter { threads[$0]["warp"]?.stringValue != warp }
            var at = rest.endIndex
            if let before = action["before"]?.stringValue {
                guard let target = rest.firstIndex(where: { threads[$0]["id"]?.stringValue == before }) else { return nil }
                let targetWarp = threads[rest[target]]["warp"]?.stringValue
                at = targetWarp.flatMap { w in rest.firstIndex { threads[$0]["warp"]?.stringValue == w } } ?? target
            }
            rest.insert(contentsOf: members, at: at)
            var moved: [JSONValue] = []
            for (position, index) in rest.enumerated() where threads[index]["position"]?.numberValue != Double(position) {
                guard case .object(var thread) = threads[index], let id = thread["id"]?.stringValue else { continue }
                thread["position"] = .number(Double(position))
                threads[index] = .object(thread)
                moved.append(.object(thread))
                events.append(("river-pilot-event", ["kind": "thread", "threadId": .string(id), "thread": .object(thread)]))
            }
            snapshot["threads"] = .array(threads)
            // The phone orders the list by the sidebar rows, so they move too.
            if let sidebar = FixtureSidebar.follow(moved, of: host, in: &snapshot) { events.append(("river-pilot-event", sidebar)) }
        case "update_warp":
            guard let name = action["name"]?.stringValue else { return nil }
            let warps: [JSONValue] = (snapshot["warps"]?.arrayValue ?? []).map { entry in
                guard case .object(var fields) = entry, fields["id"]?.stringValue == warp else { return entry }
                fields["name"] = .string(name)
                return .object(fields)
            }
            snapshot["warps"] = .array(warps)
            events.append(("river-pilot-warps", .array(warps)))
        default:
            return nil
        }
        return Change(snapshot: .object(snapshot), events: events)
    }
}
