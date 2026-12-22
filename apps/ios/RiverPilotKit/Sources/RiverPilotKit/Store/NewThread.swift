import Foundation

/// Everything a new thread is started with: its IDs, its computer, its first
/// message, and the options the New Thread sheet offers. A retry sends the
/// same value, so the computer finishes the same thread.
public struct NewThreadRequest: Codable, Equatable, Hashable, Sendable, Identifiable {
    public var host: String
    public var id: String
    public var request: String
    public var prompt: String
    public var warp: String?
    /// The folder explicitly chosen by the user; `nil` leaves the choice to `fallbackCwd` or the computer.
    public var cwd: String?
    /// Implicit default working directory (`defaultFolders[host]` or `"~"`) used when no explicit `cwd`
    /// or existing warp workspace applies; stripped automatically if a legacy host only knows `create_thread`.
    public var fallbackCwd: String?
    public var createWorktree: Bool
    /// The new worktree's branch; sent only with `createWorktree`.
    public var branch: String?
    public var model: String?
    public var effort: String?
    public var contextWindow: Int64?
    /// Files already on the computer (`save_attachment`).
    public var attachments: [Attachment]

    /// The most files one new thread carries.
    public static let attachmentLimit = 4

    public init(
        host: String, id: String, request: String, prompt: String, warp: String? = nil, cwd: String? = nil,
        fallbackCwd: String? = nil,
        createWorktree: Bool = false, branch: String? = nil, model: String? = nil, effort: String? = nil,
        contextWindow: Int64? = nil, attachments: [Attachment] = []
    ) {
        self.host = host
        self.id = id
        self.request = request
        self.prompt = prompt
        self.warp = Self.filled(warp)
        let explicitCwd = Self.filled(cwd)
        self.cwd = explicitCwd
        self.fallbackCwd = explicitCwd == nil ? Self.filled(fallbackCwd) : nil
        self.createWorktree = createWorktree
        self.branch = createWorktree ? Self.filled(branch) : nil
        self.model = Self.filled(model)
        self.effort = Self.filled(effort)
        self.contextWindow = contextWindow
        self.attachments = Array(attachments.prefix(Self.attachmentLimit))
    }

    private static func filled(_ text: String?) -> String? {
        let trimmed = text?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return trimmed.isEmpty ? nil : trimmed
    }

    /// Options explicitly chosen by the user (which must never be silently dropped on a legacy host).
    public var hasExplicitOptions: Bool {
        cwd != nil || createWorktree || model != nil || effort != nil || contextWindow != nil || !attachments.isEmpty
    }

    /// Something beyond the message and its warp is set, which only
    /// `create_thread_with_options` takes.
    public var hasOptions: Bool {
        hasExplicitOptions || fallbackCwd != nil
    }

    /// Copy with `fallbackCwd` cleared so legacy hosts supporting only `create_thread` receive the exact same IDs.
    public var withoutFallbackCwd: NewThreadRequest {
        var copy = self
        copy.fallbackCwd = nil
        return copy
    }

    /// `create_thread`, which every computer that starts threads serves,
    /// unless an option needs the newer call.
    public var call: String { hasOptions ? "create_thread_with_options" : "create_thread" }

    /// The call's arguments (`CreateThreadWithOptionsArgs`, `NewThreadArgs`).
    public var args: JSONValue {
        var args: [String: JSONValue] = ["id": .string(id), "request": .string(request), "prompt": .string(prompt)]
        if let warp { args["warp"] = .string(warp) }
        guard hasOptions else { return .object(args) }
        if let effectiveCwd = cwd ?? fallbackCwd { args["cwd"] = .string(effectiveCwd) }
        if createWorktree {
            args["createWorktree"] = true
            if let branch { args["branch"] = .string(branch) }
        }
        if let model { args["model"] = .string(model) }
        if let effort { args["effort"] = .string(effort) }
        if let contextWindow { args["contextWindow"] = .number(Double(contextWindow)) }
        if !attachments.isEmpty { args["attachments"] = (try? JSONValue(encoding: attachments)) ?? [] }
        return .object(args)
    }
}

/// A new thread its computer has not taken yet: asked for while the computer
/// was away, and sent when it is back.
public struct QueuedThread: Codable, Equatable, Hashable, Sendable, Identifiable {
    public var request: NewThreadRequest
    public var at: Date
    /// Why the computer refused it; it waits for the user to retry or discard it.
    public var error: String?

    public init(request: NewThreadRequest, at: Date, error: String? = nil) {
        self.request = request
        self.at = at
        self.error = error
    }

    public var id: String { request.id }
    public var key: ThreadKey { ThreadKey(host: request.host, thread: request.id) }
}

public enum NewThreadOutcome: Equatable, Sendable {
    /// The computer has the thread.
    case started(ThreadKey)
    /// The computer is away; the thread waits in `ThreadStore.queuedThreads`.
    case queued
}

public enum NewThreadError: Error, LocalizedError, Equatable {
    /// The computer runs a River Pilot from before `create_thread_with_options` or `list_dir`.
    case updateNeeded
    /// The phone could not keep the thread for later.
    case notSaved(String)
    /// The computer did not answer the creation request within the timeout while connected.
    case timedOut

    public var errorDescription: String? {
        switch self {
        case .updateNeeded: "Update River Pilot on that computer to choose a folder, worktree, model or attachments from the phone."
        case .notSaved(let reason): "The thread could not be kept for later: \(reason)"
        case .timedOut: "The computer did not respond in time. Check the connection or retry."
        }
    }

    /// Whether a computer's refusal says it does not know the call at all
    /// (`remote_control.rs`: "Unknown remote control call", "is not supported for linked host").
    public static func isUnknownCall(_ message: String) -> Bool {
        message.contains("Unknown remote control call") || message.contains("not supported")
    }
}

/// One folder on a computer and the folders in it (`list_dir`).
public struct RemoteFolder: Codable, Equatable, Hashable, Sendable {
    public struct Entry: Codable, Equatable, Hashable, Sendable, Identifiable {
        public var name: String
        public var path: String
        public var isGitRepo: Bool

        public init(name: String, path: String, isGitRepo: Bool = false) {
            self.name = name
            self.path = path
            self.isGitRepo = isGitRepo
        }

        private enum CodingKeys: String, CodingKey { case name, path, isGitRepo }

        public init(from decoder: Decoder) throws {
            let container = try decoder.container(keyedBy: CodingKeys.self)
            name = try container.decode(String.self, forKey: .name)
            path = try container.decode(String.self, forKey: .path)
            isGitRepo = try container.decodeIfPresent(Bool.self, forKey: .isGitRepo) ?? false
        }

        public var id: String { path }
    }

    public var path: String
    public var entries: [Entry]

    public init(path: String, entries: [Entry] = []) {
        self.path = path
        self.entries = entries
    }

    /// The folder above this one; `nil` at the top.
    public var parent: String? { Self.parent(of: path) }

    public var name: String { Self.name(of: path) }

    /// The folder above `path`, for `/` and `\` paths alike; `nil` at a root.
    public static func parent(of path: String) -> String? {
        let windows = !path.contains("/") && path.contains("\\")
        let separator: Character = windows ? "\\" : "/"
        var trimmed = Substring(path)
        while trimmed.count > 1, trimmed.last == separator { trimmed.removeLast() }
        guard let cut = trimmed.lastIndex(of: separator) else { return nil }
        let head = trimmed[..<cut]
        if head.isEmpty { return trimmed.count > 1 ? String(separator) : nil }
        // `C:\Users` is under `C:\`, which has nothing above it.
        if windows, head.last == ":" { return trimmed.index(after: cut) == trimmed.endIndex ? nil : String(head) + "\\" }
        if head == "~" || trimmed == "~" { return trimmed == "~" ? nil : "~" }
        return String(head)
    }

    /// The last part of `path`, as a folder pill names it.
    public static func name(of path: String) -> String {
        let parts = path.split(whereSeparator: { $0 == "/" || $0 == "\\" })
        return parts.last.map(String.init) ?? path
    }
}

/// The folders new threads were started in from this phone, newest first, per
/// computer. They stay on the phone.
public enum RecentFolders {
    public static let limit = 12

    public static func key(host: String) -> String { "newThreadRecentFolders.\(host)" }

    public static func load(_ defaults: UserDefaults, host: String) -> [String] {
        defaults.stringArray(forKey: key(host: host)) ?? []
    }

    public static func record(_ path: String, host: String, in defaults: UserDefaults) {
        let path = path.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !path.isEmpty else { return }
        defaults.set(adding(path, to: load(defaults, host: host)), forKey: key(host: host))
    }

    public static func adding(_ path: String, to recents: [String]) -> [String] {
        Array(([path] + recents.filter { $0 != path }).prefix(limit))
    }

    /// The phone's recents, then the folders the computer's own threads work
    /// in, most recently used first, each once, narrowed to `query`.
    public static func listed(recents: [String], threads: [RiverPilotThread], query: String = "") -> [String] {
        let used = threads
            .filter { !$0.cwd.isEmpty }
            .sorted { ($0.lastUsedAt ?? "") > ($1.lastUsedAt ?? "") }
            .map(\.cwd)
        var seen = Set<String>()
        let all = (recents + used).filter { seen.insert($0).inserted }
        let query = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !query.isEmpty else { return all }
        return all.filter { $0.localizedCaseInsensitiveContains(query) }
    }

    /// The folder a thread started in `warp` works in when none is chosen:
    /// where the warp's most recently used thread works, as the computer picks it.
    public static func warpFolder(_ warp: String?, threads: [RiverPilotThread]) -> String? {
        guard let warp else { return nil }
        return threads
            .filter { $0.warp == warp && !$0.cwd.isEmpty }
            .max { ($0.lastUsedAt ?? "") < ($1.lastUsedAt ?? "") }?
            .cwd
    }
}

extension ThreadStore {
    /// A folder on `host` and the folders in it (`list_dir`); with no `path`,
    /// the computer's default workspace.
    public func listFolder(host: String, path: String? = nil) async throws -> RemoteFolder {
        do {
            let args: JSONValue = path.map { ["path": .string($0)] } ?? [:]
            return try await call(host: host, "list_dir", args: args).decode(RemoteFolder.self)
        } catch RelayError.hostError(_, _, let message) where NewThreadError.isUnknownCall(message) {
            throw NewThreadError.updateNeeded
        }
    }

    /// A composer session no thread owns yet: the New Thread sheet's
    /// attachments upload into it, and no list shows it as an unsent draft.
    public func newThreadComposer() -> ComposerSession { ComposerSession() }
}
