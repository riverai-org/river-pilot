import RiverPilotKit
import SwiftUI
import Testing
import UIKit

@testable import RiverPilot

@MainActor
struct NavigationTests {
    /// The app draws its own tab bar, so the system's stays hidden, and no
    /// root page has a large title.
    @Test func theShellHidesTheSystemTabBarAndHasNoLargeTitles() {
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(),
            pairings: InMemoryDirectPairingStore(
                DirectPairing(
                    url: URL(string: "wss://127.0.0.1:9/client")!, pin: Data(count: 32), hostId: "h", hostName: "Mac",
                    device: "d")),
            transportKeys: InMemoryTransportKeyStore(), removals: InMemoryPendingRemovalStore())
        let controller = UIHostingController(rootView: RootView(model: model))
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 390, height: 844))
        window.rootViewController = controller
        window.makeKeyAndVisible()
        controller.view.layoutIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        controller.view.layoutIfNeeded()
        let tabBars = views(in: controller.view, matching: UITabBar.self)
        let shown = tabBars.filter { bar in
            !bar.isHidden && bar.alpha > 0.01 && bar.window != nil && bar.convert(bar.bounds, to: nil).intersects(window.bounds)
                && !bar.subviews.allSatisfy { $0.isHidden || $0.alpha < 0.01 }
        }
        #expect(shown.isEmpty, "\(tabBars.map { "\($0.frame) hidden \($0.isHidden) alpha \($0.alpha)" })")
        // Root pages draw their own bar (`RootChrome`); any system bar still present must not be a large title.
        let navigationBars = views(in: controller.view, matching: UINavigationBar.self)
        // On iOS 27 a new bar's first layout is at large-title height; its
        // inline-title layout settles on a later run-loop turn, so wait for
        // the bars to settle before measuring them.
        let deadline = Date().addingTimeInterval(5)
        while !navigationBars.allSatisfy({ $0.isHidden || $0.frame.height <= 60 }) && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.05))
            controller.view.layoutIfNeeded()
        }
        #expect(navigationBars.allSatisfy { $0.isHidden || $0.frame.height <= 60 })
        window.isHidden = true
    }

    @Test func theTabsAreThreadsPullRequestsAndSearch() {
        #expect(AppTab.allCases == [.threads, .docs, .pullRequests, .search])
        #expect(AppModel(
            keys: InMemoryDeviceKeyStore(), pairings: InMemoryDirectPairingStore(), transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore()).selectedTab == .threads, "the app opens on Threads")
    }

    private func views<T: UIView>(in root: UIView, matching type: T.Type) -> [T] {
        (root as? T).map { [$0] } ?? root.subviews.flatMap { views(in: $0, matching: type) }
    }
}
