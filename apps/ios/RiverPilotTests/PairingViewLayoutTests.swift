import RiverPilotKit
import Foundation
import SwiftUI
import Testing
import UIKit

@testable import RiverPilot

private let layoutV2Code = Data(repeating: 0x7E, count: 32).base64URL
private let layoutV2Link = "river-pilot://pair?v=2&node=\(fakeDaemon.endpointId)&code=\(layoutV2Code)&host=h1&name=Ada%27s%20Mac"

/// Hosts `PairingView` at iPhone 17 dimensions (402×874 pt) to guard against:
/// - pairing progress, 6-digit approval + Cancel, or failure sections being
///   pushed below the fold under the setup instructions;
/// - a parent `Section` accessibility modifier clobbering child row identifiers
///   (`pairing-digits`, `pairing-offline`) in UIKit's accessibility tree.
@MainActor
@Suite(.serialized, .timeLimit(.minutes(1)))
struct PairingViewLayoutTests {
    private static let viewport = CGRect(x: 0, y: 0, width: 402, height: 874)
    /// Margin reserved at the bottom of the screen for the home indicator.
    private static let bottomInset: CGFloat = 54

    private func makeModel(client: FakeClient) -> AppModel {
        let core = PhoneCore(
            parseLink: { text in
                guard text == layoutV2Link else { return .v1(try PairingLink(parsing: text)) }
                return .v2(IrohPairingLink(daemon: fakeDaemon, code: layoutV2Code, host: "h1", name: "Ada's Mac"))
            },
            newTransportSecret: { Data(repeating: 0x11, count: 32) },
            makeClient: { _, _, _ in client })
        return AppModel(
            keys: InMemoryDeviceKeyStore(key: SoftwareDeviceKey()),
            pairings: InMemoryDirectPairingStore(),
            transportKeys: InMemoryTransportKeyStore(),
            removals: InMemoryPendingRemovalStore(),
            core: core,
            device: PhoneDeviceInfo(platform: "ios", model: "iPhone 17", os: "iOS 27.2", appVersion: "1.0"),
            sleep: { _ in try await Task.sleep(for: .seconds(3_600)) })
    }

    private func mount(_ model: AppModel, replacing: Bool = false) -> (UIWindow, UIHostingController<AnyView>) {
        let host = UIHostingController(rootView: AnyView(NavigationStack { PairingView(model: model, replacing: replacing) }))
        let window = UIWindow(frame: Self.viewport)
        if let scene = UIApplication.shared.connectedScenes.first as? UIWindowScene {
            window.windowScene = scene
        }
        // Apply viewport after attaching the windowScene so scene sizing cannot overwrite it.
        window.frame = Self.viewport
        window.rootViewController = host
        window.isHidden = false
        host.view.frame = window.bounds
        host.view.layoutIfNeeded()
        return (window, host)
    }

    private func foldLimit(for window: UIWindow) -> CGFloat {
        min(Self.viewport.height, window.bounds.height) - Self.bottomInset
    }

    /// Pumps SwiftUI/UIKit layout and display until `condition` holds or the
    /// bounded deadline expires.
    @discardableResult
    private func waitForLayout(
        _ window: UIWindow, _ host: UIHostingController<AnyView>, until condition: () -> Bool
    ) async -> Bool {
        let deadline = ContinuousClock.now + .seconds(5)
        while true {
            host.view.setNeedsLayout()
            host.view.layoutIfNeeded()
            _ = UIGraphicsImageRenderer(bounds: window.bounds).image { _ in
                window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
            }
            if condition() { return true }
            guard ContinuousClock.now < deadline else { return false }
            try? await Task.sleep(for: .milliseconds(20))
            await Task.yield()
        }
    }

    private func waitUntil(_ condition: () -> Bool) async -> Bool {
        let deadline = ContinuousClock.now + .seconds(5)
        while !condition() {
            guard ContinuousClock.now < deadline else { return false }
            try? await Task.sleep(for: .milliseconds(20))
            await Task.yield()
        }
        return true
    }

    private func findCollectionView(in view: UIView) -> UICollectionView? {
        if let cv = view as? UICollectionView { return cv }
        for sub in view.subviews {
            if let found = findCollectionView(in: sub) { return found }
        }
        return nil
    }

    private func itemFrames(in cv: UICollectionView, section: Int, window: UIWindow) throws -> [CGRect] {
        try #require(section < cv.numberOfSections, "expected section \(section) in \(cv.numberOfSections) sections")
        return (0..<cv.numberOfItems(inSection: section)).compactMap { item in
            guard let attrs = cv.layoutAttributesForItem(at: IndexPath(item: item, section: section)) else { return nil }
            return cv.convert(attrs.frame, to: window)
        }
    }

    /// Walks the SwiftUI value tree of `root` via `Mirror` and returns every
    /// `ModifiedContent` modifier type applied directly to a `Section`.
    /// A `Section`-level accessibility modifier clobbers child identifiers
    /// (`pairing-digits`, `pairing-offline`) in UIKit's AX tree.
    private static func sectionAccessibilityModifiers(in root: Any) -> [String] {
        var offending: [String] = []
        func walk(_ value: Any) {
            let typeName = String(describing: type(of: value))
            let mirror = Mirror(reflecting: value)
            if typeName.hasPrefix("ModifiedContent<") {
                var contentType: String?
                var modifierType: String?
                for child in mirror.children {
                    if child.label == "content" { contentType = String(describing: type(of: child.value)) }
                    if child.label == "modifier" { modifierType = String(describing: type(of: child.value)) }
                }
                if let contentType, let modifierType,
                    contentType.hasPrefix("Section<"),
                    modifierType.localizedCaseInsensitiveContains("Accessibility")
                {
                    offending.append("\(contentType) <- \(modifierType)")
                }
            }
            for child in mirror.children { walk(child.value) }
        }
        walk(root)
        return offending
    }

    private func expectAboveFold(_ frame: CGRect, limit: CGFloat, _ context: String) {
        #expect(
            frame.minY >= 0 && frame.height > 0 && frame.maxY < limit,
            "\(context) must sit strictly above the fold [0, \(limit)) with positive height (frame=\(frame))")
    }

    @Test func approvalSectionRendersRightUnderHeaderAboveTheFoldAndDoesNotClobberChildIdentifiers() async throws {
        let client = FakeClient()
        let model = makeModel(client: client)
        let (window, host) = mount(model)
        defer {
            model.cancelPairing()
            window.isHidden = true
            window.rootViewController = nil
            window.windowScene = nil
        }

        let limit = foldLimit(for: window)
        try #require(window.bounds.height >= 667, "unexpectedly tiny test viewport: \(window.bounds)")

        // Idle: 3 sections (header, "On your computer" [3], "On this phone" [3]).
        try #require(await waitForLayout(window, host) {
            self.findCollectionView(in: host.view!)?.numberOfSections == 3
        })
        let cv = try #require(findCollectionView(in: host.view!), "Form is backed by UICollectionView")

        // Simulate a user who scrolled down before pairing began; transitioning
        // to awaitingApproval must bring the status section into view above the fold.
        cv.setContentOffset(CGPoint(x: 0, y: 120), animated: false)

        model.pair(link: layoutV2Link)
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        dial.give(.awaitingApproval(digits: "418207"))
        try #require(await waitUntil { model.pairingState == .awaitingApproval(name: "Ada's Mac", digits: "418207") })

        try #require(await waitForLayout(window, host) {
            guard cv.numberOfSections == 4, cv.numberOfItems(inSection: 1) == 4 else { return false }
            guard let frames = try? self.itemFrames(in: cv, section: 1, window: window), frames.count == 4 else { return false }
            return frames.allSatisfy { $0.minY >= 0 && $0.height > 0 && $0.maxY < limit }
        })

        let frames = try itemFrames(in: cv, section: 1, window: window)
        try #require(frames.count == 4)
        for (index, frame) in frames.enumerated() {
            expectAboveFold(frame, limit: limit, "approval row \(index)")
        }

        // Guard against a Section-level accessibility modifier clobbering `pairing-digits`.
        let status = PairingView(model: model).statusSection
        let clobbering = Self.sectionAccessibilityModifiers(in: status)
        #expect(clobbering.isEmpty, "Section must not carry an accessibility modifier that clobbers child identifiers: \(clobbering)")
    }

    @Test func pairingProgressAndFailureSectionsRenderAboveTheFoldWithoutSectionAXClobbering() async throws {
        let client = FakeClient()
        let model = makeModel(client: client)
        let (window, host) = mount(model)
        defer {
            model.cancelPairing()
            window.isHidden = true
            window.rootViewController = nil
            window.windowScene = nil
        }

        let limit = foldLimit(for: window)
        try #require(await waitForLayout(window, host) {
            self.findCollectionView(in: host.view!)?.numberOfSections == 3
        })
        let cv = try #require(findCollectionView(in: host.view!))

        // First: `.pairing(offline: nil)` has 2 rows (progress + Cancel) at section 1,
        // proving section 1 is the pairing status section (not 3-row "On your computer").
        model.pair(link: layoutV2Link)
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        try #require(await waitUntil { model.pairingState == .pairing(name: "Ada's Mac", offline: nil) })
        try #require(await waitForLayout(window, host) {
            cv.numberOfSections == 4 && cv.numberOfItems(inSection: 1) == 2
        })
        let initialFrames = try itemFrames(in: cv, section: 1, window: window)
        try #require(initialFrames.count == 2)
        for (index, frame) in initialFrames.enumerated() {
            expectAboveFold(frame, limit: limit, "initial progress row \(index)")
        }
        #expect(
            Self.sectionAccessibilityModifiers(in: PairingView(model: model).statusSection).isEmpty,
            "pairing progress Section must not clobber child identifiers")

        // Next: `.pairing(offline: "No route")` adds the offline note (3 rows at section 1).
        dial.fail(.unreachable("No route"))
        try #require(await waitUntil {
            if case .pairing(_, let offline) = model.pairingState { return offline != nil }
            return false
        })
        try #require(await waitForLayout(window, host) {
            cv.numberOfSections == 4 && cv.numberOfItems(inSection: 1) == 3
        })
        let offlineFrames = try itemFrames(in: cv, section: 1, window: window)
        try #require(offlineFrames.count == 3)
        for (index, frame) in offlineFrames.enumerated() {
            expectAboveFold(frame, limit: limit, "offline progress row \(index)")
        }
        #expect(
            Self.sectionAccessibilityModifiers(in: PairingView(model: model).statusSection).isEmpty,
            "offline pairing progress Section must not clobber pairing-offline")

        // Finally: `.failed` renders 1 row (`pairing-error`) at section 1 strictly above the fold.
        model.cancelPairing()
        model.pair(link: "not-a-river-pilot-link")
        try #require(await waitUntil {
            if case .failed = model.pairingState { return true }
            return false
        })
        try #require(await waitForLayout(window, host) {
            cv.numberOfSections == 4 && cv.numberOfItems(inSection: 1) == 1
        })
        let errorFrames = try itemFrames(in: cv, section: 1, window: window)
        let errorFrame = try #require(errorFrames.first)
        expectAboveFold(errorFrame, limit: limit, "pairing error row")
    }

    @Test func replacingModeRendersApprovalAndFailureAtTopSectionAboveTheFold() async throws {
        let client = FakeClient()
        let model = makeModel(client: client)
        let (window, host) = mount(model, replacing: true)
        defer {
            model.cancelPairing()
            window.isHidden = true
            window.rootViewController = nil
            window.windowScene = nil
        }

        let limit = foldLimit(for: window)
        // With replacing=true, header section is omitted: idle has 2 sections.
        try #require(await waitForLayout(window, host) {
            self.findCollectionView(in: host.view!)?.numberOfSections == 2
        })
        let cv = try #require(findCollectionView(in: host.view!))

        model.pair(link: layoutV2Link)
        var dials = client.dials.makeAsyncIterator()
        let dial = try #require(await dials.next())
        dial.give(.awaitingApproval(digits: "519204"))
        try #require(await waitUntil { model.pairingState == .awaitingApproval(name: "Ada's Mac", digits: "519204") })

        try #require(await waitForLayout(window, host) {
            cv.numberOfSections == 3 && cv.numberOfItems(inSection: 0) == 4
        })
        let frames = try itemFrames(in: cv, section: 0, window: window)
        try #require(frames.count == 4)
        for (index, frame) in frames.enumerated() {
            expectAboveFold(frame, limit: limit, "replacing approval row \(index)")
        }

        model.cancelPairing()
        model.pair(link: "not-a-river-pilot-link")
        try #require(await waitUntil {
            if case .failed = model.pairingState { return true }
            return false
        })
        try #require(await waitForLayout(window, host) {
            cv.numberOfSections == 3 && cv.numberOfItems(inSection: 0) == 1
        })
        let errorFrame = try #require(try itemFrames(in: cv, section: 0, window: window).first)
        expectAboveFold(errorFrame, limit: limit, "replacing error row")
    }
}
