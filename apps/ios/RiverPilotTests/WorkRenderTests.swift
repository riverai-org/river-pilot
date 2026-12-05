import RiverPilotKit
import SwiftUI
import Testing

@testable import RiverPilot

@MainActor
struct WorkRenderTests {
    private static func tool(_ id: String, _ name: String, _ arguments: JSONValue, output: String) throws -> Item {
        let item: JSONValue = [
            "id": .string(id), "threadId": "t", "kind": "tool", "state": "complete", "text": "",
            "tool": ["name": .string(name), "arguments": arguments, "output": .string(output)],
        ]
        return try item.decode()
    }

    static func items() throws -> [Item] {
        let question = "The build cache is at 91% of 2 TB. The largest entries are three nightly snapshots of about 180 GB each and a folder of old benchmark traces. Which of these may go? (Pick any.)"
        let listing = (1...60).map { "\($0)\tlet value\($0) = compute(\($0))" }.joined(separator: "\n")
        return [
            Item(id: "r", threadId: "t", kind: .reasoning, text: "Checking what the cache holds before asking.", state: .complete),
            try tool("ask", "ask_question", [
                "questions": [["question": .string(question), "options": ["The three nightly snapshots (~540 GB)", "Keep everything"], "multiple": true]],
            ], output: #"{"needs":[{"id":"decision:4f1c:The build cache is at 91% of 2 TB.","questionId":"9b2e7d40-1c55-4a8e-b1f2-6d0f3a9c2e11"}],"status":"posted","instruction":"Posted to Needs you; this thread is not paused. Keep working."}"#),
            try tool("send", "warp", [
                "op": "send", "kind": "message", "thread": "db05340f-2ea3-46e7-b624-841361191d6d",
                "text": "Good report. Finish the scan, size the next three trees on your list, then stop and send the table.",
            ], output: #"{"thread":"db05340f-2ea3-46e7-b624-841361191d6d","delivery":"event","event":"630ab17d-cc44-49ae-852b-5da7ed2d9200"}"#),
            try tool("bash", "bash", ["command": "git status --short", "description": "Show changed files"], output: " M src/main.rs\n?? notes.md"),
            try tool("read", "read_file", ["path": "/repo/src/main.rs", "offset": 1, "limit": 60], output: listing),
        ]
    }

    @Test func rendersTheWorkingSheet() throws {
        let store = AppModel(
            keys: InMemoryDeviceKeyStore(), pairings: InMemoryDirectPairingStore(), transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore()).store
        let items = try Self.items()
        try RenderPreview.write("working") {
            VStack(alignment: .leading, spacing: 16) {
                ForEach(items) { item in
                    WorkItemRow(item: item, hostId: "h", store: store, fromTitle: nil, onOpenThread: { _ in })
                }
            }
        }
    }

    @Test func rendersExpandedToolCalls() throws {
        let tools = try Self.items().compactMap { item in item.tool.map { ToolSummary($0, state: item.state) } }
        try RenderPreview.write("working-expanded") {
            VStack(alignment: .leading, spacing: 16) {
                ForEach(tools, id: \.self) { summary in
                    ToolRow(summary: summary, expanded: true)
                }
            }
        }
    }
}
