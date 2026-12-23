import Foundation

/// What a thread is doing, for the line under its title. A phone has no
/// hover to ask, so a busy row says it. Read from the thread's status, its
/// pending requests and the names of the tools it runs, never from text.
/// The host lists a running tool by its call ID; `toolNames` maps each call
/// ID to its tool's name, from the snapshot's tool items.
public enum ThreadActivity: Hashable, Sendable {
    case asking
    case approving
    case alert
    /// A turn runs this kind of tool; `nil` while no tool runs.
    case running(ToolKind?)
    case compacting
    case retrying
    case unavailable
    case waitingOnSubthreads(Int)
    case failed
    case disconnected
    case stopped
    case finished
    case idle

    public init(
        thread: RiverPilotThread, requests: [Item] = [], alerts: Int = 0, runningChildren: Int = 0,
        toolNames: [String: String] = [:]
    ) {
        if let request = requests.first {
            self = request.kind == .approval ? .approving : .asking
        } else if thread.status == .waiting {
            self = .asking
        } else if alerts > 0 {
            self = .alert
        } else {
            switch thread.status {
            case .failed: self = .failed
            case .disconnected: self = .disconnected
            case .killed: self = .stopped
            case .delegating: self = .waitingOnSubthreads(runningChildren)
            case .running:
                if thread.compacting == true {
                    self = .compacting
                } else if let retry = thread.retry {
                    self = retry.unreachableSince == nil ? .retrying : .unavailable
                } else {
                    self = .running(thread.runningTools?.last.map { ToolKind(toolNames[$0] ?? $0) })
                }
            case .idle, .waiting:
                if thread.compacting == true {
                    self = .compacting
                } else {
                    self = thread.unread ? .finished : .idle
                }
            }
        }
    }

    /// Each tool call's name by its ID, from a thread's items.
    public static func toolNames(_ items: [Item]) -> [String: String] {
        Dictionary(items.compactMap { item in item.tool.map { (item.id, $0.name) } }, uniquingKeysWith: { first, _ in first })
    }

    /// The line itself; `nil` for a quiet thread, which shows only its title.
    public var label: String? {
        switch self {
        case .asking: "Asked you a question"
        case .approving: "Needs your approval"
        case .alert: "Has an alert for you"
        case .running(let kind): kind?.label ?? "Thinking"
        case .compacting: "Compacting its context"
        case .retrying: "Retrying the model"
        case .unavailable: "Model service unavailable, retrying"
        case .waitingOnSubthreads(let count):
            switch count {
            case 0: "Waiting on its subthreads"
            case 1: "Waiting on 1 subthread"
            default: "Waiting on \(count) subthreads"
            }
        case .failed: "Stopped before it finished"
        case .disconnected: "Lost its connection"
        case .stopped: "Stopped"
        case .finished: "Finished"
        case .idle: nil
        }
    }
}

/// What a tool does, from its name: the names the host's tools register.
public enum ToolKind: Hashable, Sendable {
    case command, edit, read, search, web, delegate, plan, pullRequest, other

    public init(_ name: String) {
        switch name {
        case "bash", "shell", "code_execution": self = .command
        case "edit_file", "write_file": self = .edit
        case "read_file", "view_image", "read_thread", "read_activity": self = .read
        case "search": self = .search
        case "web_search", "open_page": self = .web
        case "delegate", "warp", "warp_threads": self = .delegate
        case "create_plan", "update_plan": self = .plan
        case "attach_pr", "detach_pr", "pr_status", "watch_pr", "pr_check_log", "merge_pr", "commit": self = .pullRequest
        default: self = .other
        }
    }

    public var label: String {
        switch self {
        case .command: "Running a command"
        case .edit: "Editing a file"
        case .read: "Reading files"
        case .search: "Searching the code"
        case .web: "Searching the web"
        case .delegate: "Working with other threads"
        case .plan: "Planning"
        case .pullRequest: "Working on its pull request"
        case .other: "Using a tool"
        }
    }
}
