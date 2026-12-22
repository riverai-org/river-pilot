import RiverPilotKit
import SwiftUI
import UIKit
import UIKit.UIGestureRecognizerSubclass

/// The rules of the wide layout, with no view in them: which mode a window
/// width gets, how wide the list may be, where the divider snaps, and what
/// opens beside the list when the window grows wide.
nonisolated enum SplitLogic {
    enum Mode: Equatable, Sendable { case single, twoPane }

    /// A window this wide shows the list and a thread side by side. The size
    /// class is not asked: an unfolded phone held tall is regular and narrow.
    static let threshold: CGFloat = 800
    static let defaultListWidth: CGFloat = 340
    static let minListWidth: CGFloat = 300
    static let maxListWidth: CGFloat = 485
    /// What the pane beside the list always keeps.
    static let minDetailWidth: CGFloat = 320
    static let snapTolerance: CGFloat = 8
    static let listWidthKey = "split.listWidth"
    static let lastThreadKey = "split.lastThread"

    static func mode(width: CGFloat) -> Mode { width >= threshold ? .twoPane : .single }

    /// The widest the list may be in a window `total` wide.
    static func maxList(total: CGFloat) -> CGFloat {
        min(maxListWidth, max(minListWidth, total - minDetailWidth))
    }

    static func clamp(_ width: CGFloat, total: CGFloat) -> CGFloat {
        min(max(width, minListWidth), maxList(total: total))
    }

    /// Where the divider snaps: the default width, and the list width that
    /// puts the divider on the fold's seam, when the device reports one the
    /// list can reach.
    static func detents(total: CGFloat, seam: CGFloat?) -> [CGFloat] {
        let standard = clamp(defaultListWidth, total: total)
        guard let seam, seam >= minListWidth, seam <= maxList(total: total), abs(seam - standard) >= 1 else {
            return [standard]
        }
        return [standard, seam]
    }

    /// The list width for a drag that asks for `proposed`, and the detent it snapped to, if any.
    static func resolve(_ proposed: CGFloat, total: CGFloat, seam: CGFloat?) -> (width: CGFloat, detent: CGFloat?) {
        let near = detents(total: total, seam: seam)
            .filter { abs(proposed - $0) <= snapTolerance }
            .min { abs(proposed - $0) < abs(proposed - $1) }
        if let near { return (near, near) }
        return (clamp(proposed, total: total), nil)
    }

    /// What opens beside the list as the window grows wide with nothing
    /// open: the thread the user last had open, else the Chief of Staff.
    static func unfoldTarget(lastActive: ThreadKey?, chief: ThreadKey?, exists: (ThreadKey) -> Bool) -> ThreadKey? {
        if let lastActive, exists(lastActive) { return lastActive }
        if let chief, exists(chief) { return chief }
        return nil
    }

    /// A row of the list pushed a page while another was open beside it: the
    /// new page takes the other's place. A push from the open page stacks, as
    /// in one column.
    @MainActor static func replacing(old: [Route], new: [Route], fromList: Bool) -> [Route]? {
        guard fromList, old.count >= 1, new.count == old.count + 1, Array(new.dropLast()) == old, let last = new.last else {
            return nil
        }
        return [last]
    }

    static func encode(_ key: ThreadKey) -> String { "\(key.host)\n\(key.thread)" }

    static func decode(_ text: String?) -> ThreadKey? {
        guard let parts = text?.split(separator: "\n", maxSplits: 1).map(String.init), parts.count == 2 else { return nil }
        return ThreadKey(host: parts[0], thread: parts[1])
    }
}

/// What the device says of its fold, and the list's width beside it. The
/// shell reads the seam and the mode; only the split's own view reads the
/// width, so a drag of the divider builds nothing else again.
@MainActor
@Observable
final class FoldState {
    /// The fold's seam in the window, when the device reports one.
    var seam: CGRect?
    /// How far the front camera or a corner reaches below the safe area's top.
    var extraTop: CGFloat = 0
    /// How far a top bar at the leading edge moves down to clear a rounded display corner.
    var cornerTop: CGFloat = 0
    /// Combined top clearance for root bars past rounded corners and active camera occlusions.
    var topClearance: CGFloat { max(cornerTop, extraTop) }
    /// The hinge, as `UIHingeInteraction` last said: its angle in radians and whether it is open.
    var hingeAngle: CGFloat?
    var hingeOpen: Bool?
    /// The list's width in two panes.
    var listWidth: CGFloat = SplitLogic.defaultListWidth
    /// Where the last touch began, across the window.
    @ObservationIgnored var lastTouchX: CGFloat = .infinity

    func loadWidth(_ defaults: UserDefaults) {
        let saved = defaults.double(forKey: SplitLogic.listWidthKey)
        if saved > 0 { listWidth = min(max(saved, SplitLogic.minListWidth), SplitLogic.maxListWidth) }
    }
}

/// Reads the fold from UIKit: the seam and the camera's cutout from the
/// view's reserved regions, the hinge from its interaction, and where each
/// touch begins. It lies behind the shell, as large as the window.
struct FoldReader: UIViewRepresentable {
    let fold: FoldState

    func makeUIView(context: Context) -> FoldReaderView { FoldReaderView(fold: fold) }
    func updateUIView(_ view: FoldReaderView, context: Context) {}
}

final class FoldReaderView: UIView {
    private let fold: FoldState
    private let touches = TouchOrigin()

    init(fold: FoldState) {
        self.fold = fold
        super.init(frame: .zero)
        isUserInteractionEnabled = false
        isAccessibilityElement = false
        touches.fold = fold
        #if compiler(>=6.4)
            if #available(iOS 27.1, *) {
                addInteraction(UIHingeInteraction { [weak self] _, update in
                    guard let self else { return }
                    self.fold.hingeAngle = update.hinge?.angle
                    self.fold.hingeOpen = update.hinge.map { $0.status == .fullyOpen || $0.status == .partiallyOpen }
                    self.setNeedsLayout()
                })
            }
        #endif
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("init(coder:) is not used") }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        touches.view?.removeGestureRecognizer(touches)
        window?.addGestureRecognizer(touches)
    }

    /// The room a top bar needs above it to clear a rounded display corner.
    private static let cornerClearance: CGFloat = 28

    /// UIKit lays the view out again when its reserved regions change.
    override func layoutSubviews() {
        super.layoutSubviews()
        // Read the window's true safe area: SwiftUI's `.ignoresSafeArea()` on `FoldReader`
        // zeroes `self.safeAreaInsets`, which previously made Closed mode double-count the
        // status bar / camera cutout on top of `.safeAreaInset(edge: .top)`.
        let windowSafe = window?.safeAreaInsets ?? safeAreaInsets
        let top = windowSafe.top
        let left = windowSafe.left
        let isWideOrOpen = fold.hingeOpen == true || bounds.width >= SplitLogic.threshold

        var seam: CGRect?
        var extraTop: CGFloat = 0
        #if compiler(>=6.4)
            if #available(iOS 27.1, *) {
                if let region = reservedRegions(kind: .division).first(where: \.isActive), region.frame.midX > 0 {
                    seam = convert(region.frame, to: nil)
                }
                if isWideOrOpen {
                    for region in reservedRegions(kind: .occlusion) where region.isActive {
                        let frame = convert(region.frame, to: nil)
                        // Only in unfolded/wide mode can an inner-display cutout extend past a thin top safe area;
                        // Closed mode's system window `safeAreaInsets.top` already clears the status bar & island.
                        if frame.width > 0.5, frame.height > 0.5, frame.minY < top + 52, frame.maxY > top + 1 {
                            extraTop = max(extraTop, ceil(frame.maxY + 4 - top))
                        }
                    }
                }
            }
        #endif
        if seam == nil, fold.hingeOpen != nil, bounds.width >= SplitLogic.threshold {
            seam = convert(CGRect(x: bounds.midX - 0.5, y: 0, width: 1, height: bounds.height), to: nil)
        }
        // Only when unfolded/wide with thin top & leading safe areas does the top bar sit in
        // the display's rounded corner; Closed mode's system top safe area already clears it.
        var cornerTop: CGFloat = 0
        if isWideOrOpen, top < Self.cornerClearance, left < Self.cornerClearance {
            cornerTop = Self.cornerClearance - top
        }
        if fold.cornerTop != cornerTop { fold.cornerTop = cornerTop }
        if fold.seam != seam { fold.seam = seam }
        if fold.extraTop != extraTop { fold.extraTop = extraTop }
    }
}

/// Notes where a touch begins and takes none: it fails at once, so every
/// other gesture runs as if it were not there.
private final class TouchOrigin: UIGestureRecognizer {
    weak var fold: FoldState?

    init() {
        super.init(target: nil, action: nil)
        cancelsTouchesInView = false
        delaysTouchesBegan = false
        delaysTouchesEnded = false
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        if let touch = touches.first { fold?.lastTouchX = touch.location(in: nil).x }
        state = .failed
    }
}

extension EnvironmentValues {
    /// True on the page that fills the pane beside the list: it has nowhere to go back to, so it shows no back button.
    @Entry var inSplitDetail = false
    /// How far a root page's top bar moves down to clear a rounded display corner or the camera.
    @Entry var topBarClearance: CGFloat = 0
}
