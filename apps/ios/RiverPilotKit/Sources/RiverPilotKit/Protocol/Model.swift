import Foundation

/// Mirrors `crates/core/src/model.rs` as the desktop serializes it. Only
/// the fields the phone shows are declared.
public enum ThreadStatus: String, Codable, Sendable {
    case idle, running, waiting, delegating, failed, disconnected, killed

    public var isBusy: Bool { self == .running || self == .delegating }
    /// A terminal status: pending approvals resolve and running text completes.
    public var endsTurn: Bool { self == .idle || self == .failed || self == .disconnected || self == .killed }
}

public enum Placement: String, Codable, Sendable {
    case active, backlog, retired
}

public struct RetryState: Codable, Hashable, Sendable {
    public var attempt: Int
    public var maxAttempts: Int
    public var retryAt: String
    public var reason: String
    /// Set while the model service is unavailable or cannot be reached.
    public var unreachableSince: String?
}

public struct ThreadRole: Codable, Hashable, Sendable {
    public var kind: String
    public var author: String?
}

/// What an idle thread still waits for: another thread, its own words, or
/// its open pull requests.
public struct WaitingFor: Codable, Hashable, Sendable {
    public var thread, text: String?
    public var prs: [Int]?
}

/// Child rows include `conversation` and deliveries include `acknowledged`
/// even when false. Older hosts omit the indicator, so both are unknown.
public struct ThreadIndicator: Codable, Hashable, Sendable {
    public var sleepUntil, reminderAt, hold: String?
    public var pending, tick, persistent, cooldown, queuePaused: Bool?
    public var hasDraft, openTask, acknowledged, conversation, published, privateThread: Bool?
    /// Comes with `openTask`, for apps from before this field.
    public var waitingFor: WaitingFor?
}

public struct RiverPilotThread: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var title: String
    public var cwd: String
    public var model: String
    /// The reasoning effort; empty for the host's default. A host without `modelSettings` sends none.
    public var effort: String?
    /// A context window from before `contextWindow`, in tokens; 0 for none.
    public var window: Int64?
    /// The context window the user chose, in tokens; absent for the model's default.
    public var contextWindow: Int64?
    public var placement: Placement
    public var position: Int?
    public var role: ThreadRole?
    public var delegation: String?
    public var sidebarPending: Bool?
    public var lastUsedAt: String?
    public var status: ThreadStatus
    public var unread: Bool
    public var warp: String?
    public var parent: String?
    public var compacting: Bool?
    public var runningTools: [String]?
    public var waitingOnTools: Bool?
    public var retry: RetryState?
    public var delegate: Bool?
    public var persistent: JSONValue?
    public var indicator: ThreadIndicator?
    public var setup: ThreadSetup?

    public init(
        id: String, title: String, cwd: String = "", model: String = "", effort: String? = nil,
        window: Int64? = nil, contextWindow: Int64? = nil,
        placement: Placement = .active, position: Int? = 0, lastUsedAt: String? = nil,
        status: ThreadStatus = .idle, unread: Bool = false, warp: String? = nil, parent: String? = nil,
        compacting: Bool? = nil, runningTools: [String]? = nil, waitingOnTools: Bool? = nil,
        retry: RetryState? = nil, delegate: Bool? = nil, setup: ThreadSetup? = nil
    ) {
        self.id = id
        self.title = title
        self.cwd = cwd
        self.model = model
        self.effort = effort
        self.window = window
        self.contextWindow = contextWindow
        self.placement = placement
        self.position = position
        self.lastUsedAt = lastUsedAt
        self.status = status
        self.unread = unread
        self.warp = warp
        self.parent = parent
        self.compacting = compacting
        self.runningTools = runningTools
        self.waitingOnTools = waitingOnTools
        self.retry = retry
        self.delegate = delegate
        self.setup = setup
    }

    public var isRunning: Bool { status.isBusy }

    /// The chosen context window in tokens, or `nil` for the model's default.
    public var chosenWindow: Int64? {
        if let contextWindow, contextWindow > 0 { return contextWindow }
        if let window, window > 0 { return window }
        return nil
    }

    /// Whether a harness turn is live (running or waiting on an answer or approval).
    /// A thread waiting only on children (`delegating`) has ended its harness turn.
    public var hasActiveTurn: Bool { status == .running || status == .waiting }
}

/// Workspace setup, or a fork's history copy, still in progress.
public struct ThreadSetup: Codable, Hashable, Sendable {
    public var state: String
    public var detail: String

    public init(state: String, detail: String) {
        self.state = state
        self.detail = detail
    }
}

public struct Warp: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var name: String
    public var color: Int

    public init(id: String, name: String, color: Int) {
        self.id = id
        self.name = name
        self.color = color
    }
}

public enum ItemKind: String, Codable, Sendable {
    case user, peer, assistant, system, reasoning, tool, error, approval, question, compaction
}

public enum ItemState: String, Codable, Sendable {
    case running, complete, pending, resolved
}

public struct Answer: Codable, Hashable, Sendable {
    public var selected: [String]
    public var text: String
    public var skipped: Bool?

    public init(selected: [String] = [], text: String = "", skipped: Bool? = nil) {
        self.selected = selected
        self.text = text
        self.skipped = skipped
    }

    public var isComplete: Bool { !selected.isEmpty || !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    /// This answer with `text` as its written part. A question is either
    /// skipped or answered, so a skip it carried, with what was chosen
    /// before it, gives way to the writing.
    public func written(_ text: String) -> Answer {
        Answer(selected: skipped == true ? [] : selected, text: text)
    }
}

public struct Question: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var question: String
    public var options: [String]?
    public var multiple: Bool?
    public var answer: Answer?
}

public struct ItemRequest: Codable, Hashable, Sendable {
    public var id: String
    public var question: Bool
    public var questions: [Question]?
    /// Resolved without an answer: nothing reached the agent.
    public var dismissed: Bool?
}

/// What a user-side item is, as the host types it (`message::Message`).
/// Only an answer renders from its fields; every other type keeps its JSON.
public enum ItemMessage: Codable, Hashable, Sendable {
    case answer(AnswerMessage)
    case other(JSONValue)

    private struct Tag: Decodable { var type: String }

    public init(from decoder: Decoder) throws {
        if try Tag(from: decoder).type == "answer" {
            self = .answer(try AnswerMessage(from: decoder))
        } else {
            self = .other(try JSONValue(from: decoder))
        }
    }

    public var pageReply: PageReplyInfo? {
        guard case .other(.object(let fields)) = self,
              case .string("text") = fields["type"],
              case .object(let page) = fields["page"],
              case .string(let path) = page["path"],
              case .string(let text) = page["text"]
        else { return nil }
        let sha256: String
        if case .string(let hash) = page["sha256"] { sha256 = hash } else { sha256 = "" }
        let reviewed: Bool
        if case .bool(let flag) = page["reviewed"] { reviewed = flag } else { reviewed = false }
        return PageReplyInfo(path: path, text: text, sha256: sha256, reviewed: reviewed)
    }

    public func encode(to encoder: Encoder) throws {
        switch self {
        case .answer(let answer): try answer.encode(to: encoder)
        case .other(let value): try value.encode(to: encoder)
        }
    }
}

/// Provenance and body of a reply sent from an interactive HTML preview.
public struct PageReplyInfo: Hashable, Sendable {
    public var path: String
    public var text: String
    public var sha256: String
    public var reviewed: Bool

    public var fileName: String {
        path.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init) ?? path
    }
}

/// Answers to the question item `question`: each question with its prompt,
/// options and answer.
public struct AnswerMessage: Codable, Hashable, Sendable {
    public var type = "answer"
    public var question: String
    public var questions: [Question]
    public var via: String?
    public var from: String?
}

public struct ToolCall: Codable, Hashable, Sendable {
    public var name: String
    public var arguments: JSONValue
    public var output: String?
}

public struct Item: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var seq: Int?
    public var threadId: String
    public var kind: ItemKind
    public var text: String
    public var state: ItemState
    public var from: String?
    public var answerTo: String?
    public var message: ItemMessage?
    public var request: ItemRequest?
    public var tool: ToolCall?
    public var at: String?
    public var doneAt: String?
    public var notification: Bool?
    public var scheduled: Bool?
    /// `reply` or `background`; an assistant item marked `background` is work, not an update.
    public var display: String?
    /// The whole text's length in UTF-8 bytes when `text` holds only its
    /// start, as a cached turn row cuts a long text short; nil when `text`
    /// is whole.
    public var textBytes: Int?
    public var attachments: [Attachment]?
    // Assistant replies can carry actions or address a message or thread even without text.
    private var needs: [JSONValue]?
    private var answeredMessageID: String?
    var to: String?

    private enum CodingKeys: String, CodingKey {
        case id, seq, threadId, kind, text, state, from, answerTo, message, request, tool, at, doneAt
        case notification, scheduled, display, textBytes, attachments, needs, to
        case answeredMessageID = "answers"
    }

    public init(
        id: String, seq: Int? = nil, threadId: String, kind: ItemKind, text: String, state: ItemState,
        from: String? = nil, answerTo: String? = nil, message: ItemMessage? = nil, request: ItemRequest? = nil, tool: ToolCall? = nil,
        at: String? = nil, doneAt: String? = nil, notification: Bool? = nil, scheduled: Bool? = nil, display: String? = nil,
        textBytes: Int? = nil, attachments: [Attachment]? = nil
    ) {
        self.id = id
        self.seq = seq
        self.threadId = threadId
        self.kind = kind
        self.text = text
        self.state = state
        self.from = from
        self.answerTo = answerTo
        self.message = message
        self.request = request
        self.tool = tool
        self.at = at
        self.doneAt = doneAt
        self.notification = notification
        self.scheduled = scheduled
        self.display = display
        self.textBytes = textBytes
        self.attachments = attachments
    }

    public var isOwnPrompt: Bool { kind == .user && from == nil && scheduled != true }

    /// Items the snapshot carries: alerts, pending questions and approvals.
    public var isControl: Bool { kind == .system || kind == .question || kind == .approval }
    /// Control items plus the tool calls in flight, which the snapshot also carries.
    public var isMetadata: Bool { isControl || (kind == .tool && (state == .pending || state == .running)) }
    public var isPendingRequest: Bool { (kind == .question || kind == .approval) && state == .pending }

    enum TranscriptRole { case update, work, hidden }

    /// Only a finished, whole, text-only reply can disappear. A clipped preview
    /// may omit the visible text, and a streaming reply may still gain it.
    var transcriptRole: TranscriptRole {
        switch kind {
        case .user: return isOwnPrompt ? .update : .work
        case .assistant:
            if state == .complete, textBytes == nil,
               text.unicodeScalars.allSatisfy({ $0.properties.isWhitespace || $0.properties.isDefaultIgnorableCodePoint }),
               attachments?.isEmpty ?? true, needs?.isEmpty ?? true,
               answeredMessageID == nil, to == nil, from == nil, answerTo == nil, message == nil, request == nil, tool == nil {
                return .hidden
            }
            return notification == true || display != "background" ? .update : .work
        case .question, .approval, .error, .system: return .update
        case .peer, .reasoning, .tool, .compaction: return .work
        }
    }

    public var isUpdate: Bool { transcriptRole == .update }
}

public struct QueuedMessage: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var threadId: String
    public var prompt: String
    public var state: String
    public var from: String?
    public var scheduled: Bool?
    /// The user steered this message: the running turn takes it at its next
    /// model call rather than waiting for the turn to end.
    public var steer: Bool?
    public var attachments: [Attachment]?

    public var isOwnPrompt: Bool { from == nil && scheduled != true }
    /// The host is already handing it to the thread.
    public var isSending: Bool { state == "sending" }
    /// Open in an editor on another client: the host holds it back until the edit ends.
    public var isEditing: Bool { state == "editing" }
    /// Joins the running turn instead of waiting for the next one.
    public var isSteering: Bool { (steer == true && !isEditing) || isSending }
}

public struct OutstandingRequest: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var callerId: String
    public var threadId: String
    public var state: String
    public var summary: String
}

/// A single live check on a paired computer. Never part of a saved snapshot.
public struct GitHubCLIStatus: Decodable, Sendable {
    public enum State: String, Decodable, Sendable {
        case connected, notFound, signedOut, unavailable
    }

    public let state: State
    public let login: String?
    public let version: String?
    public let path: String?
    public let checkedAt: String
    public let lastSyncAt: String?
}

public struct Capabilities: Codable, Hashable, Sendable {
    public var dashboard: Bool?
    /// The directly paired host serves `account_limits`.
    public var accountLimits: Bool?
    public var githubCliStatus: Bool?
    public var questionBatches: Bool?
    /// The host serves `dismiss_question`.
    public var questionDismiss: Bool?
    public var sidebarOrder: Bool?
    /// The host serves `directory` and `sync`.
    public var sync: Bool?
    /// The host serves `turns`.
    public var turns: Bool?
    /// The host runs a `command` once per id.
    public var commands: Bool?
    /// The host lets the phone reorder and rename warps (`move_warp`, `update_warp`).
    public var warpEdits: Bool?
    /// The destination can anchor a warp at its first displayed root rather than its first stored member.
    public var rootWarpMoves: Bool?
    public var placementEdits: Bool?
    /// The owner accepts reversible placement commands and restores the whole family.
    public var placementUndo: Bool?
    /// The host lets the phone rename a thread (`set_title`).
    public var titleEdits: Bool?
    /// The host starts a thread the phone asks for (`create_thread`).
    public var newThreads: Bool?
    /// The host serves `models`.
    public var models: Bool?
    /// A thread's row carries its effort and context window, and `models` each model's choices of both.
    public var modelSettings: Bool?
    /// The host serves `save_attachment`.
    public var attachments: Bool?
    /// The host serves `read_attachment_preview`.
    public var attachmentPreviews: Bool?
    /// The host can transfer the original bytes of a stored attachment.
    public var attachmentSlices: Bool?
    /// The host serves `read_media_slice` for streaming video playback.
    public var mediaSlices: Bool?
    /// The host serves `plans`, `plan` and `read_brief`.
    public var documents: Bool?
    /// The host accepts `direct_pair` through a paired hub to issue a key-bound `v=2` link.
    public var directPair: Bool?
    /// The host re-issues `direct_pair` offers idempotently for an already-paired phone key.
    public var directPairRecoverable: Bool?
    /// The host builds a plan the phone asks for (`build_plan`).
    public var buildPlan: Bool?
    /// The host merges a pull request the phone asks for (`merge_pr`), and serves `pr_check_log`.
    public var mergePr: Bool?

    public init(
        dashboard: Bool? = nil, questionBatches: Bool? = nil, questionDismiss: Bool? = nil,
        sidebarOrder: Bool? = nil, sync: Bool? = nil, turns: Bool? = nil, commands: Bool? = nil,
        warpEdits: Bool? = nil, rootWarpMoves: Bool? = nil, placementEdits: Bool? = nil, placementUndo: Bool? = nil,
        newThreads: Bool? = nil,
        models: Bool? = nil, modelSettings: Bool? = nil,
        attachments: Bool? = nil, attachmentPreviews: Bool? = nil, attachmentSlices: Bool? = nil, mediaSlices: Bool? = nil,
        documents: Bool? = nil, directPair: Bool? = nil, directPairRecoverable: Bool? = nil,
        titleEdits: Bool? = nil, buildPlan: Bool? = nil, mergePr: Bool? = nil, accountLimits: Bool? = nil,
        githubCliStatus: Bool? = nil
    ) {
        self.titleEdits = titleEdits
        self.dashboard = dashboard
        self.accountLimits = accountLimits
        self.githubCliStatus = githubCliStatus
        self.questionBatches = questionBatches
        self.questionDismiss = questionDismiss
        self.sidebarOrder = sidebarOrder
        self.sync = sync
        self.turns = turns
        self.commands = commands
        self.warpEdits = warpEdits
        self.rootWarpMoves = rootWarpMoves
        self.placementEdits = placementEdits
        self.placementUndo = placementUndo
        self.newThreads = newThreads
        self.models = models
        self.modelSettings = modelSettings
        self.attachments = attachments
        self.attachmentPreviews = attachmentPreviews
        self.attachmentSlices = attachmentSlices
        self.mediaSlices = mediaSlices
        self.documents = documents
        self.directPair = directPair
        self.directPairRecoverable = directPairRecoverable
        self.buildPlan = buildPlan
        self.mergePr = mergePr
    }
}

/// A live reading, never part of the saved sidebar or transcript.
public struct ProviderLimits: Decodable, Sendable {
    public let provider: String
    /// nil means unavailable; an empty array means there are no limits.
    public let windows: [Window]?
    public let credits: Credits?

    public struct Window: Decodable, Sendable {
        public let pool: String?
        public let label: String
        private let remainingPercent: Int
        private let resetsAt: String?

        public var reset: Date? { ISODate.parse(resetsAt) }

        /// A reset invalidates the reading, but doesn't tell us the new percentage.
        public func remaining(at date: Date) -> Int? {
            if let reset, reset <= date { return nil }
            return remainingPercent
        }

        fileprivate var valid: Bool {
            (0...100).contains(remainingPercent) && (resetsAt == nil || reset != nil)
                && [label, pool].compactMap { $0 }.allSatisfy(ProviderLimits.validLabel)
        }
    }

    public struct Credits: Decodable, Sendable {
        public let hasCredits: Bool
        public let unlimited: Bool
        public let balance: String?
    }

    private static func validLabel(_ value: String) -> Bool {
        !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            && !value.contains("@") && !value.contains("$") && value.rangeOfCharacter(from: .controlCharacters) == nil
    }

    var valid: Bool {
        guard Self.validLabel(provider), windows?.allSatisfy(\.valid) != false else { return false }
        guard let balance = credits?.balance else { return true }
        return balance.utf8.count <= 40 && balance.wholeMatch(of: /[0-9]+(?:\.[0-9]+)?/) != nil
    }
}

/// One model of the `models` result, with the choices the desktop's picker offers for it.
public struct ModelOption: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var owner: String?
    public var efforts: [String]?
    /// The context windows it runs with, in tokens; the first is its default.
    public var contextWindows: [Int64]?

    public init(id: String, owner: String? = nil, efforts: [String]? = nil, contextWindows: [Int64]? = nil) {
        self.id = id
        self.owner = owner
        self.efforts = efforts
        self.contextWindows = contextWindows
    }
}

/// A resolved model, reasoning effort, and context window selection.
public struct ModelSettings: Codable, Hashable, Sendable {
    public var model: String
    public var effort: String
    /// In tokens; `nil` for the model's default.
    public var contextWindow: Int64?

    public init(model: String, effort: String, contextWindow: Int64? = nil) {
        self.model = model
        self.effort = effort
        self.contextWindow = contextWindow
    }
}

/// The `models` result: the host's catalog and the defaults a thread with nothing chosen uses.
public struct ModelList: Codable, Hashable, Sendable {
    public var models: [ModelOption]
    public var defaultModel: String
    public var defaultEffort: String

    /// The owners listed first, in the desktop's order; any other follows, by its name.
    private static let ownerOrder = ["openai", "anthropic", "google"]

    public init(models: [ModelOption], defaultModel: String = "", defaultEffort: String = "") {
        self.models = models
        self.defaultModel = defaultModel
        self.defaultEffort = defaultEffort
    }

    private enum CodingKeys: String, CodingKey {
        case models, defaultModel, defaultEffort
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        models = try container.decodeIfPresent([ModelOption].self, forKey: .models) ?? []
        defaultModel = try container.decodeIfPresent(String.self, forKey: .defaultModel) ?? ""
        defaultEffort = try container.decodeIfPresent(String.self, forKey: .defaultEffort) ?? ""
    }

    /// The model, effort and context window `thread` runs with (or will run with next).
    public func settings(for thread: RiverPilotThread) -> ModelSettings {
        let model = thread.model.isEmpty ? defaultModel : thread.model
        let rawEffort = (thread.effort ?? "").isEmpty ? defaultEffort : (thread.effort ?? "")
        return ModelSettings(model: model, effort: effort(for: model, desired: rawEffort), contextWindow: thread.chosenWindow)
    }

    public func option(_ model: String) -> ModelOption? {
        models.first { $0.id == model }
    }

    /// `desired` when `model` takes it (or when `model` takes no efforts or is unlisted),
    /// else `high` if supported, else the highest effort `model` lists: the desktop's `modelEffort`.
    public func effort(for model: String, desired: String) -> String {
        guard let efforts = option(model)?.efforts, !efforts.isEmpty else { return desired }
        if efforts.contains(desired) { return desired }
        return efforts.contains("high") ? "high" : (efforts.last ?? desired)
    }

    /// `desired` when `model` runs with it, else `nil` for the model's default.
    public func window(for model: String, desired: Int64?) -> Int64? {
        guard let desired, option(model)?.contextWindows?.contains(desired) == true else { return nil }
        return desired
    }

    /// The models a picker lists: `current` first, though the catalog may not hold it, then the
    /// rest by provider in the desktop's order, each provider's as the host sorted them. `query`
    /// keeps the models whose ID contains it, whatever the case.
    public func listed(current: String, query: String = "") -> [ModelOption] {
        func rank(_ option: ModelOption) -> Int {
            option.owner.flatMap { Self.ownerOrder.firstIndex(of: $0) } ?? Self.ownerOrder.count
        }
        // Preserve each provider's host-sorted order via enumerated tie-breaker.
        let rest = models
            .filter { $0.id != current }
            .enumerated()
            .sorted { lhs, rhs in
                let leftRank = rank(lhs.element)
                let rightRank = rank(rhs.element)
                if leftRank != rightRank { return leftRank < rightRank }
                let leftOwner = lhs.element.owner ?? ""
                let rightOwner = rhs.element.owner ?? ""
                if leftOwner != rightOwner { return leftOwner < rightOwner }
                return lhs.offset < rhs.offset
            }
            .map(\.element)
        var all: [ModelOption] = []
        if !current.isEmpty {
            all.append(option(current) ?? ModelOption(id: current))
        }
        all.append(contentsOf: rest)
        let needle = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !needle.isEmpty else { return all }
        return all.filter { $0.id.localizedCaseInsensitiveContains(needle) }
    }

    /// A context window as the desktop and Android write it: `200K`, `1M`, `1.5M`.
    public static func windowLabel(_ tokens: Int64) -> String {
        if tokens >= 1_000_000 {
            let tenths = tokens / 100_000
            if tenths % 10 == 0 {
                return "\(tenths / 10)M"
            }
            return "\(tenths / 10).\(tenths % 10)M"
        }
        return "\((tokens + 500) / 1_000)K"
    }
}

/// Concise formatting for a thread's saved model selection and pending save feedback.
public enum ModelSelectionPresentation {
    /// Strips any leading provider path (e.g. `openai/gpt-6-astra` -> `gpt-6-astra`),
    /// falls back to `fallback` when blank, and appends explicit effort and context window.
    public static func shortLabel(
        model: String,
        effort: String?,
        contextWindow: Int64?,
        fallback: String = "Model"
    ) -> String {
        let trimmed = model.trimmingCharacters(in: .whitespacesAndNewlines)
        let afterSlash = trimmed.lastIndex(of: "/").map { String(trimmed[trimmed.index(after: $0)...]) } ?? trimmed
        let shortModel = afterSlash.trimmingCharacters(in: .whitespacesAndNewlines)
        let name = shortModel.isEmpty ? (trimmed.isEmpty ? fallback : trimmed) : shortModel
        var parts = [name]
        if let effort = effort?.trimmingCharacters(in: .whitespacesAndNewlines), !effort.isEmpty {
            parts.append(effort)
        }
        if let contextWindow, contextWindow > 0 {
            parts.append(ModelList.windowLabel(contextWindow))
        }
        return parts.joined(separator: " · ")
    }

    /// The label shown on the thread's composer model control:
    /// `"Saving…"` while a `set_model` change is awaiting owner confirmation,
    /// `"Refreshing…"` while checking after a dropped connection,
    /// otherwise the thread's saved model, effort, and context window.
    public static func label(
        thread: RiverPilotThread,
        changeState: ModelChangeState? = nil,
        fallback: String = "Model"
    ) -> String {
        switch changeState {
        case .saving:
            return "Saving…"
        case .unconfirmed:
            return "Refreshing…"
        case .refused, .none:
            return shortLabel(
                model: thread.model,
                effort: thread.effort,
                contextWindow: thread.chosenWindow,
                fallback: fallback
            )
        }
    }
}

/// The `snapshot` result: everything the thread list needs, plus the control
/// items and in-flight tools of every thread.
public struct Snapshot: Codable, Hashable, Sendable {
    public var threads: [RiverPilotThread]
    public var items: [Item]
    public var queued: [QueuedMessage]
    public var alerts: [String: Int]
    public var outstandingRequests: [OutstandingRequest]?
    public var warps: [Warp]?
    public var capabilities: Capabilities?
    public var sidebarThreads: [SidebarThread]?
    /// `false` when the host sent each retired thread with no open item as
    /// its title alone, in `retiredTitles`.
    public var retired: Bool?
    public var retiredTitles: [String: String]?
    /// The last message each thread's agent sent the user (`notify_user`) while this phone
    /// listened, by thread. The phone's own: no host sends it, and a new snapshot starts without.
    public var notices: [String: ThreadNotice]?

    /// Single-thread title lookup without allocating/merging all `retiredTitles`.
    public func title(for threadId: String) -> String? {
        threads.first { $0.id == threadId }?.title ?? retiredTitles?[threadId]
    }

    /// Every thread's title, a retired one's that `threads` leaves out too.
    public var titles: [String: String] {
        Dictionary(threads.map { ($0.id, $0.title) }, uniquingKeysWith: { first, _ in first })
            .merging(retiredTitles ?? [:]) { thread, _ in thread }
    }

    public init(
        threads: [RiverPilotThread] = [], items: [Item] = [], queued: [QueuedMessage] = [], alerts: [String: Int] = [:],
        outstandingRequests: [OutstandingRequest]? = nil, warps: [Warp]? = nil, capabilities: Capabilities? = nil,
        sidebarThreads: [SidebarThread]? = nil
    ) {
        self.threads = threads
        self.items = items
        self.queued = queued
        self.alerts = alerts
        self.outstandingRequests = outstandingRequests
        self.warps = warps
        self.capabilities = capabilities
        self.sidebarThreads = sidebarThreads
    }
}

/// A message a thread's agent sent the user with `notify_user`, as its `notification`
/// event carried it: what a notification on this phone says in the agent's own words.
public struct ThreadNotice: Codable, Hashable, Sendable {
    /// The most of a message that is kept.
    public static let textLimit = 240

    /// The message's item.
    public var item: String
    /// The start of the message, trimmed.
    public var text: String
    /// `fyi`, `normal` or `urgent`; nil from a host that names none, which is `normal`.
    public var priority: String?

    public init(item: String, text: String, priority: String? = nil) {
        self.item = item
        self.text = String(text.trimmingCharacters(in: .whitespacesAndNewlines).prefix(Self.textLimit))
        self.priority = priority
    }

    /// Whether the agent asked for an alert: `fyi` is for the transcript and the unread mark only.
    public var alerts: Bool { priority != "fyi" }
}

/// The `transcript_page` result.
public struct TranscriptPage: Codable, Hashable, Sendable {
    public var threadId: String
    public var items: [Item]
    public var related: [Item]?
    public var before: Int?
    /// Set when the page is another computer's copy of the thread, not its
    /// owner's answer: the owner is away (`offline`) or slow (`fetching`).
    public var stale: Stale?

    public struct Stale: Codable, Hashable, Sendable {
        public var host: String?
        public var state: String?
        public var since: String?
    }
}

/// A `river-pilot-event` payload: `RuntimeEvent` with the `threadId` the host adds.
/// `kind` is open so an event the phone does not know still carries its
/// `threadId` and status.
public struct RuntimeEvent: Codable, Hashable, Sendable {
    public var kind: String
    public var threadId: String
    public var status: ThreadStatus?
    public var turn: Bool?
    public var item: Item?
    public var items: [Item]?
    public var thread: RiverPilotThread?
    public var compacting: Bool?
    public var running: [String]?
    public var waiting: Bool?
    public var retry: RetryState?
    public var discarded: [String]?
    public var queued: [QueuedMessage]?
    public var outstandingRequests: [OutstandingRequest]?
    /// On `threadDeleted`: the thread was deleted, not just dropped, so its id never returns.
    public var deleted: Bool?
    public var sidebar: [SidebarUpdate]?
    /// On `reply`: the assistant item that answers the request.
    public var itemId: String?
    /// On `reply`: the reply answers a human, so the item shows as one.
    public var human: Bool?
    /// On `reply`: the thread this reply answers.
    var to: String?
    /// On `notification`: how loudly the agent asked to tell the user, `fyi`, `normal` or `urgent`.
    public var priority: String?

    public init(
        kind: String, threadId: String, status: ThreadStatus? = nil, turn: Bool? = nil, item: Item? = nil,
        items: [Item]? = nil, thread: RiverPilotThread? = nil, compacting: Bool? = nil, running: [String]? = nil,
        waiting: Bool? = nil, retry: RetryState? = nil, discarded: [String]? = nil, queued: [QueuedMessage]? = nil,
        outstandingRequests: [OutstandingRequest]? = nil, deleted: Bool? = nil, sidebar: [SidebarUpdate]? = nil,
        itemId: String? = nil, human: Bool? = nil, priority: String? = nil
    ) {
        self.kind = kind
        self.threadId = threadId
        self.status = status
        self.turn = turn
        self.item = item
        self.items = items
        self.thread = thread
        self.compacting = compacting
        self.running = running
        self.waiting = waiting
        self.retry = retry
        self.discarded = discarded
        self.queued = queued
        self.outstandingRequests = outstandingRequests
        self.deleted = deleted
        self.sidebar = sidebar
        self.itemId = itemId
        self.human = human
        self.priority = priority
    }
}

/// What `stop_all` did: turns interrupted, persistent threads paused, and hosts not reached.
public struct StoppedAll: Codable, Hashable, Sendable {
    public var stopped: Int, paused: Int, failures: [String]
    public init(stopped: Int = 0, paused: Int = 0, failures: [String] = []) { self.stopped = stopped; self.paused = paused; self.failures = failures }
    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        stopped = try c.decodeIfPresent(Int.self, forKey: .stopped) ?? 0
        paused = try c.decodeIfPresent(Int.self, forKey: .paused) ?? 0
        failures = try c.decodeIfPresent([String].self, forKey: .failures) ?? []
    }
}

/// What `resume_all` did.
public struct ResumedAll: Codable, Hashable, Sendable {
    public var resumed: Int, failures: [String]
    public init(resumed: Int = 0, failures: [String] = []) { self.resumed = resumed; self.failures = failures }
    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: CodingKeys.self)
        resumed = try c.decodeIfPresent(Int.self, forKey: .resumed) ?? 0
        failures = try c.decodeIfPresent([String].self, forKey: .failures) ?? []
    }
}

/// The `act` actions `Actor::RemoteControl` may run, as the host parses them.
public enum Action: Sendable, Equatable {
    /// Always a steer: it joins the running turn at its next model call, and on an
    /// idle thread it starts one. The app has no other delivery.
    case send(threadId: String, request: String, prompt: String, attachments: [Attachment] = [])
    case stop(threadId: String)
    case stopAll
    case resumeAll
    case approve(threadId: String, request: String, allow: Bool)
    case setUnread(threadId: String, unread: Bool)
    /// `contextWindow` in tokens; `nil` for the model's default.
    case setModel(threadId: String, model: String, effort: String, contextWindow: Int64?)
    case cancelTool(threadId: String, call: String)
    case killThread(threadId: String)
    /// Only for a host that lists `titleEdits`: any other refuses it from a phone.
    case setTitle(threadId: String, title: String)
    case setPlacement(threadId: String, placement: Placement)
    case placeWithUndo(threadId: String, from: Placement, placement: Placement, token: String)
    case undoPlacement(threadId: String, token: String)
    /// Puts `warp` before `before` among the warps of `placement`; `nil` puts it last.
    case moveWarp(warp: String, placement: Placement, before: String?)
    case renameWarp(warp: String, name: String)

    /// An outbox command an earlier build sent as `queue`, sent again as it
    /// went then (`PendingSend.sentAsQueue`). No new send is ever built this way.
    static func legacyQueuedSend(
        threadId: String,
        request: String,
        prompt: String,
        attachments: [Attachment] = []
    ) -> JSONValue {
        [
            "action": "send", "id": .string(threadId), "request": .string(request), "prompt": .string(prompt),
            "skills": [], "attachments": (try? JSONValue(encoding: attachments)) ?? [], "delivery": "queue",
        ]
    }

    public var json: JSONValue {
        switch self {
        case .send(let threadId, let request, let prompt, let attachments):
            return [
                "action": "send", "id": .string(threadId), "request": .string(request), "prompt": .string(prompt),
                "skills": [], "attachments": (try? JSONValue(encoding: attachments)) ?? [], "delivery": "steer",
            ]
        case .stop(let threadId):
            return ["action": "stop", "id": .string(threadId)]
        case .stopAll:
            return ["action": "stop_all", "include_acting": true]
        case .resumeAll:
            return ["action": "resume_all"]
        case .approve(let threadId, let request, let allow):
            return ["action": "approve", "id": .string(threadId), "request": .string(request), "allow": .bool(allow), "answers": [:]]
        case .setUnread(let threadId, let unread):
            return ["action": "set_unread", "id": .string(threadId), "unread": .bool(unread)]
        case .setModel(let threadId, let model, let effort, let contextWindow):
            return [
                "action": "set_model",
                "id": .string(threadId),
                "model": .string(model),
                "effort": .string(effort),
                "contextWindow": contextWindow.map { .number(Double($0)) } ?? .null,
            ]
        case .cancelTool(let threadId, let call):
            return ["action": "cancel_tool", "id": .string(threadId), "call": .string(call)]
        case .killThread(let threadId):
            return ["action": "kill_thread", "id": .string(threadId)]
        case .setTitle(let threadId, let title):
            return ["action": "set_title", "id": .string(threadId), "title": .string(title)]
        case .setPlacement(let threadId, let placement):
            return ["action": "set_placement", "id": .string(threadId), "placement": .string(placement.rawValue)]
        case .placeWithUndo(let threadId, let from, let placement, let token):
            return [
                "action": "place_with_undo", "id": .string(threadId), "from": .string(from.rawValue),
                "placement": .string(placement.rawValue), "token": .string(token),
            ]
        case .undoPlacement(let threadId, let token):
            return ["action": "undo_placement", "id": .string(threadId), "token": .string(token)]
        case .moveWarp(let warp, let placement, let before):
            return [
                "action": "move_warp", "warp": .string(warp), "placement": .string(placement.rawValue),
                "before": before.map(JSONValue.string) ?? .null, "anchor": "root",
            ]
        case .renameWarp(let warp, let name):
            return ["action": "update_warp", "warp": .string(warp), "name": .string(name)]
        }
    }
}
