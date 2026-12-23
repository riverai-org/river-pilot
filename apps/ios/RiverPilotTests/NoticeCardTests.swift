import RiverPilotKit
import SwiftUI
import Testing
import UIKit

@testable import RiverPilot

@MainActor
struct NoticeCardTests {
    private static let daemon = "~/.local/share/river-pilot/daemon/current/river-pilot-daemon"
    private static let said = [
        "No model provider is configured; add one in Settings, or sign in with `\(daemon) sign-in code hosted`",
        "Sign in to Hosted in Settings, or with `\(daemon) sign-in code hosted`, to use this provider",
        "refreshing a rejected sign-in: Your Hosted session has ended. Sign in to Hosted again in Settings, or with `\(daemon) sign-in code hosted`.",
        "Review data sharing before you try again, in Settings or with `\(daemon) sign-in sharing hosted`.",
        "Your Hosted account is blocked. If you think this is a mistake, submit an appeal: https://svc.example/appeal",
    ]

    private func card(_ text: String) -> NoticeCard {
        NoticeCard(item: Item(id: "e", threadId: "t", kind: .error, text: text, state: .complete))
    }

    /// How much taller `text` makes the card than one line does, and how much taller it is itself.
    private func growth(_ text: String, _ size: DynamicTypeSize) -> (card: CGFloat, text: CGFloat) {
        func height(_ view: some View, _ width: CGFloat) -> CGFloat {
            let controller = UIHostingController(rootView: view.frame(width: width).dynamicTypeSize(size))
            controller.safeAreaRegions = []
            return controller.sizeThatFits(in: CGSize(width: width, height: .greatestFiniteMagnitude)).height
        }
        func plain(_ text: String) -> some View {
            Text(text).font(Theme.Typeface.codeSmall).fixedSize(horizontal: false, vertical: true)
        }
        let width: CGFloat = 375 - 2 * Theme.Metrics.margin
        return (height(card(text), width) - height(card("x"), width), height(plain(text), width - 24) - height(plain("x"), width - 24))
    }

    /// Whoever has only the phone reads the whole command to run on the
    /// computer without a tap, at the text sizes they may have chosen.
    @Test(arguments: [DynamicTypeSize.large, .xxxLarge, .accessibility3])
    func aHostsWayOutIsReadWithoutATap(size: DynamicTypeSize) {
        for text in Self.said {
            let growth = growth(text, size)
            #expect(abs(growth.card - growth.text) < 2, "\(size): the card grows \(growth.card) for \(growth.text) of text")
        }
    }

    @Test func aLongErrorIsCutUntilAsked() {
        let growth = growth((1...40).map { "line \($0)" }.joined(separator: "\n"), .large)
        #expect(growth.card < growth.text / 2)
    }

    @Test func rendersHostErrors() throws {
        for (name, size) in [("host-errors", DynamicTypeSize.large), ("host-errors-large-text", .xxxLarge)] {
            try RenderPreview.write(name) {
                VStack(spacing: 12) { ForEach(Self.said, id: \.self) { card($0) } }.dynamicTypeSize(size)
            }
        }
    }
}
