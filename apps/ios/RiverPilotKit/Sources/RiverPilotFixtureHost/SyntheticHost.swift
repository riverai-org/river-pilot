import RiverPilotKit
import CryptoKit
import Foundation

/// A host whose store has the shape of `SyntheticShape`, with invented
/// text: 1,794 threads, the largest live one 64,067 items, every item
/// sized by its kind's measured quantiles. Every value follows from
/// `seed`; an item or a turns row is made when a call asks for it, so
/// nothing holds the store's gigabytes.
///
/// It answers `snapshot`, `transcript_page`, `dashboard`, `directory`,
/// `sync`, `turns` and `body` as `crates/core` does, and `liveEvents`
/// makes the `river-pilot-event` traffic of a busy host, appending items whose
/// turns rows `sync` then serves.
public struct SyntheticHost: Sendable {
    public struct Thread: Sendable {
        public let id: String
        public let title: String
        public let placement: String
        public let position: Int
        public var status: String
        /// The status the host started with, which fixes what its last stored item is.
        public let started: String
        public let warp: String?
        public let parent: String?
        public let unread: Bool
        /// Items the store held when the host started.
        public let base: Int
        public var items: Int
        let lastUsed: Int

        public var busy: Bool { status == "running" || status == "delegating" }
        public var live: Bool { placement != "retired" }
    }

    public let seed: UInt64
    public let hostId: String
    public let generation: String
    public private(set) var threads: [Thread]
    public private(set) var head = 1000
    private let index: [String: Int]
    private let warps: [JSONValue]
    private let corpus: Corpus
    /// The seq of the newest change to each row since the host started, by `tbl` and key.
    private var changed: [RowKey: Int] = [:]
    /// The item each thread is streaming, which stays `running` until an event completes it.
    private var streaming: [Int: Int] = [:]
    private var events = 0
    /// The turns rows of each live thread, kept as items arrive; a retired
    /// thread's are folded when asked for.
    private var folds: [Int: Fold] = [:]
    /// The prompts clients sent, by thread and seq, which stand in for the made-up items there.
    private var accepted: [RowKey: JSONValue] = [:]

    static let epoch = 1_794_830_400
    static let turnItems = 14
    static let tools = ["bash", "read_file", "search", "edit_file", "apply_patch"]
    /// One turn in this many ends in a reply marked `notification`:
    /// `SyntheticShape.notificationShare` of items.
    static let notificationTurns = Int((1 / (SyntheticShape.notificationShare * Double(turnItems))).rounded())
    static let defaultBytes = 16 * 1024
    static let maxBytes = 60 * 1024

    struct RowKey: Hashable, Sendable {
        let tbl: String
        let key: String
        let thread: Int
        let row: Int
    }

    public init(seed: UInt64, hostId: String) {
        self.seed = seed
        self.hostId = hostId
        var rng = Self.rng(seed, 1)
        generation = Self.uuid(&rng)
        let corpus = Corpus(&rng)
        self.corpus = corpus
        let warpIds = (0..<SyntheticShape.warps).map { _ in Self.uuid(&rng) }
        var made: [JSONValue] = []
        for (number, id) in warpIds.enumerated() {
            made.append(["id": .string(id), "name": .string(corpus.title(&rng, words: 1 + rng.below(3))), "color": .number(Double(number % 14))])
        }
        warps = made
        let statuses = [
            "running", "running", "idle", "running", "delegating", "idle", "running", "failed", "idle", "running", "idle", "idle",
            "running", "waiting", "idle", "running", "idle", "delegating", "idle", "running", "failed", "idle", "running", "idle",
            "idle", "running", "idle", "idle", "idle",
        ]
        var threads: [Thread] = []
        let live = SyntheticShape.liveItems
        for (number, items) in live.enumerated() {
            threads.append(
                Thread(
                    id: Self.uuid(&rng), title: corpus.title(&rng, words: 3 + rng.below(7)),
                    placement: number == live.count - SyntheticShape.backlog ? "backlog" : "active", position: number,
                    status: statuses[number % statuses.count], started: statuses[number % statuses.count], warp: number < 24 ? warpIds[number % 6] : nil,
                    parent: (12..<24).contains(number) ? threads[number - 6].id : nil, unread: number % 5 == 2,
                    base: items, items: items, lastUsed: Self.epoch - number * 600))
        }
        let retiredStatuses = ["idle", "idle", "idle", "idle", "idle", "idle", "idle", "idle", "failed", "killed"]
        for number in 0..<SyntheticShape.retired {
            let items = Self.quantile(SyntheticShape.retiredItems, rng.unit())
            let status = retiredStatuses[rng.below(retiredStatuses.count)]
            threads.append(
                Thread(
                    id: Self.uuid(&rng), title: corpus.title(&rng, words: 3 + rng.below(7)), placement: "retired",
                    position: live.count + number, status: status, started: status,
                    warp: rng.chance(0.62) ? warpIds[rng.below(warpIds.count)] : nil, parent: nil, unread: false, base: items,
                    items: items, lastUsed: Self.epoch - 86_400 - number * 1_800))
        }
        self.threads = threads
        index = Dictionary(uniqueKeysWithValues: threads.enumerated().map { ($1.id, $0) })
        for t in threads.indices where threads[t].live {
            folds[t] = fold(t)
            if threads[t].base > 0, threads[t].busy { streaming[t] = threads[t].base }
        }
    }

    /// The live thread with the most items.
    public var largest: Thread { threads.filter(\.live).max { $0.items < $1.items }! }

    /// The answer to the relay call `call`, or nil for a call this host does not make up.
    public func answer(_ call: String, _ args: JSONValue) throws -> JSONValue? {
        switch call {
        case "snapshot": return snapshot()
        case "transcript_page":
            return transcriptPage(thread: args["threadId"]?.stringValue ?? "", before: args["before"]?.numberValue.map { Int($0) })
        case "dashboard": return dashboard()
        case "plans": return plans()
        case "plan": return plan(args)
        case "read_brief": return readBrief(args)
        case "directory": return directory(args)
        case "sync": return sync(args)
        case "turns": return try turns(args)
        case "body": return try body(args)
        default: return nil
        }
    }

    // MARK: Calls

    public func snapshot() -> JSONValue {
        let live = threads.indices.filter { threads[$0].live }
        var items: [JSONValue] = []
        var alerts: [String: JSONValue] = [:]
        for t in live {
            if let running = runningTool(t) { items.append(item(t, running)) }
            if threads[t].base > 0, threads[t].started == "waiting" {
                items.append(item(t, threads[t].base))
                alerts[threads[t].id] = 1
            }
        }
        var rng = Self.rng(seed, 3)
        let requests: [JSONValue] = (0..<SyntheticShape.outstandingRequests.count).map { number in
            let caller = threads[live[number % live.count]]
            let callee = threads[live[(number * 7 + 3) % live.count]]
            return [
                "id": .string(Self.uuid(&rng)), "callerId": .string(caller.id), "threadId": .string(callee.id), "state": "active",
                "summary": .string(corpus.prose(&rng, SyntheticShape.outstandingRequests.bytes - 200)),
            ]
        }
        var retiredTitles: [String: JSONValue] = [:]
        for thread in threads where !thread.live { retiredTitles[thread.id] = .string(thread.title) }
        let repoUrls = Dictionary(uniqueKeysWithValues: live.map { (threads[$0].id, JSONValue.string("https://github.com/example/webapp")) })
        return [
            "threads": .array(live.map { phoneThread($0) }),
            "sidebarThreads": .array(live.map { sidebarThread($0) }),
            "items": .array(items), "queued": [], "alerts": .object(alerts), "inboxPending": [:],
            "outstandingRequests": .array(requests), "repoUrls": .object(repoUrls), "activity": [:], "warps": .array(warps),
            "retired": false, "retiredTitles": .object(retiredTitles),
            "capabilities": [
                "questionBatches": true, "questionDismiss": true, "models": true, "sidebarOrder": true, "dashboard": true, "sync": true,
                "turns": true, "items": true, "syncHead": true, "commands": true, "documents": true,
            ],
        ]
    }

    /// The 100 items before `before`, oldest first, as `Store::transcript_page` reads them.
    public func transcriptPage(thread id: String, before: Int?) -> JSONValue {
        guard let t = index[id] else { return ["threadId": .string(id), "items": [], "related": [], "before": .null] }
        let last = min(before.map { $0 - 1 } ?? threads[t].items, threads[t].items)
        guard last >= 1 else { return ["threadId": .string(id), "items": [], "related": [], "before": .null] }
        let first = max(1, last - 99)
        var page: [String: JSONValue] = [
            "threadId": .string(id), "items": .array((first...last).map { item(t, $0) }), "related": [],
            "before": first > 1 ? .number(Double(first)) : .null,
        ]
        if before == nil, first > 1 {
            let reply = last - (last % Self.turnItems)
            page["latestReplyId"] = reply > 0 ? .string(Self.itemId(t, reply)) : .null
        }
        return .object(page)
    }

    public func plans() -> JSONValue {
        let live = threads.filter(\.live)
        let plans: [JSONValue] = live.prefix(3).enumerated().map { index, thread in
            [
                "id": .string("plan-\(index)"), "kind": "plan", "title": .string("Plan for \(thread.title)"),
                "summary": .string("Overview of the plan"), "state": index == 0 ? "active" : "completed",
                "threadId": .string(thread.id),
            ]
        }
        let planThreads: [JSONValue] = live.prefix(3).map { thread in
            ["id": .string(thread.id), "title": .string(thread.title)]
        }
        return ["plans": .array(plans), "threads": .array(planThreads)]
    }

    public func plan(_ args: JSONValue) -> JSONValue {
        guard let id = args["id"]?.stringValue else { return .null }
        let live = threads.filter(\.live)
        guard let thread = live.first else { return .null }
        return [
            "id": .string(id), "kind": "plan", "title": .string("Plan for \(thread.title)"),
            "summary": .string("Overview of the plan"), "text": .string("# Detailed plan\n\nThis is the plan body."),
            "state": "active", "threadId": .string(thread.id),
            "todos": .array([
                ["id": "t1", "content": "First task", "status": "completed"],
                ["id": "t2", "content": "Second task", "status": "in_progress"],
                ["id": "t3", "content": "Third task", "status": "pending"],
            ]),
        ]
    }

    public func readBrief(_ args: JSONValue) -> JSONValue {
        if let id = args["id"]?.stringValue {
            let live = threads.filter(\.live)
            guard let thread = live.first else { return .null }
            return [
                "id": .string(id), "title": .string("Brief on \(thread.title)"),
                "summary": .string("A one-sentence summary"), "text": .string("# Brief body\n\nDetailed write-up."),
                "threadId": .string(thread.id),
            ]
        }
        let live = threads.filter(\.live)
        let briefs: [JSONValue] = live.prefix(2).enumerated().map { index, thread in
            [
                "id": .string("brief-\(index)"), "title": .string("Brief on \(thread.title)"),
                "summary": .string("A one-sentence summary"), "threadId": .string(thread.id),
            ]
        }
        return ["briefs": .array(briefs)]
    }

    public func dashboard() -> JSONValue {
        var rng = Self.rng(seed, 4)
        let live = threads.filter(\.live)
        let checks = ["passing", "failing", "pending"]
        let prs: [JSONValue] = (0..<SyntheticShape.openPRs).map { number in
            let thread = live[number % live.count]
            return [
                "id": .string("pr-\(number)"), "url": .string("https://github.com/example/webapp/pull/\(20000 + number)"),
                "number": .number(Double(20000 + number)), "threadId": .string(thread.id), "threadHost": .string(hostId),
                "threadTitle": .string(thread.title), "title": .string(corpus.title(&rng, words: 6 + rng.below(8))), "state": "OPEN",
                "isDraft": .bool(number % 4 == 0), "checks": .string(checks[number % 3]), "reviewDecision": .null, "mergeQueue": .null,
                "autoMerge": false, "lastCheckedAt": .string(Self.iso(Self.epoch - number * 60)),
            ]
        }
        let kinds = ["pr_open", "pr_merge", "milestone", "merge"]
        let history: [JSONValue] = (0..<SyntheticShape.dashboardRows).map { number in
            let thread = threads[(number * 13) % threads.count]
            return [
                "id": .string("history-\(number)"), "threadId": .string(thread.id), "threadHost": .string(hostId),
                "threadTitle": .string(thread.title), "at": .string(Self.iso(Self.epoch - number * 900)),
                "kind": .string(kinds[number % kinds.count]), "text": .string(corpus.prose(&rng, 60 + rng.below(200))),
            ]
        }
        return [
            "prs": .array(prs), "history": .array(history), "settled": [], "totalPRs": .number(Double(prs.count)), "moreHistory": true,
            "truncated": false,
        ]
    }

    /// One page of directory rows in sidebar order, as `sync::directory` reads it.
    public func directory(_ args: JSONValue) -> JSONValue {
        let retired = args["retired"]?.boolValue ?? false
        let after = args["after"]?.arrayValue.flatMap { pair -> (Int, String)? in
            guard pair.count == 2, let position = pair[0].numberValue, let id = pair[1].stringValue else { return nil }
            return (Int(position), id)
        }
        let limit = Self.limit(args)
        let listed = threads.indices
            .filter { (threads[$0].placement == "retired") == retired }
            .sorted { (threads[$0].position, threads[$0].id) < (threads[$1].position, threads[$1].id) }
        var entries: [JSONValue] = []
        var held = 0
        var last: (Int, String)?
        var next: JSONValue = .null
        for t in listed {
            let thread = threads[t]
            if let after, (thread.position, thread.id) <= after { continue }
            if held >= limit {
                if let last { next = [.number(Double(last.0)), .string(last.1)] }
                break
            }
            let entry: JSONValue = ["seq": .number(Double(head)), "tbl": "directory", "key": .string(thread.id), "row": directoryRow(t)]
            held += Self.bytes(entry)
            entries.append(entry)
            last = (thread.position, thread.id)
        }
        return ["entries": .array(entries), "through": .number(Double(head)), "generation": .string(generation), "next": next]
    }

    /// The changes after `after`, a turns row only for the threads in `want`.
    public func sync(_ args: JSONValue) -> JSONValue {
        guard args["generation"]?.stringValue == generation, let after = args["after"]?.numberValue.map({ Int($0) }), after <= head else {
            return ["rebase": true]
        }
        let want = Set(args["want"]?.arrayValue?.compactMap(\.stringValue) ?? [])
        let limit = Self.limit(args)
        var entries: [JSONValue] = []
        var held = 0
        var through = head
        var more = false
        for (row, seq) in changed.filter({ $0.value > after }).sorted(by: { $0.value < $1.value }) {
            if row.tbl == "turns", !want.contains(threads[row.thread].id) { continue }
            if held >= limit {
                more = true
                break
            }
            let body = row.tbl == "turns" ? turnRow(row.thread, row.row, rowStarts(row.thread)) : directoryRow(row.thread)
            let entry: JSONValue = ["seq": .number(Double(seq)), "tbl": .string(row.tbl), "key": .string(row.key), "row": body]
            held += Self.bytes(entry)
            entries.append(entry)
            through = seq
        }
        if !more { through = head }
        return ["entries": .array(entries), "through": .number(Double(through)), "generation": .string(generation), "more": .bool(more)]
    }

    /// Turns rows newest first: one thread's before `before`, or the newest `limitRows` of each of `threadIds`.
    public func turns(_ args: JSONValue) throws -> JSONValue {
        let limit = Self.limit(args)
        let rows = args["limitRows"]?.numberValue.map { Int($0) } ?? Int.max
        var entries: [JSONValue] = []
        var held = 0
        if let ids = args["threadIds"]?.arrayValue {
            var rest: [JSONValue] = []
            for id in ids {
                guard let id = id.stringValue, let t = index[id] else { continue }
                if held >= limit {
                    rest.append(.string(id))
                    continue
                }
                let starts = rowStarts(t)
                for row in stride(from: starts.count - 1, through: max(0, starts.count - rows), by: -1) {
                    if held >= limit { break }
                    let entry = turnEntry(t, row, starts)
                    held += Self.bytes(entry)
                    entries.append(entry)
                }
            }
            return [
                "entries": .array(entries), "asOf": .number(Double(head)), "generation": .string(generation), "before": .null,
                "rest": .array(rest),
            ]
        }
        guard let id = args["threadId"]?.stringValue, let t = index[id] else {
            throw SyntheticError.unknownThread(args["threadId"]?.stringValue ?? "none")
        }
        let starts = rowStarts(t)
        var row = starts.count - 1
        if let before = args["before"]?.numberValue.map({ Int($0) }), row >= 0 {
            row = before <= starts[0] ? -1 : Self.row(of: before - 1, in: starts)
        }
        var next: JSONValue = .null
        var last: Int?
        while row >= 0 {
            if held >= limit || entries.count >= rows {
                next = last.map { .number(Double($0)) } ?? .null
                break
            }
            let entry = turnEntry(t, row, starts)
            held += Self.bytes(entry)
            entries.append(entry)
            last = starts[row]
            row -= 1
        }
        return ["entries": .array(entries), "asOf": .number(Double(head)), "generation": .string(generation), "before": next, "rest": []]
    }

    /// One chunk of an item's `text` or `output`, from byte `offset`.
    public func body(_ args: JSONValue) throws -> JSONValue {
        guard let itemId = args["itemId"]?.stringValue, let parsed = Self.parseItemId(itemId), threads.indices.contains(parsed.0),
            (1...max(1, threads[parsed.0].items)).contains(parsed.1)
        else {
            throw SyntheticError.unknownItem(args["itemId"]?.stringValue ?? "none")
        }
        let made = item(parsed.0, parsed.1)
        let part = args["part"]?.stringValue ?? "text"
        let whole = Array((part == "output" ? made["tool"]?["output"]?.stringValue : made["text"]?.stringValue)?.utf8 ?? "".utf8)
        let offset = min(Int(args["offset"]?.numberValue ?? 0), whole.count)
        let end = min(whole.count, offset + Self.limit(args))
        let hash = SHA256.hash(data: Data(whole)).map { String(format: "%02x", $0) }.joined()
        return [
            "threadId": args["threadId"] ?? .null, "itemId": .string(itemId), "bytes": .number(Double(whole.count)),
            "offset": .number(Double(offset)), "text": .string(String(decoding: whole[offset..<end], as: UTF8.self)),
            "next": end < whole.count ? .number(Double(end)) : .null, "hash": .string(hash),
        ]
    }

    // MARK: Live traffic

    /// The `river-pilot-event` payloads of the next event of a busy host, in its
    /// measured mix of kinds: items appended to and completed in the busy
    /// live threads, a quarter of them in `largest`.
    public mutating func liveEvents() -> [JSONValue] {
        events += 1
        var rng = Self.rng(seed, 9, UInt64(events))
        let busy = threads.indices.filter { threads[$0].live && threads[$0].busy }
        let largest = threads.indices.filter { threads[$0].live }.max { threads[$0].items < threads[$1].items }!
        let t = rng.chance(0.25) || busy.isEmpty ? largest : busy[rng.below(busy.count)]
        let id = JSONValue.string(threads[t].id)
        var pick = rng.unit() * SyntheticShape.events.reduce(0.0) { $0 + $1.share }
        let kind = SyntheticShape.events.first { pick -= $0.share; return pick < 0 }?.kind ?? "item"
        var payload: [String: JSONValue] = ["kind": .string(kind), "threadId": id]
        switch kind {
        case "item":
            if let open = streaming.removeValue(forKey: t) {
                touch(t, open)
                payload["item"] = item(t, open)
            } else {
                let n = append(t)
                let made = skeleton(t, n)
                let streams = made.kind == "tool" || made.kind == "reasoning" || (made.kind == "assistant" && made.textBytes > 0)
                if streams, rng.chance(0.6) { streaming[t] = n }
                payload["item"] = item(t, n)
            }
        case "modelItem":
            payload["item"] = [
                "type": "message", "role": "assistant", "id": .string(Self.uuid(&rng)),
                "content": [["type": "output_text", "text": .string(corpus.prose(&rng, 2_300))]],
            ]
        case "tools":
            payload["running"] = .array(streaming[t].map { [.string(Self.itemId(t, $0))] } ?? [])
            payload["waiting"] = false
        case "usage":
            payload["usage"] = ["input": .number(Double(rng.below(200_000))), "output": .number(Double(rng.below(8_000)))]
        case "retry":
            payload["retry"] = .null
        case "context":
            payload["context"] = [
                "used": .number(Double(rng.below(780_000))), "window": 1_000_000, "trigger": 780_000, "system": 3_239,
                "projectDocs": 7_723, "skills": 12_636, "tools": 12_490, "conversation": .number(Double(rng.below(700_000))), "summary": 0,
            ]
        case "call":
            payload["call"] = ["id": .string(Self.uuid(&rng)), "name": "bash", "arguments": ["command": .string(corpus.code(&rng, 1_500))]]
        case "command":
            payload["command"] = ["id": .string(Self.uuid(&rng)), "text": .string(corpus.code(&rng, 600))]
        case "placeholderItem":
            payload["placeholder"] = ["id": .string(Self.uuid(&rng)), "at": .string(Self.iso(Self.epoch))]
        default:
            threads[t].status = threads[t].busy ? "idle" : "running"
            log(RowKey(tbl: "directory", key: threads[t].id, thread: t, row: 0))
            payload["status"] = .string(threads[t].status)
            return [.object(payload), ["kind": "sidebar", "threadId": "", "sidebar": [["id": id, "status": .string(threads[t].status)]]]]
        }
        return [.object(payload)]
    }

    /// The payload of `river-pilot-sync`, which a host sends each second its head moved.
    public var announcement: JSONValue { ["generation": .string(generation), "head": .number(Double(head))] }

    /// Appends the prompt a client sent to thread `id`, as the host's
    /// transcript then holds it, and returns that item.
    public mutating func accept(thread id: String, id request: String, text: String) -> JSONValue? {
        guard let t = index[id] else { return nil }
        let n = threads[t].items + 1
        let at = JSONValue.string(Self.iso(Self.epoch + n))
        let item: JSONValue = [
            "id": .string(request), "seq": .number(Double(n)), "threadId": .string(id), "kind": "user", "text": .string(text),
            "state": "complete", "at": at, "doneAt": at, "display": "reply",
        ]
        accepted[RowKey(tbl: "items", key: "", thread: t, row: n)] = item
        _ = append(t)
        return item
    }

    private mutating func append(_ t: Int) -> Int {
        threads[t].items += 1
        let n = threads[t].items
        let made = skeleton(t, n)
        folds[t]?.push(n, Self.rowClass(made), textBytes: made.textBytes)
        touch(t, n)
        return n
    }

    /// Logs the turns row that holds item `n` of thread `t`, and the thread's directory row.
    private mutating func touch(_ t: Int, _ n: Int) {
        let starts = rowStarts(t)
        let row = Self.row(of: n, in: starts)
        log(RowKey(tbl: "turns", key: Self.turnKey(threads[t].id, starts[row]), thread: t, row: row))
        log(RowKey(tbl: "directory", key: threads[t].id, thread: t, row: 0))
    }

    private mutating func log(_ row: RowKey) {
        head += 1
        changed[row] = head
    }

    // MARK: Rows

    static func itemId(_ t: Int, _ n: Int) -> String { "it-\(t)-\(n)" }

    static func parseItemId(_ id: String) -> (Int, Int)? {
        let parts = id.split(separator: "-")
        guard parts.count == 3, parts[0] == "it", let t = Int(parts[1]), let n = Int(parts[2]) else { return nil }
        return (t, n)
    }

    /// What decides item `n` of thread `t` without its text: its kind,
    /// state, tool and text length. A turn is 14 items: a prompt, a run of
    /// reasoning, tool calls and prose, and a reply. A busy thread's last
    /// stored item is its running tool call, a waiting one's a pending question.
    struct Skeleton {
        var kind: String
        var state: String
        let position: Int
        let u: Double
        let tool: String
        var textBytes: Int
    }

    func skeleton(_ t: Int, _ n: Int) -> Skeleton {
        if let sent = accepted[RowKey(tbl: "items", key: "", thread: t, row: n)] {
            return Skeleton(kind: "user", state: "complete", position: 0, u: 0, tool: "", textBytes: sent["text"]?.stringValue?.utf8.count ?? 0)
        }
        let thread = threads[t]
        var rng = Self.rng(seed, 2, UInt64(t), UInt64(n))
        let position = (n - 1) % Self.turnItems
        var kind: String
        if position == 0 {
            kind = rng.chance(0.26) ? "user" : "peer"
        } else if position == Self.turnItems - 1 {
            kind = "assistant"
        } else {
            kind = Self.middleKind(rng.unit())
        }
        let u = rng.unit()
        let tool = Self.tools[rng.below(Self.tools.count)]
        var state = kind == "question" ? "resolved" : "complete"
        if n == thread.base, thread.started == "running" || thread.started == "delegating" {
            kind = "tool"
        } else if n == thread.base, thread.started == "waiting" {
            kind = "question"
            state = "pending"
        }
        if streaming[t] == n { state = "running" }
        let shape = SyntheticShape.kinds.first { $0.name == kind }!
        let textBytes = kind == "compaction" ? 17 : Self.quantile(shape.text, u)
        return Skeleton(kind: kind, state: state, position: position, u: u, tool: tool, textBytes: textBytes)
    }

    /// Item `n` (its seq) of thread `t`, its text made up to its skeleton's lengths.
    public func item(_ t: Int, _ n: Int) -> JSONValue {
        if let sent = accepted[RowKey(tbl: "items", key: "", thread: t, row: n)] { return sent }
        let thread = threads[t]
        let made = skeleton(t, n)
        var rng = Self.rng(seed, 6, UInt64(t), UInt64(n))
        let shape = SyntheticShape.kinds.first { $0.name == made.kind }!
        let at = Self.iso(time(t, n))
        var fields: [String: JSONValue] = [
            "id": .string(Self.itemId(t, n)), "seq": .number(Double(n)), "threadId": .string(thread.id), "kind": .string(made.kind),
            "state": .string(made.state), "at": .string(at), "display": "reply",
        ]
        if made.state != "running" && made.state != "pending" { fields["doneAt"] = .string(at) }
        switch made.kind {
        case "tool":
            let outputBytes = Self.quantile(shape.output ?? [0], made.u)
            let argumentBytes = max(16, Self.quantile(shape.body, made.u) - made.textBytes - outputBytes - 260)
            fields["text"] = .string(corpus.code(&rng, made.textBytes))
            var tool: [String: JSONValue] = [
                "name": .string(made.tool),
                "arguments": ["command": .string(corpus.code(&rng, argumentBytes)), "description": .string(corpus.title(&rng, words: 4))],
            ]
            if made.state == "complete" { tool["output"] = .string(corpus.code(&rng, outputBytes)) }
            fields["tool"] = .object(tool)
        case "reasoning", "error":
            fields["text"] = .string(corpus.prose(&rng, made.textBytes))
        case "compaction":
            fields["text"] = "Context compacted"
        case "question":
            let question = corpus.prose(&rng, made.textBytes)
            fields["text"] = .string(question)
            var asked: [String: JSONValue] = [
                "id": "q1", "question": .string(question), "options": ["Yes", "No", "Later"], "multiple": false,
            ]
            if made.state == "resolved" { asked["answer"] = ["selected": ["Yes"], "text": ""] }
            fields["request"] = ["id": .string("request-\(t)-\(n)"), "question": true, "questions": [.object(asked)]]
        default:
            fields["text"] = .string(corpus.markdown(&rng, made.textBytes))
            if made.kind == "user" { fields["message"] = ["type": "text"] }
            if made.kind == "peer" {
                let live = SyntheticShape.liveItems.count
                fields["from"] = .string(threads[(t + 1 + rng.below(live - 1)) % live].id)
            }
            if made.position == Self.turnItems - 1 {
                fields["reply"] = true
                fields["completedSeq"] = .number(Double(n))
                if (n / Self.turnItems) % Self.notificationTurns == 0 { fields["notification"] = true }
            }
        }
        return .object(fields)
    }

    func time(_ t: Int, _ n: Int) -> Int { threads[t].lastUsed - (threads[t].base - n) * 9 }

    static func middleKind(_ u: Double) -> String {
        let weights: [(String, Double)] = [
            ("tool", 0.481), ("reasoning", 0.2741), ("assistant", 0.102), ("compaction", 0.0023), ("question", 0.001), ("error", 0.0006),
        ]
        var pick = u * weights.reduce(0.0) { $0 + $1.1 }
        return weights.first { pick -= $0.1; return pick < 0 }?.0 ?? "tool"
    }

    /// What an item is to a reader, as `turns::class` in `crates/core` and
    /// `Item.isUpdate` in the app decide it: a prompt starts a row, an entry
    /// shows, work folds into a summary, an assistant item that ended empty is
    /// counted and never shown.
    enum RowClass {
        case prompt, entry, work, empty
    }

    static func rowClass(_ item: Skeleton) -> RowClass {
        switch item.kind {
        case "user": .prompt
        case "assistant": item.state != "running" && item.textBytes == 0 ? .empty : .entry
        case "question", "error": .entry
        default: .work
        }
    }

    /// Where a thread's turns rows start, as `turns::Fold` closes them: at a
    /// prompt, after 64 items, or at an entry once a row holds 1 KiB of entries.
    struct Fold: Sendable {
        var starts: [Int] = []
        var items = 0
        var bytes = 0
        var working = false

        mutating func push(_ seq: Int, _ kind: RowClass, textBytes: Int) {
            if starts.isEmpty || kind == .prompt || items >= 64 || (kind == .entry && bytes >= 1024) {
                starts.append(seq)
                items = 0
                bytes = 0
                working = false
            }
            items += 1
            switch kind {
            case .empty: break
            case .work:
                if !working { bytes += 192 }
                working = true
            case .prompt, .entry:
                working = false
                bytes += min(textBytes, 1024) + 200
            }
        }
    }

    func fold(_ t: Int) -> Fold {
        var fold = Fold()
        for n in stride(from: 1, through: threads[t].items, by: 1) {
            let made = skeleton(t, n)
            fold.push(n, Self.rowClass(made), textBytes: made.textBytes)
        }
        return fold
    }

    /// The first seq of each of thread `t`'s turns rows, oldest first.
    func rowStarts(_ t: Int) -> [Int] { folds[t]?.starts ?? fold(t).starts }

    /// The row of `starts` that holds seq `n`.
    static func row(of n: Int, in starts: [Int]) -> Int {
        var low = 0
        var high = starts.count - 1
        while low < high {
            let middle = (low + high + 1) / 2
            if starts[middle] <= n { low = middle } else { high = middle - 1 }
        }
        return low
    }

    static func turnKey(_ thread: String, _ start: Int) -> String { "[\"\(thread)\",\(start)]" }

    private func turnEntry(_ t: Int, _ row: Int, _ starts: [Int]) -> JSONValue {
        [
            "seq": .number(Double(head)), "tbl": "turns", "key": .string(Self.turnKey(threads[t].id, starts[row])),
            "row": turnRow(t, row, starts),
        ]
    }

    /// Turns row `row` of thread `t` as the host folds it: each prompt and
    /// entry, and each run of work between them as one summary.
    func turnRow(_ t: Int, _ row: Int, _ starts: [Int]) -> JSONValue {
        let first = starts[row]
        let last = row + 1 < starts.count ? starts[row + 1] - 1 : threads[t].items
        var entries: [JSONValue] = []
        var work: (first: Int, last: Int, unfinished: Int, tool: String?)?
        for n in first...last {
            let made = skeleton(t, n)
            switch Self.rowClass(made) {
            case .empty:
                continue
            case .work:
                if work == nil { work = (n, n, 0, nil) }
                work?.last = n
                if made.state == "running" || made.state == "pending" { work?.unfinished += 1 }
                if made.kind == "tool" { work?.tool = made.tool }
            case .prompt, .entry:
                if let done = work { entries.append(workEntry(t, done)) }
                work = nil
                entries.append(shown(item(t, n)))
            }
        }
        if let done = work { entries.append(workEntry(t, done)) }
        let shownCount = entries.filter { $0["kind"]?.stringValue != "work" }.count
        return [
            "thread_id": .string(threads[t].id), "seq": .number(Double(first)), "through": .number(Double(last)),
            "items": .number(Double(last - first + 1)), "shown": .number(Double(shownCount)), "body": ["entries": .array(entries)],
        ]
    }

    private func workEntry(_ t: Int, _ work: (first: Int, last: Int, unfinished: Int, tool: String?)) -> JSONValue {
        [
            "kind": "work", "id": .string(Self.itemId(t, work.first)), "seq": .number(Double(work.first)),
            "through": .number(Double(work.last)), "events": .number(Double(work.last - work.first + 1)),
            "startAt": .string(Self.iso(time(t, work.first))), "endAt": .string(Self.iso(time(t, work.last))),
            "unfinished": .number(Double(work.unfinished)), "lastTool": work.tool.map(JSONValue.string) ?? .null,
        ]
    }

    /// An item as `turns::entry` carries it: no thread id or tool output, a
    /// running item's text empty, every string cut at 1 KiB, with a cut
    /// text's whole length in `textBytes`.
    private func shown(_ item: JSONValue) -> JSONValue {
        guard case .object(var fields) = item else { return item }
        if fields["state"]?.stringValue == "running" { fields["text"] = "" }
        let text = fields["text"]?.stringValue ?? ""
        if text.utf8.count > 1024 {
            fields["text"] = .string(String(decoding: Array(text.utf8.prefix(1024)), as: UTF8.self))
            fields["textBytes"] = .number(Double(text.utf8.count))
        }
        fields["threadId"] = nil
        if case .object(var tool) = fields["tool"] {
            tool["output"] = nil
            fields["tool"] = .object(tool)
        }
        return .object(fields)
    }

    private func directoryRow(_ t: Int) -> JSONValue {
        let thread = threads[t]
        var rng = Self.rng(seed, 5, UInt64(t), UInt64(thread.items))
        return [
            "id": .string(thread.id),
            "body": [
                "id": .string(thread.id), "host": .string(hostId), "title": .string(thread.title), "placement": .string(thread.placement),
                "position": .number(Double(thread.position)), "warp": thread.warp.map(JSONValue.string) ?? .null,
                "parent": thread.parent.map(JSONValue.string) ?? .null, "status": .string(thread.status), "compacting": false,
                "unread": .bool(thread.unread),
                "last": [
                    "seq": .number(Double(thread.items)), "kind": "assistant", "at": .string(Self.iso(thread.lastUsed)),
                    "text": .string(corpus.prose(&rng, 40 + rng.below(120))),
                ],
            ],
        ]
    }

    /// The tool call thread `t` is running now, which a snapshot lists.
    private func runningTool(_ t: Int) -> Int? {
        streaming[t].flatMap { skeleton(t, $0).kind == "tool" ? $0 : nil }
    }

    private func phoneThread(_ t: Int) -> JSONValue {
        let thread = threads[t]
        var fields: [String: JSONValue] = [
            "id": .string(thread.id), "title": .string(thread.title), "cwd": "/Users/fixture/code/webapp", "model": "claude-opus-5-5",
            "placement": .string(thread.placement), "position": .number(Double(thread.position)),
            "lastUsedAt": .string(Self.iso(thread.lastUsed)), "status": .string(thread.status), "unread": .bool(thread.unread),
            "warp": thread.warp.map(JSONValue.string) ?? .null, "parent": thread.parent.map(JSONValue.string) ?? .null, "compacting": false,
        ]
        if let running = runningTool(t) {
            fields["runningTools"] = [.string(Self.itemId(t, running))]
            fields["waitingOnTools"] = false
        }
        return .object(fields)
    }

    private func sidebarThread(_ t: Int) -> JSONValue {
        let thread = threads[t]
        return [
            "id": .string(thread.id), "host": .string(hostId), "title": .string(thread.title), "placement": .string(thread.placement),
            "position": .number(Double(thread.position)), "warp": thread.warp.map(JSONValue.string) ?? .null,
            "parent": thread.parent.map(JSONValue.string) ?? .null, "status": .string(thread.status), "unread": .bool(thread.unread),
            "compacting": false,
        ]
    }

    // MARK: Helpers

    static func limit(_ args: JSONValue) -> Int {
        min(max(Int(args["limitBytes"]?.numberValue ?? Double(defaultBytes)), 1024), maxBytes)
    }

    static func bytes(_ value: JSONValue) -> Int {
        (try? JSONCoding.encoder.encode(value).count) ?? 0
    }

    /// The value at `u` of a quantile table at `SyntheticShape.points`, linear between points.
    static func quantile(_ values: [Int], _ u: Double) -> Int {
        guard values.count == SyntheticShape.points.count else { return values.first ?? 0 }
        let points = SyntheticShape.points
        var i = 1
        while i < points.count - 1, points[i] < u { i += 1 }
        let span = max(points[i] - points[i - 1], 1e-9)
        let low = Double(values[i - 1])
        return Int(low + (u - points[i - 1]) / span * (Double(values[i]) - low))
    }

    static func rng(_ parts: UInt64...) -> SplitMix {
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        for part in parts {
            var mixer = SplitMix(hash ^ part)
            hash = mixer.next()
        }
        return SplitMix(hash)
    }

    static func uuid(_ rng: inout SplitMix) -> String {
        let a = rng.next()
        let b = rng.next()
        return "\(hex(a >> 32, 8))-\(hex((a >> 16) & 0xffff, 4))-4\(hex(a & 0xfff, 3))-8\(hex((b >> 52) & 0xfff, 3))-\(hex(b & 0xffff_ffff_ffff, 12))"
    }

    static func hex(_ value: UInt64, _ width: Int) -> String {
        let digits = String(value, radix: 16)
        return String(repeating: "0", count: max(0, width - digits.count)) + digits
    }

    /// `seconds` since 1970 as `2026-11-16T12:00:00.000Z`.
    static func iso(_ seconds: Int) -> String {
        let days = seconds / 86_400
        let rest = seconds % 86_400
        let z = days + 719_468
        let era = z / 146_097
        let doe = z - era * 146_097
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100)
        let mp = (5 * doy + 2) / 153
        let day = doy - (153 * mp + 2) / 5 + 1
        let month = mp < 10 ? mp + 3 : mp - 9
        let year = yoe + era * 400 + (month <= 2 ? 1 : 0)
        func two(_ value: Int) -> String { value < 10 ? "0\(value)" : "\(value)" }
        return "\(year)-\(two(month))-\(two(day))T\(two(rest / 3600)):\(two(rest / 60 % 60)):\(two(rest % 60)).000Z"
    }
}

public enum SyntheticError: Error, CustomStringConvertible {
    case unknownThread(String)
    case unknownItem(String)

    public var description: String {
        switch self {
        case .unknownThread(let id): "This host lists no thread \(id)"
        case .unknownItem(let id): "This host has no item \(id)"
        }
    }
}

/// SplitMix64: the seeded generator `crates/sync/src/sim.rs` uses.
struct SplitMix: Sendable {
    var state: UInt64

    init(_ seed: UInt64) { state = seed ^ 0x9e37_79b9_7f4a_7c15 }

    mutating func next() -> UInt64 {
        state &+= 0x9e37_79b9_7f4a_7c15
        var z = state
        z = (z ^ (z >> 30)) &* 0xbf58_476d_1ce4_e5b9
        z = (z ^ (z >> 27)) &* 0x94d0_49bb_1331_11eb
        return z ^ (z >> 31)
    }

    mutating func unit() -> Double { Double(next() >> 11) / Double(UInt64(1) << 53) }

    mutating func below(_ n: Int) -> Int { n <= 0 ? 0 : Int(next() % UInt64(n)) }

    mutating func chance(_ p: Double) -> Bool { unit() < p }
}

/// Invented text to cut items from: Markdown prose, and code and logs.
struct Corpus: Sendable {
    let prose: [UInt8]
    let code: [UInt8]
    let words: [String]

    static let size = 256 * 1024
    static let vocabulary = """
        anchor batch buffer cache cursor daemon delta drain epoch fence fold frame graph handle header index kernel ledger \
        lease marker merge mirror offset packet page parcel patch pipe pivot queue quorum range record relay replica \
        router sample schema segment shard signal slice socket span stage stream switch table thread ticket token trace \
        tunnel vector window worker yield adjust bind carry check clamp clear drop emit fetch flush gather guard join keep \
        lift load lower mark move parse probe pull push raise read reduce scan seal send settle shift sort split store \
        sweep take trim wake write early late quiet loud stale fresh narrow wide plain sharp steady brief whole partial \
        north brook haven delta ridge meadow cedar copper amber slate violet ember frost lantern compass orbit
        """.split(separator: " ").map(String.init)

    init(_ rng: inout SplitMix) {
        let words = Self.vocabulary
        self.words = words
        var prose: [UInt8] = []
        prose.reserveCapacity(Self.size + 512)
        while prose.count < Self.size {
            let roll = rng.unit()
            if roll < 0.1 {
                prose += Array("## \(Self.sentence(&rng, words, 3 + rng.below(4), marks: false))\n\n".utf8)
            } else if roll < 0.35 {
                for _ in 0..<(2 + rng.below(4)) { prose += Array("- \(Self.sentence(&rng, words, 4 + rng.below(10), marks: true))\n".utf8) }
                prose += Array("\n".utf8)
            } else {
                for _ in 0..<(2 + rng.below(4)) { prose += Array("\(Self.sentence(&rng, words, 6 + rng.below(13), marks: true)) ".utf8) }
                prose += Array("\n\n".utf8)
            }
        }
        var code: [UInt8] = []
        code.reserveCapacity(Self.size + 256)
        let joiners = [" = ", ".", "(", ", ", ") ", " -> ", "::", " { ", " } ", "_", " := ", "[", "] "]
        while code.count < Self.size {
            var line = String(repeating: " ", count: 4 * rng.below(3))
            if rng.chance(0.3) {
                line += "2026-11-16T12:\(rng.below(50) + 10):\(rng.below(50) + 10)Z INFO \(words[rng.below(words.count)])=\(rng.below(100_000))"
            }
            for _ in 0..<(3 + rng.below(8)) {
                line += words[rng.below(words.count)] + joiners[rng.below(joiners.count)]
            }
            code += Array((line + "\n").utf8)
        }
        self.prose = prose
        self.code = code
    }

    static func sentence(_ rng: inout SplitMix, _ words: [String], _ count: Int, marks: Bool) -> String {
        var parts: [String] = []
        for number in 0..<count {
            var word = words[rng.below(words.count)]
            if number == 0 { word = word.prefix(1).uppercased() + word.dropFirst() }
            if marks {
                let roll = rng.unit()
                if roll < 0.08 {
                    word = "`\(word)_\(rng.below(100))`"
                } else if roll < 0.12 {
                    word = "**\(word)**"
                } else if roll < 0.14 {
                    word = "[\(word)](https://example.com/\(word))"
                }
            }
            parts.append(word)
        }
        return parts.joined(separator: " ") + "."
    }

    func title(_ rng: inout SplitMix, words count: Int) -> String {
        let made = (0..<count).map { _ in words[rng.below(words.count)] }.joined(separator: " ")
        return made.prefix(1).uppercased() + made.dropFirst()
    }

    func prose(_ rng: inout SplitMix, _ bytes: Int) -> String { cut(prose, &rng, bytes) }

    func code(_ rng: inout SplitMix, _ bytes: Int) -> String { cut(code, &rng, bytes) }

    /// Prose, a fifth of it with a fenced code block.
    func markdown(_ rng: inout SplitMix, _ bytes: Int) -> String {
        guard bytes > 200, rng.chance(0.2) else { return prose(&rng, bytes) }
        let lead = bytes * 3 / 5
        return prose(&rng, lead) + "\n\n```swift\n" + code(&rng, max(0, bytes - lead - 16)) + "\n```\n"
    }

    private func cut(_ source: [UInt8], _ rng: inout SplitMix, _ bytes: Int) -> String {
        guard bytes > 0 else { return "" }
        var made: [UInt8] = []
        made.reserveCapacity(bytes)
        var offset = rng.below(source.count)
        while made.count < bytes {
            let take = min(bytes - made.count, source.count - offset)
            made += source[offset..<(offset + take)]
            offset = 0
        }
        if !made.contains(where: { $0 != UInt8(ascii: " ") && $0 != UInt8(ascii: "\n") }) { made[0] = UInt8(ascii: "a") }
        return String(decoding: made, as: UTF8.self)
    }
}
