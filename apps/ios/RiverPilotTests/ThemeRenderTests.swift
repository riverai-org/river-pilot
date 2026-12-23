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

    @Test func clearwaterWarpsHaveNoOutlineAndReadableWash() throws {
        func luminance(_ color: UIColor) -> Double {
            var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 1
            color.getRed(&r, green: &g, blue: &b, alpha: &a)
            func linear(_ c: CGFloat) -> Double {
                let v = Double(c)
                return v <= 0.04045 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4)
            }
            return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        }
        func contrast(_ a: UIColor, _ b: UIColor) -> Double {
            let l1 = luminance(a), l2 = luminance(b)
            return (max(l1, l2) + 0.05) / (min(l1, l2) + 0.05)
        }

        let light = UITraitCollection { traits in
            traits.userInterfaceStyle = .light
            traits.palette = .clearwater
        }
        let dark = UITraitCollection { traits in
            traits.userInterfaceStyle = .dark
            traits.palette = .clearwater
        }
        let darkPureBlack = UITraitCollection { traits in
            traits.userInterfaceStyle = .dark
            traits.palette = .clearwater
            traits.pureBlack = true
        }
        for traits in [light, dark, darkPureBlack] {
            let page = UIColor(Theme.Palette.page).resolvedColor(with: traits)
            let card = UIColor(Theme.Palette.card).resolvedColor(with: traits)
            let text = Theme.threadInkUI.resolvedColor(with: traits)
            let muted = Theme.threadMutedUI.resolvedColor(with: traits)
            let unwarpedFill = UIColor(Theme.Palette.warpFill(nil)).resolvedColor(with: traits)
            let unwarpedEdge = UIColor(Theme.Palette.warpEdge(nil)).resolvedColor(with: traits)
            #expect(unwarpedEdge.cgColor.alpha == 0, "Clearwater unwarped sections have no border")
            var ur: CGFloat = 0, ug: CGFloat = 0, ub: CGFloat = 0, ua: CGFloat = 0
            var pr: CGFloat = 0, pg: CGFloat = 0, pb: CGFloat = 0, pa: CGFloat = 0
            unwarpedFill.getRed(&ur, green: &ug, blue: &ub, alpha: &ua)
            page.getRed(&pr, green: &pg, blue: &pb, alpha: &pa)
            #expect(abs(ur - pr) < 0.005 && abs(ug - pg) < 0.005 && abs(ub - pb) < 0.005, "Clearwater unwarped rows sit flush on page ground")
            for index in 0..<Theme.Palette.warpCount {
                let edge = UIColor(Theme.Palette.warpEdge(index)).resolvedColor(with: traits)
                #expect(edge.cgColor.alpha == 0, "Clearwater warp \(index) has no border")

                let fill = UIColor(Theme.Palette.warpFill(index)).resolvedColor(with: traits)
                let expectedFill = Theme.mixOKLab(
                    UIColor(Theme.Palette.warp(index)).resolvedColor(with: traits),
                    share: Theme.Palette.clearwaterFillShare,
                    with: card)
                var fr: CGFloat = 0, fg: CGFloat = 0, fb: CGFloat = 0, fa: CGFloat = 0
                var er: CGFloat = 0, eg: CGFloat = 0, eb: CGFloat = 0, ea: CGFloat = 0
                fill.getRed(&fr, green: &fg, blue: &fb, alpha: &fa)
                expectedFill.getRed(&er, green: &eg, blue: &eb, alpha: &ea)
                #expect(abs(fr - er) < 0.005 && abs(fg - eg) < 0.005 && abs(fb - eb) < 0.005, "Clearwater warp \(index) fill matches desktop OKLab wash")

                // Hold every Clearwater warp ink & text pair to WCAG 4.5:1, matching desktop clearwater-warps.test.ts.
                let ink = UIColor(Theme.Palette.warpInk(index)).resolvedColor(with: traits)
                let inkMuted = UIColor(Theme.Palette.warpInkMuted(index)).resolvedColor(with: traits)
                #expect(contrast(ink, fill) >= 4.5, "Clearwater warp \(index) ink contrast")
                #expect(contrast(inkMuted, fill) >= 4.5, "Clearwater warp \(index) muted ink contrast")
                #expect(contrast(text, fill) >= 4.5, "Clearwater warp \(index) text contrast")
                #expect(contrast(muted, fill) >= 4.5, "Clearwater warp \(index) muted text contrast")
            }
        }
        // Other themes keep their visible warp outlines.
        for palette in PaletteID.allCases where palette != .clearwater {
            let traits = UITraitCollection { traits in
                traits.userInterfaceStyle = .light
                traits.palette = palette
            }
            #expect(UIColor(Theme.Palette.warpEdge(0)).resolvedColor(with: traits).cgColor.alpha > 0.2)
            #expect(UIColor(Theme.Palette.warpEdge(nil)).resolvedColor(with: traits).cgColor.alpha > 0.5)
        }
        try RenderPreview.write("clearwater-warps") {
            VStack(spacing: 12) {
                ForEach(0..<3, id: \.self) { idx in
                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text(["Staff", "Rapids", "Crash backlog"][idx])
                                .font(Theme.Typeface.warpName)
                                .foregroundStyle(Theme.Palette.warpInk(idx))
                            Spacer()
                            Image(systemName: "plus")
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(Theme.Palette.warpInkMuted(idx))
                        }
                        Text("Sample thread")
                            .font(Theme.Typeface.threadRow)
                            .foregroundStyle(.primary)
                    }
                    .padding(12)
                    .background(Theme.Palette.warpFill(idx), in: Theme.shape(Theme.Radius.warp))
                    .overlay(Theme.shape(Theme.Radius.warp).stroke(Theme.Palette.warpEdge(idx), lineWidth: 1))
                }
            }
            .padding(12)
            .background(Theme.Palette.page)
            .environment(\.palette, .clearwater)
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
