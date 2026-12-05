import RiverPilotKit
import SwiftUI
import Testing

@testable import RiverPilot

@MainActor
struct ThemeRenderTests {
    private static func row(_ title: String, _ status: ThreadStatus, unread: Bool = false, needsYou: Bool = false) -> ThreadRow {
        ThreadRow(
            hostId: "h", hostName: "Mac", hostOnline: true,
            thread: RiverPilotThread(id: title, title: title, status: status, unread: unread),
            attention: needsYou || status == .waiting ? .waiting : status.isBusy ? .running : unread ? .unread : .idle,
            warpName: nil)
    }

    private let model = AppModel(
            keys: InMemoryDeviceKeyStore(), pairings: InMemoryDirectPairingStore(), transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore())

    @Test func rendersEveryThreadMark() throws {
        let rows = [
            Self.row("Needs an answer", .waiting),
            Self.row("Needs an answer, unread", .waiting, unread: true),
            Self.row("Working", .running),
            Self.row("Working, unread", .running, unread: true),
            Self.row("Waiting on other threads", .delegating),
            Self.row("Idle, unread", .idle, unread: true),
            Self.row("Idle", .idle),
            Self.row("Failed", .failed),
            Self.row("Failed, unread", .failed, unread: true),
            Self.row("Disconnected", .disconnected),
            Self.row("Stopped", .killed),
        ]
        #expect(Set(rows.map(\.mark.shape)).count == 6, "every shape is on the sheet")
        try RenderPreview.write("thread-marks") {
            VStack(alignment: .leading, spacing: 14) {
                ForEach(rows) { ThreadRowButton(model: model, row: $0, depth: 0, showHost: false) }
            }
        }
    }

    @Test func rendersThePalette() throws {
        let swatches: [(String, Color)] = [
            ("page", Theme.Palette.page), ("card", Theme.Palette.card), ("quiet", Theme.Palette.quiet),
            ("surface", Theme.Palette.surface), ("inset", Theme.Palette.inset), ("border", Theme.Palette.border),
            ("muted", Theme.Palette.muted), ("subtle", Theme.Palette.subtle), ("accent", Theme.Palette.accent),
            ("unread", Theme.Palette.unread), ("needsYou", Theme.Palette.needsYou), ("needsYouInk", Theme.Palette.needsYouInk),
            ("error", Theme.Palette.error), ("warning", Theme.Palette.warning), ("success", Theme.Palette.success),
        ]
        try RenderPreview.write("theme-palette") {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(swatches, id: \.0) { name, color in
                    HStack(spacing: 12) {
                        Theme.shape(Theme.Radius.block).fill(color).frame(width: 44, height: 28)
                        Text(name).font(Theme.Typeface.code)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @Test func rendersMessages() throws {
        try RenderPreview.write("messages") {
            VStack(alignment: .leading, spacing: 12) {
                UserBubble(text: "Which trees are the largest?", note: "Queued")
                MarkdownView(text: "Three nightly snapshots, about 180 GB each.\n\n```sh\nlfs df -h /shared\n```")
                MarkdownView(text: "Scan finished for the first tree.")
                    .padding(10)
                    .background(Theme.Palette.surface)
                    .clipShape(Theme.shape(Theme.Radius.bubble))
                Text("The host stopped answering.").font(.footnote).foregroundStyle(Theme.Palette.error)
            }
        }
    }
}
