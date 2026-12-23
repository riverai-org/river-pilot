import RiverPilotKit
import SwiftUI
import Testing
import UIKit

@testable import RiverPilot

@MainActor
struct NavigationTests {
    @Test func placementShortcutYieldsToEmptyEditorsAndTheirInputViews() {
        let field = UITextField()
        let composer = UITextView()
        let input = UIView()
        composer.addSubview(input)
        #expect(PlacementUndoShortcut.editingText(in: field))
        #expect(PlacementUndoShortcut.editingText(in: composer))
        #expect(PlacementUndoShortcut.editingText(in: input))
        #expect(!PlacementUndoShortcut.editingText(in: UIButton()))
    }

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

    /// Phantom zero-height `keyboardWillShow` notifications (such as iOS 27 on iPhone Duo
    /// during rotation or fold transitions) must never hide the floating tab dock.
    @Test func phantomKeyboardNotificationsKeepTheTabDockVisible() throws {
        let model = AppModel(
            keys: InMemoryDeviceKeyStore(),
            pairings: InMemoryDirectPairingStore(
                DirectPairing(
                    url: URL(string: "wss://127.0.0.1:9/client")!, pin: Data(count: 32), hostId: "h", hostName: "Mac",
                    device: "d")),
            transportKeys: InMemoryTransportKeyStore(), removals: InMemoryPendingRemovalStore())
        let controller = UIHostingController(rootView: RootView(model: model))
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 951, height: 669))
        window.rootViewController = controller
        window.makeKeyAndVisible()
        defer { window.isHidden = true }

        controller.view.layoutIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.35))
        controller.view.layoutIfNeeded()

        let reader = try #require(views(in: controller.view, matching: FoldReaderView.self).first)
        func dockVisible() -> Bool {
            TabDockOverlay.shouldShow(
                twoPane: true,
                pathEmpty: model.path(model.selectedTab).isEmpty,
                keyboardCoversBottom: reader.fold.keyboardCoversBottom)
        }

        #expect(dockVisible(), "tab dock is initially visible")

        NotificationCenter.default.post(
            name: UIResponder.keyboardWillShowNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 273, y: -24, width: 662.43, height: 0))])
        #expect(dockVisible(), "phantom zero-height keyboardWillShow keeps the tab dock visible")

        NotificationCenter.default.post(
            name: UIResponder.keyboardWillShowNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 0, y: 405, width: 951, height: 264))])
        #expect(!dockVisible(), "real docked keyboard hides the tab dock")

        NotificationCenter.default.post(
            name: UIResponder.keyboardWillHideNotification, object: nil,
            userInfo: [UIResponder.keyboardFrameEndUserInfoKey: NSValue(cgRect: CGRect(x: 0, y: 669, width: 951, height: 264))])
        #expect(dockVisible(), "hiding the keyboard restores the tab dock")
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
