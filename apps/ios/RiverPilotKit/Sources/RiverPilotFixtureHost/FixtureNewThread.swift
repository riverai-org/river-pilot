import RiverPilotKit
import Foundation

/// What `river-pilot-fake-host` does with a `create_thread` the phone sends: it
/// starts the thread in the snapshot it serves as the desktop does, last in
/// its warp or the list and running its first message, and lists the events
/// the desktop sends for it, each as its event name and payload.
public enum FixtureNewThread {
    public struct Change: Sendable {
        public var snapshot: JSONValue
        /// The thread's first message, numbered `seq`.
        public var item: JSONValue
        public var events: [(event: String, payload: JSONValue)]
    }

    /// The snapshot `host` serves with the thread `args` asks for, and its
    /// events; `nil` when `args` lack its id, prompt or request, or the
    /// thread exists.
    public static func start(_ args: JSONValue, in served: JSONValue, of host: String, seq: Int) -> Change? {
        guard case .object(var snapshot) = served, let id = args["id"]?.stringValue,
            let prompt = args["prompt"]?.stringValue, let request = args["request"]?.stringValue,
            case .object(var thread)? = snapshot["threads"]?.arrayValue?.first
        else { return nil }
        var threads = snapshot["threads"]?.arrayValue ?? []
        guard !threads.contains(where: { $0["id"]?.stringValue == id }) else { return nil }
        let warp = args["warp"]?.stringValue
        // As the desktop places it (`Store::create_in`): after its warp's last
        // active thread, moving the active threads after it down; with no
        // warp, or one with no active thread, after every thread.
        func active(_ thread: JSONValue) -> Bool { (thread["placement"]?.stringValue ?? "active") == "active" }
        let inWarp = threads.filter { warp != nil && $0["warp"]?.stringValue == warp && active($0) }.compactMap { $0["position"]?.numberValue }
        let position = inWarp.max().map { $0 + 1 } ?? threads.compactMap { $0["position"]?.numberValue }.max().map { $0 + 1 } ?? 0
        var shifted: [JSONValue] = []
        for index in threads.indices where active(threads[index]) && (threads[index]["position"]?.numberValue ?? 0) >= position {
            if case .object(var other) = threads[index] {
                other["position"] = .number((other["position"]?.numberValue ?? 0) + 1)
                threads[index] = .object(other)
                shifted.append(.object(other))
            }
        }
        let title = prompt.split(separator: "\n").first.map { String($0.prefix(60)) } ?? "New thread"
        let now = ISO8601DateFormatter().string(from: Date())
        for (key, value) in [
            "id": JSONValue.string(id), "title": .string(title), "position": .number(position), "status": "running",
            "activeTurn": true, "unread": false, "placement": "active", "lastUsedAt": .string(now),
            "warp": warp.map(JSONValue.string) ?? .null, "parent": .null, "delegate": false, "delegation": .null,
            "persistent": .null, "sleep": .null, "nudge": .null, "draft": "",
        ] {
            thread[key] = value
        }
        threads.append(.object(thread))
        snapshot["threads"] = .array(threads)
        let item: JSONValue = [
            "id": .string(request), "threadId": .string(id), "kind": "user", "text": .string(prompt), "state": "complete",
            "seq": .number(Double(seq)),
        ]
        // The threads it moved down, then the new thread and its first message, as
        // the desktop sends them.
        var events: [(event: String, payload: JSONValue)] = shifted.map { other in
            ("river-pilot-event", ["kind": "thread", "threadId": other["id"] ?? .null, "thread": other])
        }
        events += [
            ("river-pilot-event", ["kind": "thread", "threadId": .string(id), "thread": .object(thread)]),
            ("river-pilot-event", ["kind": "item", "threadId": .string(id), "item": item]),
        ]
        // The phone orders the list by the sidebar rows: the new thread gets one,
        // and the threads it moved down keep theirs in step.
        if let sidebar = FixtureSidebar.follow(shifted + [.object(thread)], of: host, in: &snapshot) {
            events.append(("river-pilot-event", sidebar))
        }
        return Change(snapshot: .object(snapshot), item: item, events: events)
    }
}
