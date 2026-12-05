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
