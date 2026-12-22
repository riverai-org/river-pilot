import Foundation

/// A run of work folded to one line: how long it took and what it did,
/// "Worked 3 min · read 6 files · ran 2 commands". Counted from the tool
/// calls' names and arguments; a call the host sent without its tool, as a
/// cached summary does, counts as a tool.
public struct WorkSummary: Hashable, Sendable {
    public private(set) var started: Date?
    public private(set) var ended: Date?
    public private(set) var filesRead = 0
    public private(set) var filesEdited = 0
    public private(set) var commands = 0
    public private(set) var searches = 0
    public private(set) var otherTools = 0
    public private(set) var hasReasoning = false
    /// Something in the run has not finished.
    public private(set) var running = false
    /// The newest call still running, as its one line.
    public private(set) var current: ToolSummary?

    public init(items: [Item], activeTurn: Bool = false) {
        var read: Set<String> = []
        var edited: Set<String> = []
        // Items come in order: the first one's start and the last one's end
        // bound the run, and only those are parsed, so a long run costs no
        // more to label than a short one.
        started = ISODate.parse(items.first(where: { $0.at != nil })?.at)
        ended = items.last(where: { $0.doneAt != nil || $0.at != nil }).flatMap { ISODate.parse($0.doneAt) ?? ISODate.parse($0.at) }
        if activeTurn { running = true }
        for item in items {
            let active = item.state == .running || item.state == .pending
            running = running || active
            if item.kind == .reasoning { hasReasoning = true }
            guard item.kind == .tool else { continue }
            guard let tool = item.tool else {
                otherTools += 1
                continue
            }
            if active { current = ToolSummary(tool, state: item.state) }
            let arguments = ToolSummary.arguments(tool.arguments)
            let paths = ([arguments["path"]] + (arguments["edits"]?.arrayValue ?? []).map { $0["path"] })
                .compactMap { $0?.stringValue }.filter { !$0.isEmpty }
            switch ToolKind(tool.name) {
            case .command: commands += 1
            case .read:
                if paths.isEmpty { otherTools += 1 } else { read.formUnion(paths) }
            case .edit:
                if paths.isEmpty { otherTools += 1 } else { edited.formUnion(paths) }
            case .search, .web: searches += 1
            case .delegate, .plan, .pullRequest, .other: otherTools += 1
            }
        }
        filesRead = read.count
        filesEdited = edited.count
    }

    /// "Worked 3 min", or "Working" while it runs.
    public var title: String {
        if running { return "Working" }
        return duration.map { "Worked \(Self.length($0))" } ?? "Worked"
    }

    /// From the first item's start to the last item's end.
    public var duration: TimeInterval? {
        guard let started, let ended else { return nil }
        return ended.timeIntervalSince(started)
    }

    /// What the run did, each part a phrase: "read 6 files", "ran 2 commands".
    public var parts: [String] {
        func count(_ number: Int, _ verb: String, _ one: String, _ many: String) -> String? {
            number == 0 ? nil : "\(verb) \(number) \(number == 1 ? one : many)"
        }
        return [
            count(filesRead, "read", "file", "files"),
            count(filesEdited, "edited", "file", "files"),
            count(commands, "ran", "command", "commands"),
            count(searches, "ran", "search", "searches"),
            count(otherTools, "used", "tool", "tools"),
        ].compactMap { $0 }
    }

    /// "Worked 3 min · read 6 files · ran 2 commands"; while it runs,
    /// "2 min so far · …" from `now`.
    public func label(now: Date = Date()) -> String {
        let lead: String
        if running {
            lead = started.map { "\(Self.length(now.timeIntervalSince($0))) so far" } ?? "Working"
        } else if parts.isEmpty, hasReasoning {
            lead = duration.map { "Thought \(Self.length($0))" } ?? "Thought"
        } else {
            lead = duration.map { "Worked \(Self.length($0))" } ?? "Worked"
        }
        return ([lead] + parts).joined(separator: " · ")
    }

    /// A length of time in its largest unit: "40 sec", "3 min", "2 hr".
    public static func length(_ seconds: TimeInterval) -> String {
        Duration.seconds(max(1, seconds.rounded())).formatted(
            .units(allowed: [.hours, .minutes, .seconds], width: .abbreviated, maximumUnitCount: 1))
    }
}
