import Foundation
import Testing

@testable import RiverPilotKit

@Suite struct CodeTokenizerTests {
    private func kinds(_ code: String, _ language: String?) -> [String: CodeTokenKind] {
        var found: [String: CodeTokenKind] = [:]
        for run in CodeTokenizer.runs(code, language: language) where run.kind != .plain { found[String(run.text)] = run.kind }
        return found
    }

    @Test func runsAreTheWholeText() {
        let samples: [(String, String?)] = [
            ("let x = \"héllo 🌊\" // done\n/* open", "swift"),
            ("def f(a):\n    '''doc\nstring'''\n    return 1.5e3 # ok", "python"),
            ("{\"a\": [1, true, null], \"b\": \"c\"}", "json"),
            ("<a href=\"x\">t</a><!-- c -->", "html"),
            ("+added\n-removed\n@@ -1 +1 @@\n same", "diff"),
            ("plain text", nil), ("x = 'unterminated", "rb"), ("", "swift"),
        ]
        for (code, language) in samples {
            #expect(CodeTokenizer.runs(code, language: language).map { String($0.text) }.joined() == code)
        }
    }

    @Test func swiftKeywordsStringsCommentsNumbersAndTypes() {
        let found = kinds("func load(_ id: Int) -> Thread? { // read\n  let name = \"pilot\"; return nil + 42 }", "swift")
        #expect(found["func"] == .keyword)
        #expect(found["let"] == .keyword)
        #expect(found["return"] == .keyword)
        #expect(found["Int"] == .type)
        #expect(found["Thread"] == .type)
        #expect(found["\"pilot\""] == .string)
        #expect(found["42"] == .number)
        #expect(found["// read"] == .comment)
        #expect(found["load"] == nil)
    }

    @Test func aBlockCommentAndATripleStringSpanLines() {
        #expect(kinds("a /* one\ntwo */ b", "ts")["/* one\ntwo */"] == .comment)
        #expect(kinds("x = \"\"\"one\ntwo\"\"\"", "py")["\"\"\"one\ntwo\"\"\""] == .string)
    }

    @Test func aHashOpensACommentOnlyAfterASpace() {
        let found = kinds("echo $# items # count\n", "sh")
        #expect(found["# count"] == .comment)
        #expect(found.values.filter { $0 == .comment }.count == 1)
    }

    @Test func keysAreProperties() {
        #expect(kinds("{\"name\": \"x\"}", "json")["\"name\""] == .property)
        #expect(kinds("{\"name\": \"x\"}", "json")["\"x\""] == .string)
        #expect(kinds("name: pilot\n", "yaml")["name"] == .property)
        #expect(kinds("name = \"pilot\"\n", "toml")["name"] == .property)
    }

    @Test func sqlKeywordsMatchInAnyCase() {
        let found = kinds("select id FROM threads -- all", "sql")
        #expect(found["select"] == .keyword)
        #expect(found["FROM"] == .keyword)
        #expect(found["-- all"] == .comment)
    }

    @Test func diffLinesAreColouredByTheirSign() {
        let runs = CodeTokenizer.runs("+a\n-b\n c", language: "diff")
        #expect(runs.map(\.kind) == [.inserted, .deleted, .plain])
    }

    @Test func anUnknownLanguageOrAHugeTextStaysPlain() {
        #expect(CodeTokenizer.runs("let x = 1", language: "klingon").map(\.kind) == [.plain])
        let huge = String(repeating: "let x = 1\n", count: CodeTokenizer.limit / 10 + 1)
        #expect(CodeTokenizer.runs(huge, language: "swift").count == 1)
    }

    @Test func linesCutRunsAtLineEnds() {
        let lines = CodeTokenizer.lines(CodeTokenizer.runs("/* a\nb */\n\nlet x", language: "swift"))
        #expect(lines.count == 4)
        #expect(lines[0].map(\.kind) == [.comment])
        #expect(lines[1].map { String($0.text) } == ["b */"])
        #expect(lines[2].isEmpty)
        #expect(lines[3].first?.kind == .keyword)
    }

    @Test func aPathNamesItsLanguage() {
        #expect(CodeTokenizer.language(forPath: "src/a/Model.swift") == "swift")
        #expect(CodeTokenizer.language(forPath: "Dockerfile") == "sh")
        #expect(CodeTokenizer.language(forPath: "README") == nil)
    }
}

@Suite struct FileDiffTests {
    @Test func anEditShowsWhatWentAndWhatCame() {
        let diff = FileDiff.between(id: "t", path: "src/a.swift", old: "one\ntwo\nthree\n", new: "one\n2\nthree\nfour\n")
        #expect(diff.added == 2)
        #expect(diff.removed == 1)
        #expect(diff.counts == "+2 −1")
        #expect(diff.name == "a.swift")
        #expect(
            diff.lines == [
                .init(kind: .context, text: "one"), .init(kind: .removed, text: "two"), .init(kind: .added, text: "2"),
                .init(kind: .context, text: "three"), .init(kind: .added, text: "four"),
            ])
    }

    @Test func farContextFoldsToAGap() {
        let old = (1...30).map { "line \($0)" }
        var new = old
        new[1] = "changed"
        new[27] = "changed too"
        let diff = FileDiff.between(id: "t", path: "a", old: old.joined(separator: "\n"), new: new.joined(separator: "\n"))
        #expect(diff.added == 2 && diff.removed == 2)
        #expect(diff.lines.filter { $0.kind == .gap }.count == 1)
        #expect(diff.lines.count == 2 * (2 + FileDiff.context) + 2 + 1 + 1)
        #expect(diff.lines.first?.text == "line 1")
    }

    @Test func aWrittenFileIsAllAdded() {
        let tool = ToolCall(name: "write_file", arguments: ["path": "notes.md", "content": "a\nb\nc"], output: nil)
        let diffs = FileDiff.diffs(id: "w", tool)
        #expect(diffs.count == 1)
        #expect(diffs[0].added == 3 && diffs[0].removed == 0)
        #expect(diffs[0].lines.allSatisfy { $0.kind == .added })
    }

    @Test func eachEditOfACallIsItsOwnDiff() {
        let tool = ToolCall(
            name: "edit_file",
            arguments: [
                "path": "a.rs",
                "edits": [["old_string": "x", "new_string": "y"], ["path": "b.rs", "old_string": "1\n2", "new_string": "1"]],
            ], output: nil)
        let diffs = FileDiff.diffs(id: "e", tool)
        #expect(diffs.map(\.path) == ["a.rs", "b.rs"])
        #expect(diffs.map(\.id) == ["e#0", "e#1"])
        #expect(diffs[1].removed == 1 && diffs[1].added == 0)
    }

    @Test func argumentsSentAsTextAreRead() {
        let tool = ToolCall(name: "edit_file", arguments: .string(#"{"path":"a.py","old_string":"a","new_string":"b"}"#), output: nil)
        #expect(FileDiff.diffs(id: "e", tool).first?.counts == "+1 −1")
    }

    @Test func aPrintedUnifiedDiffIsRead() {
        let text = "--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n keep\n-old\n+new\n@@ -9 +9 @@\n-gone\n"
        let diff = FileDiff.unified(id: "u", path: "x", text: text)
        #expect(diff?.added == 1)
        #expect(diff?.removed == 2)
        #expect(diff?.lines.map(\.kind) == [.context, .removed, .added, .gap, .removed])
        #expect(FileDiff.unified(id: "u", path: "x", text: "Edited x") == nil)
    }

    @Test func otherToolsHaveNoDiffAndALongTextStillDiffs() {
        #expect(FileDiff.diffs(id: "r", ToolCall(name: "read_file", arguments: ["path": "a"], output: nil)).isEmpty)
        let old = (0..<1500).map { "a\($0)" }.joined(separator: "\n")
        let new = (0..<1500).map { "b\($0)" }.joined(separator: "\n")
        let diff = FileDiff.between(id: "t", path: "a", old: old, new: new)
        #expect(diff.added == 1500 && diff.removed == 1500)
    }
}

@Suite struct ShellRunTests {
    private func item(_ output: String?, state: ItemState = .complete, arguments: JSONValue = ["command": "swift test\n--filter X"]) -> Item {
        Item(
            id: "c1", threadId: "t", kind: .tool, text: "", state: state, tool: ToolCall(name: "bash", arguments: arguments, output: output),
            at: "2026-01-01T10:00:00.000Z", doneAt: state == .complete ? "2026-01-01T10:00:03.250Z" : nil)
    }

    @Test func aFinishedCommandShowsItsFields() throws {
        let run = try #require(ShellRun(item: item("built\nok"), cwd: "/repo"))
        #expect(run.call == "c1")
        #expect(run.title == "swift test")
        #expect(run.command == "swift test\n--filter X")
        #expect(run.cwd == "/repo")
        #expect(run.exitCode == 0)
        #expect(run.status == "exit 0")
        #expect(run.duration == "3.2s" || run.duration == "3.3s")
        #expect(run.tail == "built\nok")
        #expect(!run.clipped && !run.running && !run.failed)
    }

    @Test func aFailedCommandCarriesItsCode() throws {
        let run = try #require(ShellRun(item: item("Stderr:\nboom\nExit code: 2"), cwd: nil))
        #expect(run.exitCode == 2)
        #expect(run.failed)
        #expect(run.cwd == nil)
    }

    @Test func aKilledCommandHasNoCode() throws {
        let run = try #require(ShellRun(item: item("Error: command killed after 600s"), cwd: ""))
        #expect(run.exitCode == nil)
        #expect(run.status == "stopped")
        #expect(run.failed)
    }

    @Test func aCommandKilledForItsMemoryHasNoCode() throws {
        let line = "Error: killed by OOM (memory limit 8.0 GB, shared by every tool command in river-pilot-tools.slice). Use less memory: fewer parallel jobs, smaller inputs."
        for output in [line, "started\nStderr:\nallocating\n\(line)"] {
            let run = try #require(ShellRun(item: item(output), cwd: nil))
            #expect(run.exitCode == nil)
            #expect(run.status == "stopped")
            #expect(run.failed)
        }
        #expect(try #require(ShellRun(item: item("it said: Error: killed by OOM once"), cwd: nil)).exitCode == 0, "only the line the host ends with")
    }

    @Test func aRunningCommandHasNoEndYet() throws {
        let run = try #require(ShellRun(item: item(nil, state: .running, arguments: ["command": "make", "description": "Build the app"]), cwd: "/r"))
        #expect(run.running)
        #expect(run.title == "Build the app")
        #expect(run.exitCode == nil && run.duration == nil && run.status == nil)
        #expect(!run.failed)
    }

    @Test func longOutputKeepsItsEnd() throws {
        let output = (1...100).map { "line \($0)" }.joined(separator: "\n") + "\n"
        let run = try #require(ShellRun(item: item(output), cwd: nil))
        #expect(run.clipped)
        #expect(run.tail.split(separator: "\n").count == ShellRun.tailLines)
        #expect(run.tail.hasSuffix("line 100"))
    }

    @Test func jsonOutputIsTakenApart() throws {
        let run = try #require(ShellRun(item: item(#"{"stdout":"out","stderr":"err","exitCode":3}"#), cwd: nil))
        #expect(run.exitCode == 3)
        #expect(run.tail == "out\nerr")
    }

    @Test func durationsReadInTheirUnit() {
        #expect(ShellRun.duration(from: "2026-01-01T10:00:00.000Z", to: "2026-01-01T10:00:00.420Z") == "420ms")
        #expect(ShellRun.duration(from: "2026-01-01T10:00:00Z", to: "2026-01-01T10:02:05Z") == "2m 5s")
        #expect(ShellRun.duration(from: nil, to: "2026-01-01T10:02:05Z") == nil)
    }

    @Test func onlyShellCallsAreShellRuns() {
        let read = Item(id: "r", threadId: "t", kind: .tool, text: "", state: .complete, tool: ToolCall(name: "read_file", arguments: [:], output: nil))
        #expect(ShellRun(item: read, cwd: nil) == nil)
    }
}

@Suite struct TextReferenceTests {
    @Test func aWebLinkKeepsItsPercentEncoding() {
        for address in ["https://example.com/a%20b", "https://example.com/search?q=a%26b&lang=en", "http://example.com/%E2%9C%93#part%201"] {
            let url = URL(string: address)!
            #expect(TextReference(url: url) == .web(url))
            #expect(TextReference(url: url)?.url?.absoluteString == address)
        }
        let pull = URL(string: "https://github.com/acme/pilot/pull/42?notes=a%26b")!
        #expect(TextReference(url: pull) == .pullRequest(url: pull.absoluteString, number: 42))
        // A path a link carries is still read decoded.
        #expect(TextReference(url: URL(string: "src/app/Model%2Bextras.swift")!) == .file(path: "src/app/Model+extras.swift", line: nil))
    }

    @Test func targetsResolve() {
        #expect(TextReference(target: "thread:abc-123", bareFile: false) == .thread("abc-123"))
        #expect(TextReference(target: "plan:p1", bareFile: false) == .plan("p1"))
        #expect(TextReference(target: "brief:b_2", bareFile: false) == .brief("b_2"))
        #expect(
            TextReference(target: "https://github.com/acme/pilot/pull/42", bareFile: false)
                == .pullRequest(url: "https://github.com/acme/pilot/pull/42", number: 42))
        #expect(TextReference(target: "https://example.com/a?b=1", bareFile: false) == .web(URL(string: "https://example.com/a?b=1")!))
        #expect(TextReference(target: "src/app/Model.swift:12", bareFile: true) == .file(path: "src/app/Model.swift", line: 12))
        #expect(TextReference(target: "src/app/Model.swift:12", bareFile: false) == nil)
        #expect(TextReference(target: "plan:", bareFile: true) == nil)
        #expect(TextReference(target: "thread: abc", bareFile: true) == nil)
        #expect(TextReference(target: "mailto:a@b.c", bareFile: true) == nil)
    }

    @Test func filePathsAndTheirLines() {
        #expect(TextReference.file("crates/core/src/files.rs")?.path == "crates/core/src/files.rs")
        #expect(TextReference.file("files.rs:596:12")! == ("files.rs", 596))
        #expect(TextReference.file("a/b.ts#L10-L20")! == ("a/b.ts", 10))
        #expect(TextReference.file("Model.swift")! == ("Model.swift", nil))
        #expect(TextReference.file("apps/ios/Makefile")?.path == "apps/ios/Makefile")
        #expect(TextReference.file("Makefile") == nil)
        #expect(TextReference.file("foo.bar") == nil)
        #expect(TextReference.file("v1.2.h") == nil)
        #expect(TextReference.file("src/") == nil)
        #expect(TextReference.file("item.text") == nil)
        #expect(TextReference.file("a/b.swift:x") == nil)
    }

    @Test func aReferenceSurvivesItsLink() throws {
        let all: [TextReference] = [
            .file(path: "/Users/a b/src/x.swift", line: 7), .file(path: "a/b.rs", line: nil), .thread("t-1"), .plan("p"), .brief("b"),
        ]
        for reference in all {
            let url = try #require(reference.url)
            #expect(url.scheme == TextReference.scheme)
            #expect(TextReference(url: url) == reference)
        }
        let pr = TextReference.pullRequest(url: "https://github.com/a/b/pull/7", number: 7)
        #expect(TextReference(url: try #require(pr.url)) == pr)
        #expect(TextReference(url: URL(string: "plan:abc")!) == .plan("abc"))
        #expect(TextReference(url: URL(string: "river-pilot-ref://nothing")!) == nil)
    }

    @Test func plainTextIsScannedForReferences() {
        let text = "See (https://example.com/x), thread:t9. and crates/core/src/files.rs:10; not item.text or a/b or Model.swift"
        let found = TextReference.scan(text)
        #expect(found.map { String(text[$0.range]) } == ["https://example.com/x", "thread:t9", "crates/core/src/files.rs:10"])
        #expect(found.map(\.reference) == [.web(URL(string: "https://example.com/x")!), .thread("t9"), .file(path: "crates/core/src/files.rs", line: 10)])
        #expect(TextReference.scan("nothing to see here").isEmpty)
    }
}

@Suite struct WorkTraceTests {
    private func tool(_ id: String, _ name: String, _ arguments: JSONValue = [:], state: ItemState = .complete, at: String? = nil, doneAt: String? = nil) -> Item {
        Item(id: id, threadId: "t", kind: .tool, text: "", state: state, tool: ToolCall(name: name, arguments: arguments, output: nil), at: at, doneAt: doneAt)
    }

    @Test func stepsGroupExplorationAndKeepTheRestApart() {
        let items = [
            Item(id: "r", threadId: "t", kind: .reasoning, text: "think", state: .complete),
            tool("a", "read_file", ["path": "a.swift"]), tool("b", "search", ["query": "x"]), tool("c", "read_file", ["path": "a.swift"]),
            tool("d", "edit_file", ["path": "a.swift"]), tool("e", "read_file", ["path": "b.swift"]), tool("f", "bash", ["command": "ls"]),
            tool("g", "create_plan"), Item(id: "p", threadId: "t", kind: .peer, text: "hi", state: .complete, from: "other"),
            Item(id: "s", threadId: "t", kind: .tool, text: "", state: .complete),
        ]
        let steps = WorkStep.steps(items)
        #expect(steps.map(\.id) == ["r", "explore-a", "d", "e", "f", "g", "p", "s"])
        guard case .exploration(_, let explored) = steps[1], case .edit = steps[2], case .tool = steps[3], case .shell = steps[4],
            case .message = steps[6], case .tool = steps[7]
        else {
            Issue.record("unexpected steps")
            return
        }
        #expect(steps.reduce(0) { $0 + $1.events } == items.count)
        #expect(WorkStep.explorationLabel(explored, active: false) == "Explored 1 file · 1 search")
    }

    @Test func artifactsAreFoundOnceEach() {
        let items = [
            tool("1", "create_plan", ["name": "Ship it", "overview": "Steps"]), tool("2", "update_plan", ["name": "Ship it"]),
            tool("3", "create_brief", ["title": "Findings", "summary": "What we saw"]), tool("4", "create_brief", ["title": "Draft"], state: .running),
            tool("5", "bash"),
        ]
        let found = WorkArtifact.found(in: items)
        #expect(found.map(\.kind) == [.plan, .brief])
        #expect(found.map(\.title) == ["Ship it", "Findings"])
        #expect(found[0].id == "2")
        #expect(found[0].summary == "Steps")
    }

    /// A call as the daemon records it: its arguments, and the saved document as its result.
    private func wrote(_ id: String, _ name: String, _ arguments: JSONValue, saved: String) -> Item {
        Item(id: id, threadId: "t", kind: .tool, text: "", state: .complete, tool: ToolCall(name: name, arguments: arguments, output: saved))
    }

    @Test func anArtifactsDocumentIsTheOneItsResultNames() {
        let items = [
            wrote(
                "1", "create_plan", ["name": "Ship it", "overview": "Steps", "plan": "# Ship it\n\n1. Build", "todos": [["id": "a", "content": "Build", "status": "pending"]]],
                saved: #"{"id":"plan-1","kind":"plan","revision":0,"title":"Ship it","summary":"Steps","todos":[{"id":"a","content":"Build","status":"pending"}],"threadId":"t"}"#),
            wrote(
                "2", "create_brief", ["title": "Findings", "summary": "What we saw", "text": "# Findings"],
                saved: #"{"id":"brief-1","kind":"brief","revision":0,"title":"Findings","summary":"What we saw","unread":true,"archived":false,"threadId":"t"}"#),
            wrote(
                "3", "update_plan", ["id": "plan-1", "revision": 0, "plan": "# Ship it\n\n1. Build\n2. Test"],
                saved: #"{"id":"plan-1","kind":"plan","revision":1,"title":"Ship it","summary":"Steps","todos":[],"threadId":"t"}"#),
            wrote(
                "4", "update_brief", ["id": "brief-1", "revision": 0, "edits": [["old_string": "a", "new_string": "b"]]],
                saved: #"{"id":"brief-1","kind":"brief","revision":1,"title":"Findings","summary":"What we saw","threadId":"t"}"#),
        ]
        let found = WorkArtifact.found(in: items)
        #expect(found.map(\.id) == ["3", "4"])
        #expect(found.map(\.document) == ["plan-1", "brief-1"])
        #expect(found.map(\.title) == ["Ship it", "Findings"])
        #expect(found.map(\.summary) == ["Steps", "What we saw"])
        // A create whose result did not arrive names no document: its `plan` is the plan's text.
        let unanswered = WorkArtifact.found(in: [tool("5", "create_plan", ["name": "Ship it", "overview": "Steps", "plan": "# Ship it"])])
        #expect(unanswered.map(\.document) == [nil])
    }

    @Test func anUpdateWithoutATitleReplacesOnlyItsOwnDocument() {
        func saved(_ id: String, _ title: String, _ revision: Int) -> String {
            #"{"id":"\#(id)","kind":"plan","revision":\#(revision),"title":"\#(title)","summary":"About \#(title)","todos":[],"threadId":"t"}"#
        }
        let items = [
            wrote("1", "create_plan", ["name": "First", "overview": "About First", "plan": "one"], saved: saved("plan-1", "First", 0)),
            wrote("2", "create_plan", ["name": "Second", "overview": "About Second", "plan": "two"], saved: saved("plan-2", "Second", 0)),
            wrote("3", "update_plan", ["id": "plan-2", "revision": 0, "plan": "two, again"], saved: saved("plan-2", "Second", 1)),
            // Its result did not arrive, so only the document it names says which it is.
            tool("4", "update_plan", ["id": "plan-2", "revision": 1, "state": "approved"]),
            // The same title on another document is another card.
            wrote("5", "create_plan", ["name": "First", "overview": "Again", "plan": "three"], saved: saved("plan-3", "First", 0)),
        ]
        let found = WorkArtifact.found(in: items)
        #expect(found.map(\.document) == ["plan-1", "plan-2", "plan-3"])
        #expect(found.map(\.id) == ["1", "4", "5"])
        #expect(found.map(\.title) == ["First", "Second", "First"])
        #expect(found.map(\.summary) == ["About First", "About Second", "Again"])
    }

    @Test func aFinishedTurnsTotalsGoUnderItsReply() {
        func message(_ id: String, _ kind: ItemKind, at: String, state: ItemState = .complete) -> Item {
            Item(id: id, threadId: "t", kind: kind, text: "text", state: state, at: at, doneAt: at)
        }
        let work = [
            tool("w1", "bash", at: "2026-01-01T10:00:10Z", doneAt: "2026-01-01T10:01:00Z"),
            tool("w2", "read_file", at: "2026-01-01T10:01:00Z", doneAt: "2026-01-01T10:02:00Z"),
            tool("w3", "bash", at: "2026-01-01T10:06:00Z"),
        ]
        let items = [
            message("u1", .user, at: "2026-01-01T10:00:00Z"), work[0], work[1], message("a1", .assistant, at: "2026-01-01T10:03:00Z"),
            message("u2", .user, at: "2026-01-01T10:05:00Z"), work[2], message("a2", .assistant, at: "2026-01-01T10:07:00Z"),
            message("u3", .user, at: "2026-01-01T10:08:00Z"), message("a3", .assistant, at: "2026-01-01T10:08:05Z"),
        ]
        let entries = TranscriptEntry.blocks(items)
        let byID = Dictionary(uniqueKeysWithValues: work.map { ($0.id, $0) })
        let done = TurnTotals.footers(entries: entries, work: byID, running: false)
        #expect(Set(done.keys) == ["a1", "a2"])
        #expect(done["a1"]?.tools == 2)
        #expect(done["a1"]?.duration == 180)
        #expect(done["a1"]?.label == "3 min · 2 tool calls")
        #expect(done["a2"]?.label == "2 min · 1 tool call")
        // The last turn is not totalled while the thread runs; one with no work never is.
        let entriesRunning = TranscriptEntry.blocks(Array(items.prefix(7)))
        #expect(Set(TurnTotals.footers(entries: entriesRunning, work: byID, running: true).keys) == ["a1"])
    }

    @Test func anErrorLinksOnlyTheHttpsPagesItNames() {
        let text = """
            Your Example account is blocked. Submit an appeal: https://svc.example/appeal
            See src/main.rs:12 and http://127.0.0.1:8080/x, or thread:abc (https://svc.example/help).
            """
        let linked = TextReference.linkingPages(in: text)
        #expect(String(linked.characters) == text)
        let links = linked.runs.compactMap { run in run.link.map { ($0.absoluteString, String(linked[run.range].characters)) } }
        #expect(links.map(\.0) == ["https://svc.example/appeal", "https://svc.example/help"])
        #expect(links.map(\.1) == links.map(\.0))
        #expect(TextReference.linkingPages(in: "").characters.isEmpty)
        // Cut short, as a saved conversation keeps a long error, the last may be another page's.
        for end in ["", "…", ")…"] {
            let cut = TextReference.linkingPages(in: "At https://svc.example/one or https://svc.example/app\(end)", cut: true)
            #expect(cut.runs.compactMap(\.link).map(\.absoluteString) == ["https://svc.example/one"])
        }
    }

    @Test func taskItemsAreTakenApart() {
        let blocks = MarkdownParser.blocks("- [x] done\n- [ ] todo\n- plain")
        guard case .list(_, _, let items) = blocks.first, case .paragraph(_, let first) = items[0].first,
            case .paragraph(_, let second) = items[1].first, case .paragraph(_, let third) = items[2].first
        else {
            Issue.record("no list")
            return
        }
        #expect(MarkdownParser.task(first)! == (true, "done"))
        #expect(MarkdownParser.task(second)! == (false, "todo"))
        #expect(MarkdownParser.task(third) == nil)
    }
}
