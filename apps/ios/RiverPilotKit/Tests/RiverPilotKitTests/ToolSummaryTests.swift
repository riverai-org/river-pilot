import Testing

@testable import RiverPilotKit

struct ToolSummaryTests {
    private func summary(_ name: String, _ arguments: JSONValue, output: String? = nil, state: ItemState = .complete) -> ToolSummary {
        ToolSummary(ToolCall(name: name, arguments: arguments, output: output), state: state)
    }

    @Test func aToolCallIsOneLineNamingWhatItDid() {
        #expect(summary("warp", ["op": "send", "thread": "t1", "text": "Finish the scan"]).title == "Send to thread")
        #expect(summary("ask_question", ["questions": [["question": "Which caches may go?", "options": ["All", "None"]]]]).title == "Ask Which caches may go?")
        #expect(summary("ask_question", ["questions": [["question": "A?"], ["question": "B?"]]]).title == "Ask 2 questions")
        #expect(summary("bash", ["command": "git  status\n--short", "description": "Show changed files"]).title == "Show changed files")
        #expect(summary("bash", ["command": "git  status\n--short"]).title == "git status --short")
        #expect(summary("read_file", ["path": "/repo/src/main.rs", "offset": 10, "limit": 40]).title == "Read main.rs L10–50")
        #expect(summary("read_file", ["path": "/repo/src/main.rs"], state: .running).title == "Reading main.rs")
        #expect(summary("edit_file", ["path": "/a/x.swift", "edits": [["path": "/a/y.swift"], ["path": "/a/x.swift"]]]).title == "Edited 2 files")
        #expect(summary("watch_pr", ["url": "https://github.com/o/r/pull/42"]).title == "Watched PR #42")
        #expect(summary("some_mcp_tool", ["anything": true]).title == "some_mcp_tool")
        #expect(summary("read_file", .string(#"{"path":"/repo/a.md"}"#)).title == "Read a.md")
        #expect(summary("read_file", ["path": "/a.md", "offset": 9_223_372_036_854_775_807.0, "limit": 1e300]).title.hasPrefix("Read a.md L"))
    }

    @Test func expandedArgumentsAreReadableAndOutputJSONIsIndented() {
        let ask = summary(
            "warp", ["op": "send", "text": "Finish the scan", "threads": ["a", "b"], "title": ""],
            output: #"{"thread":"t1","delivery":"event"}"#)
        #expect(ask.fields == [
            ToolSummary.Field(name: "op", value: "send"),
            ToolSummary.Field(name: "text", value: "Finish the scan"),
            ToolSummary.Field(name: "threads", value: "[\n  \"a\",\n  \"b\"\n]"),
        ])
        #expect(ask.output == "{\n  \"delivery\" : \"event\",\n  \"thread\" : \"t1\"\n}")
        #expect(summary("bash", ["command": "ls"], output: "a\nb").output == "a\nb")
        #expect(summary("bash", ["command": "ls"], output: "42").output == "42")
        #expect(summary("bash", ["command": "ls"], output: #"{"id":9007199254740993}"#).output == "{\n  \"id\" : 9007199254740993\n}")
    }

    @Test func longTextIsCutAtALineEnd() throws {
        #expect(ToolSummary.cut("short") == nil)
        let lines = (1...200).map { "line \($0)" }.joined(separator: "\n")
        let cut = try #require(ToolSummary.cut(lines))
        #expect(cut.count <= ToolSummary.preview)
        #expect(lines.hasPrefix(cut + "\n"))
    }
}
