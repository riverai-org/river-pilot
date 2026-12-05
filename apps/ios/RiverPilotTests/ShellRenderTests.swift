import RiverPilotKit
import SwiftUI
import Testing

@testable import RiverPilot

/// Renders of the shell and the parts the pages share, in light and dark.
@MainActor
struct ShellRenderTests {
    private let model = AppModel(
            keys: InMemoryDeviceKeyStore(), pairings: InMemoryDirectPairingStore(), transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore())

    private func fleet(_ id: String, _ title: String, _ status: ThreadStatus = .idle, unread: Bool = false, requests: [Item] = [], warp: String? = "Payments") -> FleetThread {
        FleetThread(
            hostId: "h", hostName: "Studio Mac",
            thread: RiverPilotThread(id: id, title: title, lastUsedAt: Date().addingTimeInterval(-360).ISO8601Format(), status: status, unread: unread, runningTools: status == .running ? ["bash"] : nil),
            requests: requests, warpName: warp)
    }

    @Test func rendersTheHeaderWithItsBar() throws {
        var count = FleetCount()
        count[.needsYou] = 2
        count[.stopped] = 1
        count[.working] = 4
        count[.finished] = 2
        count[.quiet] = 8
        let threads = BarPart.threads(count)
        try RenderPreview.write("root-header") {
            VStack(alignment: .leading, spacing: 8) {
                RootHeader(label: "Threads", headline: "17 threads", bar: threads, key: threads)
                RootHeader(label: "Chief of Staff", headline: "No Chief of Staff yet", note: "Start one in River Pilot on your computer, and it opens here.")
            }
        }
    }

    /// The two screens that name the computer a phone is paired with:
    /// Settings, and the sheet a computer out of reach opens.
    @Test func rendersSettingsAndTheOfflineSheet() throws {
        try RenderPreview.write("settings") {
            SettingsView(model: model).frame(height: 640)
        }
        try RenderPreview.write("offline-sheet") {
            OfflineSheet(model: model).frame(height: 420)
        }
    }

    @Test func rendersTheTabBarWithNewMessage() throws {
        try RenderPreview.write("tab-bar") {
            TabDock(model: model).frame(maxWidth: .infinity).padding(.vertical, 8)
        }
    }

    @Test func rendersRequestCardsAndRows() throws {
        let request: JSONValue = [
            "id": "q", "threadId": "t", "kind": "question", "text": "", "state": "pending",
            "request": [
                "id": "q", "question": true,
                "questions": [[
                    "id": "q1",
                    "question": "Two partners still call the old endpoint, about 40 times a day. Keep it alive behind a flag, or retire it now?",
                    "options": ["Keep it behind a flag for 30 days", "Retire it now and return 410"],
                ]],
            ],
        ]
        let question: Item = try request.decode()
        let pending: JSONValue = [
            "id": "ap", "threadId": "t", "kind": "approval", "text": "git push --force-with-lease origin ci/runner-upgrade",
            "state": "pending", "request": ["id": "req", "question": false],
        ]
        let approval: Item = try pending.decode()
        try RenderPreview.write("request-cards") {
            VStack(spacing: 12) {
                QuestionCard(
                    item: question, hostId: "h", store: model.store, placement: .transcript)
                ApprovalCard(
                    item: approval, hostId: "h", store: model.store, placement: .transcript)
            }
        }
        try RenderPreview.write("fleet-rows") {
            VStack(spacing: 0) {
                FleetRow(thread: fleet("s", "Profile cold start", .failed), detail: "Stopped before it finished · 12 min ago", chevron: true)
                RowDivider(first: false)
                FleetRow(thread: fleet("w", "Reconcile ledger exports", .running), detail: "Running a command · Payments", chevron: true)
                RowDivider(first: false)
                FleetRow(
                    thread: fleet("f", "Refund rounding bug", unread: true),
                    detail: "Fixed. Refunds now round **half-even**, the same as charges. Opened PR #479.",
                    time: Date().addingTimeInterval(-3_600), twoLines: true)
            }
            .riverPilotCard()
        }
    }

    @Test func rendersThreadParts() throws {
        let items = try WorkRenderTests.items()
        let running: JSONValue = [
            "id": "live", "threadId": "t", "kind": "tool", "text": "", "state": "running",
            "tool": ["name": "bash", "arguments": ["command": "pytest tests/export"]],
            "at": .string(Date().addingTimeInterval(-120).ISO8601Format()),
        ]
        let live: Item = try running.decode()
        func pr(_ number: Int, draft: Bool, checks: String, review: String?) throws -> DashboardPR {
            let url = JSONValue.string("https://github.com/o/r/pull/\(number)")
            let value: JSONValue = [
                "id": url, "url": url, "number": .number(Double(number)), "threadId": "t", "threadTitle": "Reconcile ledger exports",
                "title": "Sum ledger lines before rounding", "state": "OPEN", "isDraft": .bool(draft), "checks": .string(checks),
                "reviewDecision": review.map(JSONValue.string) ?? .null, "autoMerge": false,
            ]
            return try value.decode()
        }
        let draft = try pr(481, draft: true, checks: "pending", review: nil)
        let approved = try pr(479, draft: false, checks: "passed", review: "APPROVED")
        try RenderPreview.write("thread-parts") {
            VStack(alignment: .leading, spacing: 14) {
                PullRequestStrip(pr: draft)
                PullRequestStrip(pr: approved)
                UserBubble(text: "Use the staging key instead.", note: "Joining turn")
                UserBubble(text: "The March export is a few cents off the ledger. Find out why and fix it.", note: "Queued")
                WorkLine(summary: WorkSummary(items: items), live: false)
                MarkdownView(text: "The export rounds each line and then adds them up; the ledger adds first and rounds once.")
                WorkLine(summary: WorkSummary(items: items + [live]), live: true)
                StoppedBanner(disconnected: false)
            }
        }
    }
}
