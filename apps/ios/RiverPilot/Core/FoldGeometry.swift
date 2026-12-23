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
    /// Room a root page's top bar keeps above it to clear a wide rounded display corner.
    static let cornerClearance: CGFloat = 28
    /// Height of a root page's custom top bar (`RootChrome`).
    static let rootBarHeight: CGFloat = 52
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

    /// Top padding a root page's bar adds so its leading controls stay clear of a
    /// wide screen's rounded top-leading corner when both top and leading safe areas
    /// are thin (e.g. unfolded iPhone Duo landscape, or iPad). Narrow and closed
    /// windows rely on their system safe area alone.
    static func topBarCornerClearance(windowSize: CGSize, safeArea: UIEdgeInsets) -> CGFloat {
        guard mode(width: windowSize.width) == .twoPane,
              safeArea.top < cornerClearance,
              safeArea.left < cornerClearance
        else { return 0 }
        return cornerClearance - safeArea.top
    }

    /// Extra top padding needed so a root page's top bar clears any active occlusion
    /// (such as a front camera cutout) that overlaps the bar inside the horizontal
    /// safe area. Side-edge occlusions already cleared by `safeArea.left` or
    /// `safeArea.right` (such as iPhone Duo's right-edge status area) and cutouts
    /// past the sidebar pane in two-pane mode are ignored.
    static func topBarOcclusionClearance(
        windowSize: CGSize,
        safeArea: UIEdgeInsets,
        occlusions: [CGRect],
        twoPane: Bool,
        listWidth: CGFloat
    ) -> CGFloat {
        let safeMinX = safeArea.left
        let safeMaxX = windowSize.width - safeArea.right
        guard safeMaxX > safeMinX else { return 0 }
        let barMaxX = twoPane
            ? min(safeMaxX, safeMinX + clamp(listWidth, total: windowSize.width - safeArea.left))
            : safeMaxX
        let top = safeArea.top
        var extra: CGFloat = 0
        for frame in occlusions {
            guard frame.width > 0.5, frame.height > 0.5 else { continue }
            guard frame.maxX > safeMinX + 1, frame.minX < barMaxX - 1 else { continue }
            if frame.minY < top + rootBarHeight, frame.maxY > top + 1 {
                extra = max(extra, ceil(frame.maxY + 4 - top))
            }
        }
        return extra
    }

    /// Whether a keyboard end frame (in the window's coordinate space) actually
    /// covers the bottom of the window where the floating tab dock sits.
    /// Rejects zero-height, offscreen, and mid-screen floating keyboard frames —
    /// including the phantom zero-height `keyboardWillShow` notifications iOS 27
    /// posts on iPhone Duo during rotation and fold transitions.
    static func keyboardCoversBottom(frame: CGRect, in windowBounds: CGRect) -> Bool {
        guard !frame.isNull, !frame.isEmpty, frame.width > 1, frame.height > 1,
              !windowBounds.isEmpty else { return false }
        let overlap = frame.intersection(windowBounds)
        guard !overlap.isNull, !overlap.isEmpty, overlap.height >= 24 else { return false }
        return overlap.maxY >= windowBounds.maxY - 4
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
    /// Whether an on-screen keyboard currently covers the bottom of the window where the tab dock sits.
    var keyboardCoversBottom = false
    /// The hinge, as `UIHingeInteraction` last said: its angle in radians and whether it is open.
    var hingeAngle: CGFloat?
    var hingeOpen: Bool?
    /// The list's width in two panes.
    var listWidth: CGFloat = SplitLogic.defaultListWidth {
        didSet {
            if listWidth != oldValue { onListWidthChange?() }
        }
    }
    /// Notifies `FoldReaderView` when `listWidth` changes without subscribing `RootView`.
    @ObservationIgnored var onListWidthChange: (() -> Void)?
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
    let fold: FoldState
    private let touches = TouchOrigin()
    /// Most recent non-empty keyboard end frame in screen coordinates, kept so a
    /// notification that lands a frame before window bounds settle re-evaluates on layout.
    private var lastKeyboardScreenFrame: CGRect?
    /// Tracks whether a keyboard show cycle is active so trailing frame-change
    /// notifications after a hide cannot repopulate `lastKeyboardScreenFrame`.
    private var isKeyboardShowing = false

    init(fold: FoldState) {
        self.fold = fold
        super.init(frame: .zero)
        isUserInteractionEnabled = false
        isAccessibilityElement = false
        touches.fold = fold
        fold.onListWidthChange = { [weak self] in self?.setNeedsLayout() }
        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(keyboardFrameChanged(_:)), name: UIResponder.keyboardWillShowNotification, object: nil)
        center.addObserver(self, selector: #selector(keyboardFrameChanged(_:)), name: UIResponder.keyboardWillChangeFrameNotification, object: nil)
        center.addObserver(self, selector: #selector(keyboardFrameChanged(_:)), name: UIResponder.keyboardDidChangeFrameNotification, object: nil)
        center.addObserver(self, selector: #selector(keyboardHidden(_:)), name: UIResponder.keyboardWillHideNotification, object: nil)
        center.addObserver(self, selector: #selector(keyboardHidden(_:)), name: UIResponder.keyboardDidHideNotification, object: nil)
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
        if window == nil {
            isKeyboardShowing = false
            lastKeyboardScreenFrame = nil
            if fold.keyboardCoversBottom { fold.keyboardCoversBottom = false }
        } else {
            updateKeyboardCoverage()
        }
    }

    @objc private func keyboardFrameChanged(_ note: Notification) {
        if let noteScreen = note.object as? UIScreen, let windowScreen = window?.windowScene?.screen, noteScreen !== windowScreen {
            return
        }
        guard let endFrame = (note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? NSValue)?.cgRectValue else {
            return
        }
        guard !endFrame.isNull, !endFrame.isEmpty, endFrame.width > 1, endFrame.height > 1 else {
            isKeyboardShowing = false
            lastKeyboardScreenFrame = nil
            if fold.keyboardCoversBottom { fold.keyboardCoversBottom = false }
            return
        }
        if note.name == UIResponder.keyboardWillShowNotification {
            isKeyboardShowing = true
        } else if !isKeyboardShowing {
            return
        }
        lastKeyboardScreenFrame = endFrame
        updateKeyboardCoverage()
        if let window, !window.bounds.isEmpty, !fold.keyboardCoversBottom {
            let local = localKeyboardFrame(endFrame, in: window)
            if local.minY >= window.bounds.maxY - 1 {
                lastKeyboardScreenFrame = nil
            }
        }
    }

    @objc private func keyboardHidden(_ note: Notification) {
        if let noteScreen = note.object as? UIScreen, let windowScreen = window?.windowScene?.screen, noteScreen !== windowScreen {
            return
        }
        isKeyboardShowing = false
        lastKeyboardScreenFrame = nil
        if fold.keyboardCoversBottom { fold.keyboardCoversBottom = false }
    }

    private func localKeyboardFrame(_ screenFrame: CGRect, in window: UIWindow) -> CGRect {
        if let screen = window.windowScene?.screen {
            return window.coordinateSpace.convert(screenFrame, from: screen.coordinateSpace)
        }
        return window.convert(screenFrame, from: nil)
    }

    private func updateKeyboardCoverage() {
        guard let window, let screenFrame = lastKeyboardScreenFrame else {
            if fold.keyboardCoversBottom { fold.keyboardCoversBottom = false }
            return
        }
        let localFrame = localKeyboardFrame(screenFrame, in: window)
        let twoPane = SplitLogic.mode(width: window.bounds.width) == .twoPane
        let dockWidth = twoPane
            ? min(window.bounds.width, window.safeAreaInsets.left + SplitLogic.clamp(fold.listWidth, total: window.bounds.width - window.safeAreaInsets.left))
            : window.bounds.width
        let dockBounds = CGRect(x: window.bounds.minX, y: window.bounds.minY, width: dockWidth, height: window.bounds.height)
        let covered = SplitLogic.keyboardCoversBottom(frame: localFrame, in: dockBounds)
        if fold.keyboardCoversBottom != covered { fold.keyboardCoversBottom = covered }
    }

    /// UIKit lays the view out again when its reserved regions change.
    override func layoutSubviews() {
        super.layoutSubviews()
        // Read the window's true safe area: SwiftUI's `.ignoresSafeArea()` on `FoldReader`
        // zeroes `self.safeAreaInsets`, which previously made Closed mode double-count the
        // status bar / camera cutout on top of `.safeAreaInset(edge: .top)`.
        let windowSafe = window?.safeAreaInsets ?? safeAreaInsets
        let windowSize = window?.bounds.size ?? bounds.size
        let twoPane = SplitLogic.mode(width: windowSize.width) == .twoPane

        var seam: CGRect?
        var occlusions: [CGRect] = []
        #if compiler(>=6.4)
            if #available(iOS 27.1, *) {
                if let region = reservedRegions(kind: .division).first(where: \.isActive), region.frame.midX > 0 {
                    seam = convert(region.frame, to: nil)
                }
                for region in reservedRegions(kind: .occlusion) where region.isActive {
                    occlusions.append(convert(region.frame, to: nil))
                }
            }
        #endif
        if seam == nil, fold.hingeOpen != nil, twoPane {
            seam = convert(CGRect(x: bounds.midX - 0.5, y: 0, width: 1, height: bounds.height), to: nil)
        }
        let extraTop = SplitLogic.topBarOcclusionClearance(
            windowSize: windowSize,
            safeArea: windowSafe,
            occlusions: occlusions,
            twoPane: twoPane,
            listWidth: fold.listWidth)
        let cornerTop = SplitLogic.topBarCornerClearance(windowSize: windowSize, safeArea: windowSafe)
        if fold.cornerTop != cornerTop { fold.cornerTop = cornerTop }
        if fold.seam != seam { fold.seam = seam }
        if fold.extraTop != extraTop { fold.extraTop = extraTop }
        updateKeyboardCoverage()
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
