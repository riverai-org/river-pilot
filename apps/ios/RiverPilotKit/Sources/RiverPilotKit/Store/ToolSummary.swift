import Foundation

/// What a tool call row shows: one line naming what the call did, and, once
/// expanded, each argument and the output. The line is desktop's
/// `toolLabel` (`src/Trace.tsx`); a tool it does not name shows its name.
public struct ToolSummary: Hashable, Sendable {
    public struct Field: Hashable, Sendable {
        public let name: String
        public let value: String
    }

    public let tool: ToolCall
    public let verb: String
    public let object: String

    /// The longest output or field shown before "Show all".
    public static let preview = 1_200

    public var title: String { [verb, object].filter { !$0.isEmpty }.joined(separator: " ") }

    public init(_ tool: ToolCall, state: ItemState) {
        self.tool = tool
        (verb, object) = Self.line(tool.name, Self.arguments(tool.arguments), active: state == .running || state == .pending)
    }

    /// Each non-empty argument by name: a string as written, anything else as indented JSON.
    public var fields: [Field] {
        let arguments = Self.arguments(tool.arguments)
        return arguments.keys.sorted().compactMap { name in
            switch arguments[name] {
            case nil, .null?, .string("")?: return nil
            case .string(let value)?: return Field(name: name, value: value)
            case let value?: return Field(name: name, value: Self.indented(value))
            }
        }
    }

    /// The output, indented when it is a JSON object or array, its values as written.
    public var output: String? {
        guard let output = tool.output else { return nil }
        guard let data = output.data(using: .utf8),
            let value = try? JSONSerialization.jsonObject(with: data),
            value is [String: Any] || value is [Any],
            let indented = try? JSONSerialization.data(withJSONObject: value, options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes])
        else { return output }
        return String(decoding: indented, as: UTF8.self)
    }

    /// `text` cut to `preview` characters at a line end, or `nil` when it is short.
    public static func cut(_ text: String) -> String? {
        guard text.count > preview else { return nil }
        let head = text.prefix(preview)
        return String(head[..<(head.lastIndex(of: "\n") ?? head.endIndex)])
    }

    private static func indented(_ value: JSONValue) -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return (try? encoder.encode(value)).map { String(decoding: $0, as: UTF8.self) } ?? ""
    }

    public static func arguments(_ value: JSONValue) -> [String: JSONValue] {
        if case .string(let text) = value {
            guard let data = text.data(using: .utf8), let parsed = try? JSONCoding.decoder.decode(JSONValue.self, from: data) else {
                return ["raw": value]
            }
            return parsed.objectValue ?? [:]
        }
        return value.objectValue ?? [:]
    }

    private static func line(_ name: String, _ a: [String: JSONValue], active: Bool) -> (String, String) {
        func str(_ key: String) -> String { a[key]?.stringValue ?? "" }
        func tense(_ present: String, _ past: String) -> String { active ? present : past }
        func base(_ path: String) -> String { path.split(separator: "/").last.map(String.init) ?? path }
        func pr(_ url: String) -> String {
            guard let range = url.range(of: #"/pull/\d+"#, options: .regularExpression) else { return "PR" }
            return "PR #\(url[range].dropFirst(6))"
        }
        switch name {
        case "bash", "shell":
            let command = preview(a["command"]).split(whereSeparator: \.isWhitespace).joined(separator: " ")
            let description = str("description").trimmingCharacters(in: .whitespacesAndNewlines)
            return ([description, String(command.prefix(90)), "Command"].first { !$0.isEmpty } ?? "", "")
        case "search": return (tense("Searching", "Searched"), str("query"))
        case "open_page": return (tense("Reading", "Read"), str("url"))
        case "web_search": return (tense("Searching the web for", "Searched the web for"), str("query"))
        case "code_execution": return (tense("Running code", "Ran code"), "")
        case "read_file":
            let offset = a["offset"]?.numberValue, limit = a["limit"]?.numberValue
            func whole(_ value: Double) -> String { Int(exactly: value).map(String.init) ?? String(value) }
            let start = offset ?? 1
            let range = offset != nil || limit != nil ? " L\(whole(start))–\(whole(start + (limit ?? 0)))" : ""
            return (tense("Reading", "Read"), base(str("path")) + range)
        case "edit_file":
            var paths: [String] = []
            for path in [a["path"]] + (a["edits"]?.arrayValue ?? []).map({ $0["path"] }) {
                if let path = path?.stringValue, !path.isEmpty, !paths.contains(path) { paths.append(path) }
            }
            return (tense("Editing", "Edited"), paths.count > 1 ? "\(paths.count) files" : base(paths.first ?? ""))
        case "write_file": return (tense("Writing", "Wrote"), base(str("path")))
        case "view_image": return (tense("Viewing", "Viewed"), base(str("path")))
        case "skill_use": return (tense("Loading skill", "Loaded skill"), str("name"))
        case "read_thread": return (tense("Reading", "Read"), "thread record")
        case "warp_threads": return (tense("Listing", "Listed"), "warp threads")
        case "create_plan": return (tense("Planning", "Planned"), str("name").isEmpty ? "implementation" : str("name"))
        case "delegate": return (tense("Delegating", "Delegated"), str("title").isEmpty ? "plan" : str("title"))
        case "update_plan": return (tense("Updating", "Updated"), str("name").isEmpty ? "plan" : str("name"))
        case "record_milestone": return (tense("Recording", "Recorded"), str("title").isEmpty ? "result" : str("title"))
        case "attach_pr": return (tense("Attaching", "Attached"), str("url").isEmpty ? "PR" : str("url"))
        case "detach_pr": return (tense("Detaching", "Detached"), str("url").isEmpty ? "PR" : str("url"))
        case "pr_status": return (tense("Checking", "Checked"), pr(str("url")))
        case "watch_pr": return (tense("Watching", "Watched"), pr(str("url")))
        case "pr_check_log": return (tense("Reading log", "Read log"), str("check").isEmpty ? pr(str("url")) : str("check"))
        case "merge_pr": return (tense("Merging", "Merged"), pr(str("url")))
        case "commit": return (tense("Committing", "Committed"), String(str("message").split(separator: "\n").first ?? ""))
        case "warp":
            let labels = [
                "list": "List warps", "create": "Create warp", "dissolve": "Dissolve warp", "assign": "Move thread",
                "spawn": "Start thread", "send": "Send to thread", "wait": "Wait for threads", "finish": "Accept thread result",
                "report": "Report to thread",
            ]
            let op = str("op")
            return (labels[op] ?? "Manage warp", op == "spawn" ? str("title") : op == "create" ? str("name") : "")
        case "ask_question":
            let questions = (a["questions"]?.arrayValue ?? []).map { $0["question"]?.stringValue ?? "" }
            return ("Ask", questions.count > 1 ? "\(questions.count) questions" : questions.first ?? str("question"))
        case "scratchpad": return (tense("Updating scratchpad", "Updated scratchpad"), "")
        case "sleep_thread": return ("Set reminder", str("reminder"))
        case "wake_thread": return ("Cancel reminder", "")
        case "read_activity": return (tense("Reading activity", "Read activity"), "")
        case "create_worktree": return ("Create worktree", str("branch").isEmpty ? base(str("destination")) : str("branch"))
        case "switch_workspace": return ("Switch workspace", base(str("cwd")))
        case "worktrees": return ("List worktrees", "")
        case "ui":
            let labels = ["open_document": "Open document", "set_placement": "Move thread", "set_hold": "Change hold", "set_waiting": "Set what it waits for", "set_title": "Rename thread"]
            let object = [str("title"), base(str("document")), str("placement"), str("hold"), str("waiting_for")].first { !$0.isEmpty } ?? ""
            return (labels[str("action")] ?? "Adjust UI", object)
        default: return (name.isEmpty ? "Tool call" : name, "")
        }
    }

    private static func preview(_ value: JSONValue?) -> String {
        switch value {
        case .string(let text)?: text
        case .array(let values)?: values.map { preview($0) }.joined(separator: " ")
        case .object(let fields)?: fields.keys.sorted().first.map { preview(fields[$0]) } ?? ""
        case .number(let number)?: String(number)
        case .bool(let flag)?: String(flag)
        case .null?, nil: ""
        }
    }
}
