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
}

public struct RiverPilotThread: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var title: String
    public var cwd: String
    public var model: String
    public var placement: Placement
    public var position: Int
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
    public var setup: ThreadSetup?

    public init(
        id: String, title: String, cwd: String = "", model: String = "", placement: Placement = .active,
        position: Int = 0, lastUsedAt: String? = nil, status: ThreadStatus = .idle, unread: Bool = false,
        warp: String? = nil, parent: String? = nil, compacting: Bool? = nil, runningTools: [String]? = nil,
        waitingOnTools: Bool? = nil, retry: RetryState? = nil, delegate: Bool? = nil, setup: ThreadSetup? = nil
    ) {
        self.id = id
        self.title = title
        self.cwd = cwd
        self.model = model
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

    public init(
        id: String, seq: Int? = nil, threadId: String, kind: ItemKind, text: String, state: ItemState,
        from: String? = nil, answerTo: String? = nil, message: ItemMessage? = nil, request: ItemRequest? = nil, tool: ToolCall? = nil,
        at: String? = nil, doneAt: String? = nil, notification: Bool? = nil, scheduled: Bool? = nil, display: String? = nil,
        textBytes: Int? = nil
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
    }

    public var isOwnPrompt: Bool { kind == .user && from == nil && scheduled != true }

    /// Items the snapshot carries: alerts, pending questions and approvals.
    public var isControl: Bool { kind == .system || kind == .question || kind == .approval }
    /// Control items plus the tool calls in flight, which the snapshot also carries.
    public var isMetadata: Bool { isControl || (kind == .tool && (state == .pending || state == .running)) }
    public var isPendingRequest: Bool { (kind == .question || kind == .approval) && state == .pending }

    /// The item shows in the conversation rather than inside Working: the
    /// desktop's `isUpdate` and the daemon's `turns::class`. An assistant
    /// item that finished with no text says nothing and stays in work.
    public var isUpdate: Bool {
        switch kind {
        case .user: isOwnPrompt
        case .assistant:
            notification == true
                || (display != "background" && (state == .running || !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty))
        case .question, .approval, .error, .system: true
        case .peer, .reasoning, .tool, .compaction: false
        }
    }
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

public struct Capabilities: Codable, Hashable, Sendable {
    public var dashboard: Bool?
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
    /// The host starts a thread the phone asks for (`create_thread`).
    public var newThreads: Bool?
    /// The host serves `plans`, `plan` and `read_brief`.
    public var documents: Bool?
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

/// The `transcript_page` result.
public struct TranscriptPage: Codable, Hashable, Sendable {
    public var threadId: String
    public var items: [Item]
    public var related: [Item]?
    public var before: Int?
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

    public init(
        kind: String, threadId: String, status: ThreadStatus? = nil, turn: Bool? = nil, item: Item? = nil,
        items: [Item]? = nil, thread: RiverPilotThread? = nil, compacting: Bool? = nil, running: [String]? = nil,
        waiting: Bool? = nil, retry: RetryState? = nil, discarded: [String]? = nil, queued: [QueuedMessage]? = nil,
        outstandingRequests: [OutstandingRequest]? = nil, deleted: Bool? = nil, sidebar: [SidebarUpdate]? = nil,
        itemId: String? = nil, human: Bool? = nil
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
    case send(threadId: String, request: String, prompt: String)
    case stop(threadId: String)
    case stopAll
    case resumeAll
    case approve(threadId: String, request: String, allow: Bool)
    case setUnread(threadId: String, unread: Bool)
    case cancelTool(threadId: String, call: String)
    case killThread(threadId: String)
    /// Puts `warp` before `before` among the warps of `placement`; `nil` puts it last.
    case moveWarp(warp: String, placement: Placement, before: String?)
    case renameWarp(warp: String, name: String)

    /// An outbox command an earlier build sent as `queue`, sent again as it
    /// went then (`PendingSend.sentAsQueue`). No new send is ever built this way.
    static func legacyQueuedSend(threadId: String, request: String, prompt: String) -> JSONValue {
        [
            "action": "send", "id": .string(threadId), "request": .string(request), "prompt": .string(prompt),
            "skills": [], "attachments": [], "delivery": "queue",
        ]
    }

    public var json: JSONValue {
        switch self {
        case .send(let threadId, let request, let prompt):
            return [
                "action": "send", "id": .string(threadId), "request": .string(request), "prompt": .string(prompt),
                "skills": [], "attachments": [], "delivery": "steer",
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
        case .cancelTool(let threadId, let call):
            return ["action": "cancel_tool", "id": .string(threadId), "call": .string(call)]
        case .killThread(let threadId):
            return ["action": "kill_thread", "id": .string(threadId)]
        case .moveWarp(let warp, let placement, let before):
            return ["action": "move_warp", "warp": .string(warp), "placement": .string(placement.rawValue), "before": before.map(JSONValue.string) ?? .null]
        case .renameWarp(let warp, let name):
            return ["action": "update_warp", "warp": .string(warp), "name": .string(name)]
        }
    }
}
