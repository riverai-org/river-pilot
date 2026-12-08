import RiverPilotSync
import Foundation
import os

/// One host's `river-pilot-sync` cache file: its thread list rows and the newest
/// three turns of the threads the user opened, kept on disk so a thread
/// shows before its transcript loads. `SyncClient` names every call and applies
/// every result; this actor only carries them between it and the client.
actor TurnCache {
    static let log = Logger(subsystem: "ai.river.pilot", category: "sync")
    /// The bytes of rows every host's cache on this phone may hold together.
    static let budgetBytes: Int64 = 1 << 30

    private let client: SyncClient
    private let host: String
    private let relay: any RelayTransport
    private var pumping = false
    private var again = false
    private var retired = false
    private var wake: Task<Void, Never>?
    /// Counts clears, so a pump drops the result of a call made before one.
    private var clears = 0
    private var budgetGeneration = 0

    /// Opens, or creates, `file` for `host`, on a link the system marks
    /// `constrained` or not, holding at most `budgetBytes` of rows until
    /// `setBudget` gives it its share.
    init(file: URL, host: String, relay: any RelayTransport, constrained: Bool) throws {
        client = try SyncClient(
            path: file.path, endpoint: host,
            limits: Limits(
                budgetBytes: Self.budgetBytes, windowTurns: 3, wantedThreads: 30, firstPageBytes: 6912, pageBytes: 16 * 1024))
        client.linkConstrained(constrained: constrained)
        self.host = host
        self.relay = relay
    }

    /// The system marks the link constrained (Low Data Mode), or no longer
    /// does: while it does, only the thread opened last has its turns fetched.
    func linkConstrained(_ constrained: Bool) {
        client.linkConstrained(constrained: constrained)
    }

    /// Marks `thread` opened at `at`, so its turns are kept current, and
    /// returns the ones held.
    func open(thread: String, at: Date) -> [Item] {
        do {
            try client.openThread(thread: thread, now: Int64(at.timeIntervalSince1970))
        } catch {
            report("marking thread \(thread) opened", error)
        }
        return items(thread: thread)
    }

    /// The turns held for `thread` as transcript items, oldest first.
    func items(thread: String) -> [Item] {
        do {
            return try Self.items(rows: try client.turns(thread: thread), thread: thread)
        } catch {
            report("reading the cached turns of thread \(thread)", error)
            return []
        }
    }

    /// The host may hold newer rows, as after a reconnect.
    func behind() {
        client.behind()
    }

    /// The host announced its store generation and the seq of its newest row.
    func announced(generation: String, head: Int64) {
        do {
            try client.announced(generation: generation, head: head)
        } catch {
            report("comparing the cache with the announced head \(head)", error)
        }
    }

    /// Events behind the host's announced head, or 0 when caught up.
    func currentLag() -> Int64 { client.lag() }

    /// Holds at most `bytes` of rows, evicting down to it now, unless a
    /// budget of a later `generation` already arrived.
    func setBudget(_ bytes: Int64, generation: Int) {
        guard generation > budgetGeneration else { return }
        budgetGeneration = generation
        do {
            try client.setBudget(budgetBytes: bytes)
        } catch {
            report("setting the budget to \(bytes) bytes", error)
        }
    }

    /// Drops every row held and gives the file's pages back; the next pump
    /// reads the host's rows again.
    func clear() throws {
        clears += 1
        try client.clear()
    }

    /// Stops future pumps and scheduled wakes for a cache whose host was forgotten.
    func retire() {
        retired = true
        clears += 1
        wake?.cancel()
        wake = nil
    }

    /// Makes the calls the cache names until it names none or the client
    /// cannot carry one, which leaves the rest to the next pump. `changed`
    /// runs after each result: any of them can add, replace or drop the
    /// turns held. A pump asked for while one runs makes that one look
    /// again when it ends. A pump that ends while a slow reply holds the
    /// link back pumps again when it expires.
    func pump(changed: @escaping @Sendable () async -> Void) async {
        guard !retired else { return }
        if pumping {
            again = true
            return
        }
        pumping = true
        defer { pumping = false }
        repeat {
            again = false
            guard !retired else { return }
            do {
                while !retired, let request = try client.nextCall() {
                    let args = try JSONCoding.decoder.decode(JSONValue.self, from: Data(request.args.utf8))
                    let result: JSONValue
                    let asked = clears
                    do {
                        result = try await relay.call(host: host, request.call, args: args)
                    } catch let error as RelayError {
                        guard !retired, asked == clears else { continue }
                        guard case .hostError = error else { return }
                        try client.refused()
                        if request.call == "turns" { continue }
                        report("asking for `\(request.call)`", error)
                        return
                    }
                    guard !retired, asked == clears else { continue }
                    try client.reply(result: String(decoding: try JSONCoding.encoder.encode(result), as: UTF8.self))
                    await changed()
                }
            } catch {
                report("keeping the cache current", error)
                return
            }
        } while again && !retired
        if !retired, wake == nil, let wait = client.slowForSeconds() {
            wake = Task { [weak self] in
                try? await Task.sleep(for: .seconds(wait))
                await self?.woke(changed: changed)
            }
        }
    }

    private func woke(changed: @escaping @Sendable () async -> Void) async {
        wake = nil
        await pump(changed: changed)
    }

    private func report(_ what: String, _ error: any Error) {
        let host = host
        Self.log.error("\(what, privacy: .public) on host \(host, privacy: .public): \(String(describing: error), privacy: .public)")
    }

    /// `items` with every question or approval the cache holds as pending
    /// resolved unless its id is in `listed`, the items of the snapshot a
    /// connected host just sent: a cached row may be older than the answer.
    /// With no such snapshot (`nil`) nothing says a request was answered,
    /// and each stays as the cache holds it.
    static func settled(_ items: [Item], listed: Set<String>?) -> [Item] {
        guard let listed else { return items }
        return items.map { item in
            guard item.isPendingRequest, !listed.contains(item.id) else { return item }
            var resolved = item
            resolved.state = .resolved
            return resolved
        }
    }

    private struct TurnRow: Decodable {
        struct Body: Decodable {
            var entries: [JSONValue]
        }
        var body: Body
    }

    /// The entries of `turns` rows as the transcript items they stand for.
    /// A prompt, a message or a request is its item, with "…" after a text
    /// the row cut at 1 KiB. A `work` entry, which sums a run of tool calls,
    /// is one item of kind `tool` with no call, so `TranscriptEntry.blocks`
    /// groups it as it groups the calls. An entry of a kind this build does
    /// not decode is left out.
    static func items(rows: [String], thread: String) throws -> [Item] {
        var items: [Item] = []
        for row in rows {
            for entry in try JSONCoding.decoder.decode(TurnRow.self, from: Data(row.utf8)).body.entries {
                guard case .object(var fields) = entry, let id = fields["id"]?.stringValue else { continue }
                if fields["kind"]?.stringValue == "work" {
                    let unfinished = (fields["unfinished"]?.numberValue ?? 0) > 0
                    items.append(
                        Item(
                            id: id, seq: fields["seq"]?.numberValue.map { Int($0) }, threadId: thread, kind: .tool, text: "",
                            state: unfinished ? .running : .complete))
                    continue
                }
                fields["threadId"] = .string(thread)
                if fields["textBytes"] != nil, let text = fields["text"]?.stringValue {
                    fields["text"] = .string(text + "…")
                }
                if let item = try? JSONValue.object(fields).decode(Item.self) { items.append(item) }
            }
        }
        return items
    }
}
