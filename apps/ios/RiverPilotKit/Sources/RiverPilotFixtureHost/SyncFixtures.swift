import RiverPilotKit
import Foundation

/// A host's answers to the calls of the `river-pilot-sync` cache, from the
/// replies of a real host that `crates/sync/fixtures` holds.
public enum SyncFixtures {
    public static let ship = "11111111-1111-4111-8111-111111111111"

    static let directory = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()  // RiverPilotFixtureHost
        .deletingLastPathComponent()  // Sources
        .deletingLastPathComponent()  // RiverPilotKit
        .deletingLastPathComponent()  // ios
        .deletingLastPathComponent()  // apps
        .deletingLastPathComponent()  // the repository
        .appendingPathComponent("crates/sync/fixtures")

    public static func load(_ name: String) throws -> JSONValue {
        try JSONCoding.decoder.decode(JSONValue.self, from: Data(contentsOf: directory.appendingPathComponent("\(name).json")))
    }

    /// What a host whose log moved on after the fixtures' turns were read
    /// answers a `sync` after `after`: a batch that brings a fourth turn
    /// of `ship`, then the one that ends it. `nil` after any other seq.
    public static func batch(after: JSONValue?) throws -> JSONValue? {
        switch after?.numberValue {
        case 480: return try load("sync-more")
        case 634: return try load("sync-last")
        default: return nil
        }
    }

    /// The result of `directory`, `sync` or `turns`: both directory pages,
    /// a batch that brings nothing for any `sync`, the newest turn of each
    /// thread asked for that the fixtures hold one of, and the two turns
    /// before the newest of `ship`. Any other page of turns is empty.
    public static func result(_ call: String, _ args: JSONValue) throws -> JSONValue {
        let first = try load("directory-next")
        let generation = first["generation"] ?? .null
        switch call {
        case "directory":
            return try args["after"]?.isNull == false ? load("directory-last") : first
        case "sync":
            return ["entries": [], "through": args["after"] ?? 0, "generation": generation, "more": false]
        case "turns":
            if args["threadId"]?.stringValue == ship, args["before"]?.numberValue == 209 {
                return try load("turns-before")
            }
            let asked = args["threadIds"]?.arrayValue ?? []
            let newest = try load("turns-threads")["entries"]?.arrayValue ?? []
            let entries = newest.filter { entry in
                guard let thread = entry["row"]?["thread_id"] else { return false }
                return asked.contains(thread)
            }
            return ["entries": .array(entries), "asOf": first["through"] ?? 0, "generation": generation, "before": .null, "rest": []]
        default:
            throw CocoaError(.fileNoSuchFile)
        }
    }
}
