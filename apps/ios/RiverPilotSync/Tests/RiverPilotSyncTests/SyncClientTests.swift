import Foundation
import Testing

import RiverPilotSync

private let ship = "11111111-1111-4111-8111-111111111111"
private let review = "22222222-2222-4222-8222-222222222222"
private let generation = "5a3d4c8e-b1f2-4d9e-8c7b-6a5f7b2c9e40"

/// A reply `river-pilot-sync`'s fixtures record from a real host.
private func fixture(_ name: String) throws -> String {
    let directory = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()  // RiverPilotSyncTests
        .deletingLastPathComponent()  // Tests
        .deletingLastPathComponent()  // RiverPilotSync
        .deletingLastPathComponent()  // ios
        .deletingLastPathComponent()  // apps
        .deletingLastPathComponent()  // the repository
        .appendingPathComponent("crates/sync/fixtures")
    return try String(contentsOf: directory.appendingPathComponent("\(name).json"), encoding: .utf8)
}

private func json(_ text: String) throws -> NSObject {
    try #require(try JSONSerialization.jsonObject(with: Data(text.utf8), options: [.fragmentsAllowed]) as? NSObject)
}

private struct Cache {
    let directory: URL
    var path: String { directory.appendingPathComponent("cache.sqlite").path }

    init() throws {
        directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    }

    func open() throws -> SyncClient {
        try SyncClient(
            path: path, endpoint: "vm-ada",
            limits: Limits(
                budgetBytes: 1 << 20, windowTurns: 3, wantedThreads: 30, firstPageBytes: 6912, pageBytes: 16 * 1024))
    }

    func remove() {
        try? FileManager.default.removeItem(at: directory)
    }
}

/// Answers the next call, which must be `call` with `args`, with `reply`.
private func answer(_ client: SyncClient, _ call: String, _ args: String, _ reply: String) throws {
    let request = try #require(try client.nextCall())
    #expect(request.call == call)
    #expect(try json(request.args) == json(args))
    try client.reply(result: reply)
}

private func held(_ client: SyncClient, _ table: String) throws -> [String] {
    try client.rows(table: table).map { "\($0.key)@\($0.seq)" }
}

private func turn(_ thread: String, _ seq: Int) -> String {
    "[\"\(thread)\",\(seq)]"
}

private func sync(after: Int, want: [String]) -> String {
    let wanted = want.map { "\"\($0)\"" }.joined(separator: ",")
    return "{\"generation\":\"\(generation)\",\"after\":\(after),\"want\":[\(wanted)],\"limitBytes\":16384}"
}

private let firstPage = "{\"after\":null,\"limitBytes\":6912}"

struct SyncClientTests {
    @Test func aCallerPumpsAColdStartAnOpenedThreadAndARebase() throws {
        let cache = try Cache()
        defer { cache.remove() }
        let client = try cache.open()

        try answer(client, "directory", firstPage, fixture("directory-next"))
        try answer(
            client, "directory", "{\"after\":[1,\"\(review)\"],\"limitBytes\":16384}", fixture("directory-last"))
        // The fixtures' turns pages were read at seq 480, so the log stands still until they are held.
        try answer(
            client, "sync", sync(after: 480, want: []),
            "{\"generation\":\"\(generation)\",\"through\":480,\"more\":false,\"entries\":[]}")
        #expect(try client.nextCall() == nil)
        #expect(try held(client, "directory").count == 3)

        try client.openThread(thread: ship, now: 1)
        try answer(
            client, "turns", "{\"threadIds\":[\"\(ship)\"],\"limitRows\":1,\"limitBytes\":16384}",
            fixture("turns-newest"))
        try answer(
            client, "turns", "{\"threadId\":\"\(ship)\",\"before\":209,\"limitRows\":2,\"limitBytes\":16384}",
            fixture("turns-before"))
        #expect(try held(client, "turns") == [137, 145, 209].map { "\(turn(ship, $0))@480" })
        for row in try client.rows(table: "turns") {
            #expect(try json(row.body) is NSDictionary)
        }
        #expect(try client.nextCall() == nil)

        client.behind()
        try answer(client, "sync", sync(after: 480, want: [ship]), fixture("sync-more"))
        #expect(try held(client, "directory") == ["\(ship)@480", "\(review)@633"])
        #expect(
            try held(client, "turns") == [(145, 480), (209, 480), (224, 634)].map { "\(turn(ship, $0.0))@\($0.1)" },
            "a fourth turn takes the place of the oldest")
        try answer(client, "sync", sync(after: 634, want: [ship]), fixture("sync-last"))
        #expect(try held(client, "directory") == ["\(ship)@636", "\(review)@633"])
        #expect(try client.nextCall() == nil)

        try client.openThread(thread: review, now: 2)
        let refusedCall = try #require(try client.nextCall())
        #expect(refusedCall.call == "turns")
        #expect(
            try json(refusedCall.args) == json("{\"threadIds\":[\"\(review)\"],\"limitRows\":1,\"limitBytes\":16384}"))
        try client.refused()
        #expect(try client.nextCall() == nil)

        client.behind()
        try answer(client, "sync", sync(after: 636, want: [review, ship]), fixture("sync-rebase"))
        #expect(try held(client, "directory").isEmpty)
        #expect(try held(client, "turns").isEmpty)
        let restart = try #require(try client.nextCall())
        #expect(restart.call == "directory")
        #expect(try json(restart.args) == json(firstPage))
    }

    @Test func aBadResultIsAThrownErrorAndTheCallIsAskedAgain() throws {
        let cache = try Cache()
        defer { cache.remove() }
        let client = try cache.open()

        #expect(throws: SyncError.Failed(message: "a result arrived with no call in flight")) {
            try client.reply(result: "{}")
        }
        #expect(throws: SyncError.Failed(message: "a refusal arrived with no call in flight")) {
            try client.refused()
        }

        #expect(try client.nextCall()?.call == "directory")
        do {
            try client.reply(result: "{}")
            Issue.record("a result that does not decode was accepted")
        } catch let SyncError.Failed(message) {
            #expect(message.hasPrefix("applying the result of `directory`: decoding the result of `directory`: "))
        }
        #expect(try held(client, "directory").isEmpty)
        #expect(throws: SyncError.Failed(message: "a result arrived with no call in flight")) {
            try client.reply(result: fixture("directory-next"))
        }
        let again = try #require(try client.nextCall())
        #expect(try json(again.args) == json(firstPage))
    }

    @Test func aReopenedCacheFileHoldsItsRows() throws {
        let cache = try Cache()
        defer { cache.remove() }
        do {
            let client = try cache.open()
            #expect(try client.nextCall()?.call == "directory")
            try client.reply(result: fixture("directory-next"))
        }
        let client = try cache.open()
        #expect(try held(client, "directory") == ["\(ship)@480", "\(review)@480"])
        let next = try #require(try client.nextCall())
        #expect(try json(next.args) == json("{\"after\":[1,\"\(review)\"],\"limitBytes\":16384}"))
    }
}
