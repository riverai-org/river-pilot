import Foundation
import SwiftUI
import Testing

@testable import RiverPilot

/// Serialized: two of these tests use the app's one cache of the notices.
@MainActor
@Suite(.serialized)
struct ThirdPartyLicensesTests {
    /// A notices file of `lines` numbered lines, as a build bundles it.
    private static func file(_ lines: Int) -> String {
        (1...lines).map { "line \($0)" }.joined(separator: "\n") + "\n"
    }

    @Test func cutsTheFileIntoParagraphsOfWholeLinesAndLosesNone() {
        let long = Self.file(ThirdPartyNotices.blockLines * 2 + 5)
        let text = "MIT License\n\nCopyright (c) 2014\n\n\n\(long)\n  \nend\n"
        let blocks = ThirdPartyNotices.blocks(text)
        #expect(blocks.map { $0.components(separatedBy: "\n").count } == [1, 1, 40, 40, 5, 1])
        #expect(blocks.prefix(2) == ["MIT License", "Copyright (c) 2014"])
        // Every line that is not blank, in order.
        let kept = blocks.flatMap { $0.components(separatedBy: "\n") }
        #expect(kept == text.components(separatedBy: "\n").filter { !$0.allSatisfy(\.isWhitespace) })
        #expect(ThirdPartyNotices.blocks("one\ntwo", lines: 1) == ["one", "two"])
        #expect(ThirdPartyNotices.blocks("") == [])
    }

    @Test func readsTheFileAndSaysWhenABuildHasNone() async throws {
        #expect(await ThirdPartyNotices.read(nil) == .missing)
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("\(UUID().uuidString).txt")
        defer { try? FileManager.default.removeItem(at: url) }
        try Self.file(3).write(to: url, atomically: true, encoding: .utf8)
        #expect(await ThirdPartyNotices.read(url) == .text(["line 1\nline 2\nline 3"]))
        if case .failed = await ThirdPartyNotices.read(url.appendingPathExtension("missing")) {
        } else {
            Issue.record("a file that cannot be read is a failure")
        }
    }

    /// The test host is a build from a checkout, which bundles no notices
    /// unless the testflight lane wrote them into this checkout.
    @Test func loadsWhatTheBundleCarriesAndKeepsIt() async {
        defer { ThirdPartyNotices.loaded = nil }
        let notices = await ThirdPartyNotices.load()
        if Bundle.main.url(forResource: ThirdPartyNotices.fileName, withExtension: "txt") == nil {
            #expect(notices == .missing)
        } else if case .text(let blocks) = notices {
            #expect(blocks.first?.hasPrefix("River Pilot\n") == true)
        } else {
            Issue.record("the bundled notices did not read: \(notices)")
        }
        #expect(ThirdPartyNotices.loaded == notices)
    }

    /// Two views opening at once share one read: the second opens while the
    /// first's read is held, and both see what that one read found.
    @Test func overlappingLoadsReadOnce() async {
        defer { ThirdPartyNotices.loaded = nil }
        ThirdPartyNotices.loaded = nil
        let gate = ReadGate()
        let read: @Sendable (URL?) async -> ThirdPartyNotices = { _ in
            await gate.read()
            return .text(["read"])
        }
        let first = Task { await ThirdPartyNotices.load(read: read) }
        await gate.untilARead()
        let second = Task { await ThirdPartyNotices.load(read: read) }
        // The main actor runs its jobs in order: once this one has run, the
        // second load has begun, and waits on a read.
        await Task { @MainActor in }.value
        await gate.release()
        #expect(await [first.value, second.value] == [.text(["read"]), .text(["read"])])
        #expect(await ThirdPartyNotices.load(read: read) == .text(["read"]))
        #expect(await gate.reads == 1)
    }

    @Test func rendersTheNotices() throws {
        let text = """
        PART 2. SWIFT PACKAGES

        ================================================================================
        BSD-2-Clause AND MIT

        Used by:
          swift-cmark 0.9.0 (https://github.com/swiftlang/swift-cmark)

        COPYING:

        Copyright (c) 2014, John MacFarlane
        """
        try RenderPreview.write("third-party-licenses") {
            ThirdPartyNoticesText(blocks: ThirdPartyNotices.blocks(text, lines: 4))
        }
    }
}

/// Holds every read until released, and tells a waiter when one began.
private actor ReadGate {
    private(set) var reads = 0
    private var open = false
    private var held: [CheckedContinuation<Void, Never>] = []
    private var watching: [CheckedContinuation<Void, Never>] = []

    func read() async {
        reads += 1
        watching.forEach { $0.resume() }
        watching = []
        if !open { await withCheckedContinuation { held.append($0) } }
    }

    func untilARead() async {
        if reads > 0 { return }
        await withCheckedContinuation { watching.append($0) }
    }

    func release() {
        open = true
        held.forEach { $0.resume() }
        held = []
    }
}
