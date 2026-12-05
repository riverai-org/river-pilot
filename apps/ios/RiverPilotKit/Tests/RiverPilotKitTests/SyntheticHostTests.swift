import RiverPilotFixtureHost
import Foundation
import Testing

@testable import RiverPilotKit

/// `SyntheticHost` answers in the shapes the app decodes, the same for the same seed.
struct SyntheticHostTests {
    static let hostId = "0f6a0d1e-6c1f-4f1e-9d58-2a9a8b1c2d3e"

    @Test func aSeedMakesTheSameStore() throws {
        let one = SyntheticHost(seed: 7, hostId: Self.hostId)
        let two = SyntheticHost(seed: 7, hostId: Self.hostId)
        #expect(one.snapshot() == two.snapshot())
        #expect(one.transcriptPage(thread: one.largest.id, before: nil) == two.transcriptPage(thread: two.largest.id, before: nil))
        #expect(SyntheticHost(seed: 8, hostId: Self.hostId).largest.id != one.largest.id)
    }

    @Test func theSnapshotListsTheLiveThreadsAndTheRetiredTitles() throws {
        let host = SyntheticHost(seed: 1, hostId: Self.hostId)
        let snapshot = try host.snapshot().decode(Snapshot.self)
        #expect(snapshot.threads.count == SyntheticShape.liveItems.count)
        #expect(snapshot.sidebarThreads?.count == SyntheticShape.liveItems.count)
        #expect(snapshot.retiredTitles?.count == SyntheticShape.retired)
        #expect(host.largest.items == SyntheticShape.liveItems[0])
    }

    @Test func aThreadPagesBackToItsFirstItem() throws {
        let host = SyntheticHost(seed: 1, hostId: Self.hostId)
        let thread = try #require(host.threads.first { $0.live && (1000...1200).contains($0.items) })
        var page = try host.transcriptPage(thread: thread.id, before: nil).decode(TranscriptPage.self)
        #expect(page.items.count == 100)
        #expect(page.items.last?.seq == thread.items)
        var pages = 1
        while let before = page.before {
            page = try host.transcriptPage(thread: thread.id, before: before).decode(TranscriptPage.self)
            #expect(page.items.last?.seq == before - 1)
            pages += 1
        }
        #expect(page.items.first?.seq == 1)
        #expect(pages == (thread.items + 99) / 100)
    }

    @Test func liveItemsReachSyncAsTurnsRowsOfWantedThreads() throws {
        var host = SyntheticHost(seed: 1, hostId: Self.hostId)
        let after = host.head
        for _ in 0..<200 { _ = host.liveEvents() }
        #expect(host.head > after)
        let batch = host.sync(["generation": .string(host.generation), "after": .number(Double(after)), "want": [.string(host.largest.id)]])
        let tables = Set(batch["entries"]?.arrayValue?.compactMap { $0["tbl"]?.stringValue } ?? [])
        #expect(tables == ["turns", "directory"])
        let rebase = host.sync(["generation": "another", "after": 0, "want": []])
        #expect(rebase["rebase"] == true)
    }

    /// An item's completion and a status change move the head, as the
    /// item's start does, so a client that synced the running item reads
    /// the finished row.
    @Test func everyItemAndStatusEventMovesTheHead() throws {
        var host = SyntheticHost(seed: 1, hostId: Self.hostId)
        var completions = 0
        var seen: Set<String> = []
        for _ in 0..<400 {
            let before = host.head
            let payloads = host.liveEvents()
            let kind = payloads.first?["kind"]?.stringValue
            guard kind == "item" || kind == "status" else { continue }
            #expect(host.head > before, "a \(kind ?? "") event logs its rows")
            if kind == "item", let id = payloads.first?["item"]?["id"]?.stringValue, !seen.insert(id).inserted { completions += 1 }
        }
        #expect(completions > 0, "some streamed item completed")
    }

    /// The turns rows show the items the transcript shows (`Item.isUpdate`)
    /// and fold the rest into work, so the cached turns and the loaded
    /// transcript are one conversation, a sent prompt included.
    @Test func turnsRowsShowWhatTheTranscriptShows() throws {
        var host = SyntheticHost(seed: 1, hostId: Self.hostId)
        let thread = try #require(host.threads.first { $0.live && (1000...1200).contains($0.items) })
        let sent = host.accept(thread: thread.id, id: "sent-1", text: "a prompt from the phone")
        #expect(sent != nil)
        var items: [Item] = []
        var before: Int?
        repeat {
            let page = try host.transcriptPage(thread: thread.id, before: before).decode(TranscriptPage.self)
            items = page.items + items
            before = page.before
        } while before != nil
        var rows: [JSONValue] = []
        var next: JSONValue = .null
        repeat {
            var args: JSONValue = ["threadId": .string(thread.id), "limitBytes": 61440]
            if !next.isNull { args = ["threadId": .string(thread.id), "limitBytes": 61440, "before": next] }
            let page = try host.turns(args)
            rows += page["entries"]?.arrayValue ?? []
            next = page["before"] ?? .null
        } while !next.isNull
        let shown = rows.flatMap { $0["row"]?["body"]?["entries"]?.arrayValue ?? [] }
            .filter { $0["kind"]?.stringValue != "work" }
            .compactMap { entry -> (Double, String)? in
                guard let seq = entry["seq"]?.numberValue, let id = entry["id"]?.stringValue else { return nil }
                return (seq, id)
            }
            .sorted { $0.0 < $1.0 }
            .map(\.1)
        #expect(shown == items.filter(\.isUpdate).map(\.id))
        #expect(shown.last == "sent-1")
        #expect(items.contains { $0.notification == true })
        #expect(TranscriptEntry.blocks(items).contains { if case .work = $0 { true } else { false } })
    }

    /// A busy thread's running tool call stays running, in its transcript and
    /// in the snapshot, until a live event completes it and logs its row; a
    /// prompt sent meanwhile changes neither.
    @Test func aRunningToolStaysRunningUntilAnEventCompletesIt() throws {
        var host = SyntheticHost(seed: 1, hostId: Self.hostId)
        let thread = host.largest
        let tool = "it-0-\(thread.items)"
        func running(_ host: SyntheticHost) throws -> Bool {
            try host.snapshot().decode(Snapshot.self).items.contains { $0.id == tool && $0.state == .running }
        }
        #expect(try running(host))
        _ = host.accept(thread: thread.id, id: "sent-1", text: "a prompt from the phone")
        #expect(try running(host))
        var completed = false
        for _ in 0..<2000 where !completed {
            let before = host.head
            let payload = host.liveEvents().first
            if payload?["item"]?["id"]?.stringValue == tool {
                #expect(payload?["item"]?["state"]?.stringValue == "complete")
                #expect(host.head > before, "the completion logs its row")
                completed = true
            }
        }
        #expect(completed)
        #expect(try !running(host))
    }

    @Test func turnsPageOneThreadNewestFirst() throws {
        let host = SyntheticHost(seed: 1, hostId: Self.hostId)
        let first = try host.turns(["threadId": .string(host.largest.id), "limitRows": 3, "limitBytes": 16384])
        let seqs = first["entries"]?.arrayValue?.compactMap { $0["row"]?["seq"]?.numberValue } ?? []
        #expect(seqs.count == 3)
        #expect(seqs == seqs.sorted(by: >))
        let next = try host.turns(["threadId": .string(host.largest.id), "before": first["before"]!, "limitRows": 1])
        let older = try #require(next["entries"]?.arrayValue?.first?["row"]?["seq"]?.numberValue)
        #expect(older < seqs.last!)
    }
}
