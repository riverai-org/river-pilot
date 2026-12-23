import RiverPilotKit
import SwiftUI

/// One item of a run of work, as a standalone card (used in preview/render tests).
struct WorkItemRow: View {
    let item: Item
    let hostId: String
    let store: ThreadStore
    let fromTitle: String?
    var cwd: String?
    let onOpenThread: (String) -> Void

    var body: some View {
        Group {
            if item.kind == .tool, let tool = item.tool {
                switch ToolKind(tool.name) {
                case .edit: DiffStep(item: item, thread: nil)
                case .command where tool.name != "code_execution": ShellCard(item: item, cwd: cwd, store: store, hostId: hostId, thread: nil)
                default: ToolRow(summary: ToolSummary(tool, state: item.state))
                }
            } else if item.from != nil, item.kind != .assistant {
                PeerMessageCard(item: item, fromTitle: fromTitle, onOpenThread: onOpenThread)
            } else {
                VStack(alignment: .leading, spacing: 6) {
                    Text(item.kind.rawValue.capitalized)
                        .font(Theme.Typeface.label)
                        .textCase(.uppercase)
                        .tracking(1.2)
                        .foregroundStyle(Theme.Palette.muted)
                    MessageView(item: item, hostId: hostId, store: store, fromTitle: fromTitle, onOpenThread: onOpenThread)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityIdentifier("work-detail-\(item.id)")
    }
}

// MARK: - Work opened in place

/// Which runs of work, and which steps inside them, are open in each thread.
/// Kept while the app runs: a thread left and opened again shows its work as
/// it was left.
struct ExpandedRevealRequest: Equatable {
    let epoch: Int
    let key: ThreadKey
    let id: String
    let globalFrame: CGRect
}

@MainActor
@Observable
final class WorkExpansion {
    static let shared = WorkExpansion()

    /// The runs opened, and the steps whose own state was changed from how they start.
    private var changed: [ThreadKey: Set<String>] = [:]
    /// Incremented whenever the user toggles a work block or step so `ThreadView` keeps its header
    /// stationary on screen instead of auto-scrolling to the bottom.
    private(set) var userToggleEpoch = 0
    private var awaitingRevealKey: ThreadKey?
    private var awaitingRevealID: String?
    private(set) var revealRequest: ExpandedRevealRequest?

    func isOpen(_ key: ThreadKey, _ id: String, default open: Bool = false) -> Bool {
        (changed[key]?.contains(id) ?? false) != open
    }

    func isAwaitingReveal(_ key: ThreadKey, _ id: String) -> Bool {
        awaitingRevealKey == key && awaitingRevealID == id
    }

    func toggle(_ key: ThreadKey, _ id: String, default startsOpen: Bool = false) {
        if changed[key]?.remove(id) == nil { changed[key, default: []].insert(id) }
        userToggleEpoch += 1
        if isOpen(key, id, default: startsOpen) {
            awaitingRevealKey = key
            awaitingRevealID = id
        } else if awaitingRevealKey == key, awaitingRevealID == id {
            awaitingRevealKey = nil
            awaitingRevealID = nil
        }
    }

    func reportExpandedFrame(key: ThreadKey, id: String, globalFrame: CGRect) {
        guard awaitingRevealKey == key, awaitingRevealID == id,
              globalFrame.height > 56
        else { return }
        awaitingRevealKey = nil
        awaitingRevealID = nil
        revealRequest = ExpandedRevealRequest(
            epoch: userToggleEpoch, key: key, id: id, globalFrame: globalFrame)
    }
}

/// A run of work in the conversation: one line, which a tap opens in place
/// into its steps and a second tap closes. Closed, it costs one line and compares
/// in O(1) via precomputed `summary` + `itemsRevision` without copying `[Item]` arrays.
struct WorkEntryRow: View, Equatable {
    let model: AppModel
    let key: ThreadKey
    let id: String
    let summary: WorkSummary
    let artifacts: [WorkArtifact]
    let itemsRevision: Int
    let itemCount: Int
    let loadItems: () -> [Item]
    let live: Bool
    /// The run's items are still summaries: there is nothing to open yet.
    let disabled: Bool
    var isOpen = false
    let cwd: String?

    nonisolated static func == (lhs: WorkEntryRow, rhs: WorkEntryRow) -> Bool {
        guard lhs.key == rhs.key, lhs.id == rhs.id, lhs.live == rhs.live,
              lhs.disabled == rhs.disabled, lhs.isOpen == rhs.isOpen, lhs.cwd == rhs.cwd,
              lhs.itemCount == rhs.itemCount
        else { return false }
        if lhs.itemsRevision == rhs.itemsRevision { return true }
        // While collapsed, stdout/reasoning deltas do not change the single-line WorkLine
        // unless the summary counts/verb/object or artifacts changed.
        if !lhs.isOpen {
            let a = lhs.summary
            let b = rhs.summary
            return lhs.artifacts == rhs.artifacts
                && a.started == b.started
                && a.filesRead == b.filesRead
                && a.filesEdited == b.filesEdited
                && a.commands == b.commands
                && a.searches == b.searches
                && a.otherTools == b.otherTools
                && a.running == b.running
                && a.current?.verb == b.current?.verb
                && a.current?.object == b.current?.object
        }
        return false
    }

    var body: some View {
        let open = !disabled && WorkExpansion.shared.isOpen(key, "work-\(id)")
        let shape = Theme.shape(Theme.Radius.control)
        VStack(alignment: .leading, spacing: 8) {
            VStack(alignment: .leading, spacing: 0) {
                Button {
                    Haptics.fold(collapsing: open)
                    toggle()
                } label: {
                    WorkLine(summary: summary, live: live, expanded: open, standalone: false)
                }
                .buttonStyle(.plain)
                .disabled(disabled)
                .accessibilityIdentifier("work-\(id)")
                .accessibilityValue(open ? "Expanded" : "Collapsed")
                .accessibilityHint(open ? "Close the work" : "Show the work here")
                if open {
                    let resolvedItems = loadItems()
                    Rectangle()
                        .fill(Theme.Palette.border.opacity(0.45))
                        .frame(height: 0.5)
                        .padding(.horizontal, 12)
                    InlineWorkBlock(model: model, key: key, items: resolvedItems, cwd: cwd)
                        .padding(.horizontal, 12)
                        .padding(.top, 8)
                        .padding(.bottom, 10)
                        .transition(.opacity)
                }
            }
            .background(Theme.Palette.panel, in: shape)
            .overlay(shape.stroke(Theme.Palette.border.opacity(0.65), lineWidth: 0.5))
            .clipShape(shape)
            .overlay(alignment: .top) {
                if open { StickyCollapse(events: itemCount, action: toggle) }
            }
            .background {
                if open, WorkExpansion.shared.isAwaitingReveal(key, "work-\(id)") {
                    Color.clear
                        .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { rect in
                            WorkExpansion.shared.reportExpandedFrame(key: key, id: "work-\(id)", globalFrame: rect)
                        }
                }
            }
            ForEach(artifacts) { artifact in
                ArtifactCard(artifact: artifact, model: model, key: key)
            }
        }
    }

    private func toggle() {
        withAnimation(.snappy(duration: 0.24, extraBounce: 0)) { WorkExpansion.shared.toggle(key, "work-\(id)") }
    }
}

/// Zero-SwiftUI-state sticky `"Collapse work"` pill driven directly by UIKit `UIScrollView.contentOffset` KVO
/// and `CGAffineTransform` (`0` `@MainActor` SwiftUI body re-evaluations or `UIGlassEffect` passes while scrolling).
private struct StickyCollapse: UIViewRepresentable {
    let events: Int
    let action: () -> Void

    func makeUIView(context: Context) -> StickyPinHostView {
        let view = StickyPinHostView()
        view.configure(events: events, action: action)
        return view
    }

    func updateUIView(_ uiView: StickyPinHostView, context: Context) {
        uiView.configure(events: events, action: action)
    }

    final class StickyPinHostView: UIView {
        private let button = UIButton(type: .system)
        private var actionClosure: (() -> Void)?
        private weak var scrollView: UIScrollView?
        private var offsetObs: NSKeyValueObservation?
        private var currentEvents = -1

        override init(frame: CGRect) {
            super.init(frame: frame)
            backgroundColor = .clear
            button.isHidden = true
            button.accessibilityIdentifier = "collapse-work"
            button.layer.cornerCurve = .continuous
            button.layer.cornerRadius = 18
            button.layer.borderWidth = 0.5
            button.addTarget(self, action: #selector(handleTap), for: .touchUpInside)
            addSubview(button)
            registerForTraitChanges([UITraitUserInterfaceStyle.self, PaletteTrait.self, PureBlackTrait.self]) { (self: Self, _) in
                self.updateAppearance()
            }
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError() }

        @objc private func handleTap() {
            actionClosure?()
        }

        override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
            guard !button.isHidden else { return false }
            let converted = convert(point, to: button)
            return button.bounds.contains(converted)
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            attachScrollViewIfNeeded()
            updateAppearance()
            reposition()
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            attachScrollViewIfNeeded()
            let fit = button.sizeThatFits(CGSize(width: max(120, bounds.width - 24), height: 36))
            let btnWidth = min(max(120, bounds.width - 24), fit.width + 28)
            button.bounds = CGRect(x: 0, y: 0, width: btnWidth, height: 36)
            button.center = CGPoint(x: bounds.midX, y: 18)
            reposition()
        }

        func configure(events: Int, action: @escaping () -> Void) {
            actionClosure = action
            if events != currentEvents {
                currentEvents = events
                let title = "Collapse work (\(events) \(events == 1 ? "event" : "events"))"
                var config = UIButton.Configuration.plain()
                config.title = title
                config.image = UIImage(
                    systemName: "chevron.up",
                    withConfiguration: UIImage.SymbolConfiguration(pointSize: 11, weight: .semibold))
                config.imagePadding = 6
                config.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { incoming in
                    var out = incoming
                    out.font = UIFont.preferredFont(forTextStyle: .footnote).withWeight(.semibold)
                    return out
                }
                button.configuration = config
                updateAppearance()
                setNeedsLayout()
            }
            attachScrollViewIfNeeded()
        }

        private func updateAppearance() {
            let panel = UIColor(Theme.Palette.panel).resolvedColor(with: traitCollection)
            let border = UIColor(Theme.Palette.border).resolvedColor(with: traitCollection)
            let label = UIColor.label.resolvedColor(with: traitCollection)
            button.backgroundColor = panel
            button.layer.borderColor = border.cgColor
            button.tintColor = label
        }

        private func attachScrollViewIfNeeded() {
            var cur: UIView? = superview
            while let v = cur {
                if let sv = v as? UIScrollView, sv.alwaysBounceVertical || sv.contentSize.height > sv.bounds.height {
                    if scrollView !== sv {
                        scrollView = sv
                        offsetObs = sv.observe(\.contentOffset, options: [.new]) { [weak self] _, _ in
                            MainActor.assumeIsolated {
                                self?.reposition()
                            }
                        }
                    }
                    return
                }
                cur = v.superview
            }
        }

        private func reposition() {
            guard let sv = scrollView, let win = window, bounds.height > 1 else {
                if !button.isHidden { button.isHidden = true }
                return
            }
            let viewport = sv.bounds.height
            guard bounds.height > viewport else {
                if !button.isHidden { button.isHidden = true }
                return
            }
            // Compute both the scroll view's unobstructed visible top and this block's frame
            // in the same `window` coordinate space (`0` contentOffset double-subtraction).
            let svFrameInWin = sv.superview?.convert(sv.frame, to: win) ?? sv.convert(sv.bounds, to: win)
            let visibleTopInWin = max(svFrameInWin.minY + sv.adjustedContentInset.top, win.safeAreaInsets.top + 44)
            let rectInWin = convert(bounds, to: win)
            let scrolledAboveTop = visibleTopInWin - rectInWin.minY
            let remainingBelowTop = rectInWin.maxY - visibleTopInWin
            guard scrolledAboveTop > 36, remainingBelowTop > 140 else {
                if !button.isHidden { button.isHidden = true }
                return
            }
            let pin = min(scrolledAboveTop + 8, bounds.height - 52).rounded()
            if button.isHidden { button.isHidden = false }
            button.transform = CGAffineTransform(translationX: 0, y: pin)
        }
    }
}

private extension UIFont {
    func withWeight(_ weight: UIFont.Weight) -> UIFont {
        let desc = fontDescriptor.addingAttributes([
            .traits: [UIFontDescriptor.TraitKey.weight: weight]
        ])
        return UIFont(descriptor: desc, size: pointSize)
    }
}

/// The steps of an open run. Not lazy, as the conversation is not, so it
/// draws only the newest steps of a long run and sends the rest to the sheet.
private struct InlineWorkBlock: View {
    let model: AppModel
    let key: ThreadKey
    let items: [Item]
    let cwd: String?

    /// The most steps drawn in place until expanded inline.
    static let limit = 30
    @State private var showAllInline = false

    var body: some View {
        let steps = WorkStep.steps(items)
        let shown = showAllInline ? steps[...] : steps.suffix(Self.limit)
        let snapshot = model.store.host(key.host)?.snapshot
        VStack(alignment: .leading, spacing: 10) {
            if steps.count > shown.count {
                Button {
                    Haptics.fold(collapsing: false)
                    withAnimation(.snappy(duration: 0.24, extraBounce: 0)) {
                        showAllInline = true
                    }
                } label: {
                    Label("Show all \(steps.count) steps", systemImage: "chevron.up")
                        .font(.footnote.weight(.medium))
                        .foregroundStyle(Theme.Palette.muted)
                        .frame(maxWidth: .infinity, minHeight: 32, alignment: .leading)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("work-show-all")
            }
            ForEach(shown) { step in
                switch step {
                case .reasoning(let item):
                    ReasoningStep(item: item, thread: key, startsOpen: steps.count == 1)
                case .exploration(let id, let items): ExplorationStep(id: id, items: items, thread: key)
                case .edit(let item): DiffStep(item: item, thread: key)
                case .shell(let item): ShellCard(item: item, cwd: cwd, store: model.store, hostId: key.host, thread: key)
                case .tool(let item):
                    if let tool = item.tool {
                        ToolRow(summary: ToolSummary(tool, state: item.state))
                    } else {
                        Text("Tool call").font(.subheadline).foregroundStyle(Theme.Palette.muted)
                    }
                case .message(let item):
                    let fromTitle = item.from.flatMap { snapshot?.title(for: $0) }
                    if item.from != nil, item.kind != .assistant {
                        PeerMessageCard(item: item, fromTitle: fromTitle) { model.open(host: key.host, thread: $0) }
                    } else {
                        MessageView(
                            item: item, hostId: key.host, store: model.store, fromTitle: fromTitle,
                            onOpenThread: { model.open(host: key.host, thread: $0) })
                    }
                }
            }
        }
        // A container of its own, so its name does not replace its buttons' names.
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("work-steps")
    }
}

/// A step's own line: a glyph, what it says, and the chevron that opens it.
private struct StepHeader<Detail: View>: View {
    let symbol: String
    let open: Bool
    let identifier: String
    let action: () -> Void
    @ViewBuilder let detail: Detail

    var body: some View {
        Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: symbol).font(.subheadline).foregroundStyle(Theme.Palette.muted).frame(width: 20)
                detail.lineLimit(1)
                Spacer(minLength: 0)
                Image(systemName: "chevron.down")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(Theme.Palette.subtle)
                    .rotationEffect(.degrees(open ? 180 : 0))
            }
            .font(.subheadline)
            .frame(minHeight: 28)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityValue(open ? "Expanded" : "Collapsed")
        .accessibilityIdentifier(identifier)
    }
}

/// Whether a step is open: remembered for the thread when it is in the conversation, the row's own on the sheet.
private struct StepState: DynamicProperty {
    let thread: ThreadKey?
    let id: String
    let starts: Bool
    @State private var flipped = false

    init(thread: ThreadKey?, id: String, starts: Bool) {
        self.thread = thread
        self.id = id
        self.starts = starts
    }

    var open: Bool {
        if let thread { return WorkExpansion.shared.isOpen(thread, id, default: starts) }
        return flipped != starts
    }

    func toggle() {
        let wasOpen = open
        Haptics.fold(collapsing: wasOpen)
        withAnimation(.snappy(duration: 0.24, extraBounce: 0)) {
            if let thread {
                WorkExpansion.shared.toggle(thread, id, default: starts)
            } else {
                flipped.toggle()
            }
        }
    }
}

/// Standalone work-block wrapper for any `.reasoning` item reached outside a `.work` run,
/// ensuring thinking never renders bare in the chat canvas.
struct StandaloneReasoningBlock: View {
    let item: Item

    var body: some View {
        let shape = Theme.shape(Theme.Radius.control)
        ReasoningStep(item: item, thread: nil, startsOpen: false)
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .background(Theme.Palette.panel, in: shape)
            .overlay(shape.stroke(Theme.Palette.border.opacity(0.65), lineWidth: 0.5))
            .clipShape(shape)
    }
}

/// What the agent thought, folded to a line and opening into a recessed work card.
private struct ReasoningStep: View {
    let item: Item
    private var state: StepState
    @State private var showFull = false

    init(item: Item, thread: ThreadKey?, startsOpen: Bool = false) {
        self.item = item
        state = StepState(thread: thread, id: item.id, starts: startsOpen)
    }

    var body: some View {
        let running = item.state == .running
        let cut = ToolSummary.cut(item.text)
        VStack(alignment: .leading, spacing: 6) {
            StepHeader(symbol: "brain", open: state.open, identifier: "reasoning-\(item.id)", action: state.toggle) {
                Text("\(Text(running ? "Thinking" : "Thought"))\(Text(Self.gist(item.text).map { "  \($0)" } ?? "").foregroundStyle(Theme.Palette.muted))")
            }
            if state.open, !item.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                let shown = (showFull || cut == nil) ? item.text : (cut! + "\n\n…")
                VStack(alignment: .leading, spacing: 8) {
                    MarkdownView(text: shown)
                        .font(.footnote)
                        .foregroundStyle(Theme.Palette.muted)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if cut != nil {
                        Button(showFull ? "Show less" : "Show all") {
                            Haptics.fold(collapsing: showFull)
                            withAnimation(.snappy(duration: 0.22, extraBounce: 0)) {
                                showFull.toggle()
                            }
                        }
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(Theme.Palette.subtle)
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("reasoning-show-all-\(item.id)")
                    }
                }
                .padding(11)
                .frame(maxWidth: .infinity, alignment: .leading)
                .insetOutputCard()
                .transition(.opacity)
            }
        }
        .clipped()
    }

    /// The thought's first words, without Markdown's marks.
    private static func gist(_ text: String) -> String? {
        let line = text.split(separator: "\n").first { !$0.trimmingCharacters(in: .whitespaces).isEmpty } ?? ""
        let plain = line.trimmingCharacters(in: CharacterSet(charactersIn: "*#_ `"))
        return plain.isEmpty ? nil : String(plain.prefix(80))
    }
}

/// Reads and searches in a row, as one line that opens into each.
private struct ExplorationStep: View {
    let items: [Item]
    private let id: String
    private var state: StepState

    init(id: String, items: [Item], thread: ThreadKey?) {
        self.id = id
        self.items = items
        state = StepState(thread: thread, id: "explore-\(id)", starts: false)
    }

    var body: some View {
        let active = items.contains { $0.state == .running || $0.state == .pending }
        VStack(alignment: .leading, spacing: 8) {
            StepHeader(symbol: "magnifyingglass", open: state.open, identifier: "exploration-\(id)", action: state.toggle) {
                Text(WorkStep.explorationLabel(items, active: active))
            }
            if state.open {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(items) { item in
                        if let tool = item.tool { ToolRow(summary: ToolSummary(tool, state: item.state)) }
                    }
                }
                .padding(.leading, 20)
                .transition(.opacity)
            }
        }
        .clipped()
    }
}

// MARK: - Diffs

/// A file-edit call as the diffs it made. The lines are found and coloured
/// off the main actor, once for the call; until then the call's one line shows.
private struct DiffStep: View {
    let item: Item
    let thread: ThreadKey?

    /// The most lines of one diff drawn in place.
    private static let limit = 40
    @State private var made: [PrebuiltDiff]?

    var body: some View {
        let resolved = CodeHighlight.cachedPrebuiltDiffs(item, limit: Self.limit) ?? made
        VStack(alignment: .leading, spacing: 8) {
            if let resolved, !resolved.isEmpty {
                ForEach(resolved, id: \.diff.id) { DiffCard(diff: $0.diff, lines: $0.lines, thread: thread) }
            } else if let tool = item.tool {
                ToolRow(summary: ToolSummary(tool, state: item.state))
            }
        }
        .task(id: item) {
            guard CodeHighlight.cachedPrebuiltDiffs(item, limit: Self.limit) == nil else { return }
            made = await CodeHighlight.prebuiltDiffs(item, limit: Self.limit)
        }
    }
}

/// One file's changes: its name and "+N −N", then the lines taken out and
/// put in on their grounds. Wrap folds long lines; the corner opens every
/// line on the whole screen.
private struct DiffCard: View {
    let diff: FileDiff
    let lines: [CodeLine]
    private var state: StepState
    @State private var wrap = false
    @State private var whole = false

    init(diff: FileDiff, lines: [CodeLine], thread: ThreadKey?) {
        self.diff = diff
        self.lines = lines
        state = StepState(thread: thread, id: "diff-\(diff.id)", starts: true)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 0) {
                Button(action: state.toggle) {
                    HStack(spacing: 8) {
                        Image(systemName: "pencil").font(.footnote).foregroundStyle(Theme.Palette.muted)
                        Text(diff.name).fontWeight(.medium).lineLimit(1).truncationMode(.middle)
                        Text("+\(diff.added)").foregroundStyle(Theme.Palette.success)
                        Text("−\(diff.removed)").foregroundStyle(Theme.Palette.error)
                        Spacer(minLength: 4)
                    }
                    .font(Theme.Typeface.codeSmall.monospacedDigit())
                    .frame(minHeight: 36)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("\(diff.name), \(diff.added) added, \(diff.removed) removed")
                .accessibilityValue(state.open ? "Expanded" : "Collapsed")
                .accessibilityIdentifier("diff-\(diff.id)")
                if state.open {
                    CardGlyphButton(title: wrap ? "Do not wrap lines" : "Wrap lines", symbol: "arrow.turn.down.left", identifier: "diff-wrap", on: wrap) {
                        wrap.toggle()
                    }
                    .accessibilityValue(wrap ? "On" : "Off")
                }
                CardGlyphButton(title: "Open on the whole screen", symbol: "arrow.up.left.and.arrow.down.right", identifier: "diff-whole") {
                    whole = true
                }
            }
            .padding(.leading, 12)
            if state.open, !lines.isEmpty {
                Divider()
                CodeLines(lines: lines, wrap: wrap)
                    .padding(.vertical, 6)
                if diff.lines.count > lines.count || diff.dropped > 0 {
                    Divider()
                    Button {
                        whole = true
                    } label: {
                        Text("Show all \(diff.lines.count + diff.dropped) lines")
                            .font(.footnote.weight(.medium)).foregroundStyle(Theme.Palette.muted)
                            .frame(maxWidth: .infinity, minHeight: 36).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("diff-show-all")
                }
            }
        }
        .insetOutputCard()
        .fullScreenCover(isPresented: $whole) {
            CodeScreen(
                title: diff.name, subtitle: "\(diff.path)  \(diff.counts)", content: .diff(diff),
                note: diff.dropped > 0 ? "\(diff.dropped) more lines are not shown." : nil)
        }
    }
}

// MARK: - Shell

/// A shell command: what it was asked to do, the command, where it ran, how
/// it ended and how long it took, and the end of what it printed. While it
/// runs, Cancel stops the command without stopping the turn.
struct ShellCard: View {
    let item: Item
    let cwd: String?
    let store: ThreadStore
    let hostId: String
    private var state: StepState

    private enum Cancel {
        case idle, asking, refused
    }

    @State private var cancel = Cancel.idle
    @State private var whole = false

    init(item: Item, cwd: String?, store: ThreadStore, hostId: String, thread: ThreadKey?) {
        self.item = item
        self.cwd = cwd
        self.store = store
        self.hostId = hostId
        state = StepState(thread: thread, id: "shell-\(item.id)", starts: item.state == .running || item.state == .pending)
    }

    var body: some View {
        if let run = ShellRun(item: item, cwd: cwd) {
            // A command that was open while it ran stays open once it ends.
            let open = state.open
            VStack(alignment: .leading, spacing: 0) {
                Button(action: state.toggle) {
                    HStack(spacing: 8) {
                        Image(systemName: "terminal").font(.footnote).foregroundStyle(Theme.Palette.muted)
                        Text(run.title).font(.subheadline).lineLimit(1)
                        Spacer(minLength: 4)
                        if run.running {
                            ProgressView().controlSize(.mini)
                        } else {
                            if let duration = run.duration { Text(duration).foregroundStyle(Theme.Palette.muted) }
                            if let status = run.status {
                                Text(status).foregroundStyle(run.failed ? Theme.Palette.error : Theme.Palette.muted)
                            }
                        }
                        Image(systemName: "chevron.down")
                            .font(.caption2.weight(.semibold)).foregroundStyle(Theme.Palette.subtle)
                            .rotationEffect(.degrees(open ? 180 : 0))
                    }
                    .font(Theme.Typeface.codeSmall.monospacedDigit())
                    .padding(.horizontal, 12)
                    .frame(minHeight: 38)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel([run.title, run.running ? "running" : run.status, run.duration].compactMap { $0 }.joined(separator: ", "))
                .accessibilityValue(open ? "Expanded" : "Collapsed")
                .accessibilityIdentifier("shell-\(item.id)")
                if open {
                    Divider()
                    details(run)
                }
            }
            .insetOutputCard()
            .fullScreenCover(isPresented: $whole) {
                CodeScreen(
                    title: run.title, subtitle: run.command, content: .code(item.tool.map(ShellRun.output) ?? "", language: nil, first: 1, marked: nil))
            }
            .onChange(of: run.running) { _, running in
                if !running { cancel = .idle }
            }
        }
    }

    @ViewBuilder
    private func details(_ run: ShellRun) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("\(Text("$ ").foregroundStyle(Theme.Palette.subtle))\(run.command)")
                .font(Theme.Typeface.codeSmall)
                .lineLimit(8)
            if let cwd = run.cwd {
                Label(cwd, systemImage: "folder")
                    .font(Theme.Typeface.codeTiny)
                    .foregroundStyle(Theme.Palette.muted)
                    .lineLimit(1)
                    .truncationMode(.head)
                    .accessibilityLabel("Ran in \(cwd)")
            }
            if !run.tail.isEmpty {
                Text(run.tail)
                    .font(Theme.Typeface.codeTiny)
                    .foregroundStyle(run.failed ? Theme.Palette.error : Theme.Palette.muted)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(8)
                    .background(Theme.Palette.surface, in: Theme.shape(8))
                    .accessibilityIdentifier("shell-output")
            }
            if run.running || run.clipped {
                HStack(spacing: 14) {
                    if run.running {
                        Button {
                            cancel = .asking
                            Task {
                                let taken = await store.act(host: hostId, .cancelTool(threadId: item.threadId, call: run.call))
                                if !taken { cancel = .refused }
                            }
                        } label: {
                            Label(cancel == .asking ? "Cancelling…" : "Cancel", systemImage: "stop.fill")
                                .font(.footnote.weight(.semibold))
                                .padding(.horizontal, 12)
                                .frame(minHeight: 32)
                                .overlay(Capsule().stroke(Theme.Palette.controlBorder, lineWidth: 1))
                                .contentShape(Capsule())
                        }
                        .buttonStyle(.plain)
                        .disabled(cancel == .asking)
                        .accessibilityIdentifier("shell-cancel")
                        if cancel == .refused {
                            Text("The computer did not take it. Try again.").font(.caption).foregroundStyle(Theme.Palette.error)
                        }
                    }
                    if run.clipped {
                        Button("Show all output") { whole = true }
                            .buttonStyle(.plain)
                            .font(.footnote.weight(.medium))
                            .foregroundStyle(Theme.Palette.muted)
                            .frame(minHeight: 32)
                            .accessibilityIdentifier("shell-show-all")
                    }
                }
            }
        }
        .padding(12)
    }
}

// MARK: - Tools

/// A tool call as one line, what it did; a tap smoothly opens its structured fields and result
/// inside one quiet, connected property sheet rather than separate bright boxes.
struct ToolRow: View {
    let summary: ToolSummary
    @State var expanded = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button {
                Haptics.fold(collapsing: expanded)
                withAnimation(.snappy(duration: 0.24, extraBounce: 0)) {
                    expanded.toggle()
                }
            } label: {
                HStack(spacing: 10) {
                    Image(systemName: Self.symbol(ToolKind(summary.tool.name)))
                        .font(.subheadline)
                        .foregroundStyle(Theme.Palette.muted)
                        .frame(width: 20)
                    Text("\(Text(summary.verb)) \(Text(summary.object).font(Theme.Typeface.codeSmall).foregroundStyle(Theme.Palette.muted))")
                        .lineLimit(1)
                    Spacer(minLength: 0)
                    Image(systemName: "chevron.down")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(Theme.Palette.subtle)
                        .rotationEffect(.degrees(expanded ? 180 : 0))
                }
                .font(.subheadline)
                .frame(minHeight: 28)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(expanded ? "Expanded" : "Collapsed")
            .accessibilityLabel(summary.title)
            .accessibilityIdentifier("tool-row")
            if expanded {
                StructuredToolCard(summary: summary)
                    .transition(.opacity)
            }
        }
        .clipped()
    }

    static func symbol(_ kind: ToolKind) -> String {
        switch kind {
        case .command: "terminal"
        case .edit: "pencil"
        case .read: "doc.text"
        case .search: "magnifyingglass"
        case .web: "globe"
        case .delegate: "arrow.triangle.branch"
        case .plan: "list.bullet"
        case .pullRequest: "arrow.triangle.pull"
        case .other: "wrench.and.screwdriver"
        }
    }
}

/// Connected, muted inspector for structured/object-based tool calls (`warp`, `ask_question`,
/// `create_plan`, `record_milestone`, `commit`, MCP calls, etc.):
/// renders scalar properties as aligned key–value rows joined by subtle hairlines, prose fields
/// as clean connected sections, and JSON results as parsed properties rather than separate bright boxes.
struct StructuredToolCard: View {
    let summary: ToolSummary
    @State private var fullScreenSheet: SheetPayload?

    private struct SheetPayload: Identifiable {
        let id = UUID()
        let title: String
        let text: String
        let language: String?
    }

    struct RowEntry: Identifiable, Equatable {
        let id: String
        let label: String
        let value: String
        let monospaced: Bool
        let truncateMiddle: Bool
    }

    struct BlockEntry: Identifiable, Equatable {
        let id: String
        let label: String
        let value: String
        let rawText: String
        let monospaced: Bool
    }

    var body: some View {
        let parsed = Self.inspect(summary.tool)
        if !parsed.argRows.isEmpty || !parsed.argBlocks.isEmpty || !parsed.resultRows.isEmpty || parsed.resultBlock != nil {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(Array(parsed.argRows.enumerated()), id: \.element.id) { idx, row in
                    if idx > 0 { hairline }
                    kvRow(row)
                }
                ForEach(Array(parsed.argBlocks.enumerated()), id: \.element.id) { idx, block in
                    if !parsed.argRows.isEmpty || idx > 0 { hairline }
                    proseSection(block, isOutput: false)
                }
                if !parsed.resultRows.isEmpty || parsed.resultBlock != nil {
                    if !parsed.argRows.isEmpty || !parsed.argBlocks.isEmpty { hairline }
                    if !parsed.resultRows.isEmpty {
                        HStack {
                            Text("Result")
                                .font(.caption2.weight(.semibold))
                                .foregroundStyle(Theme.Palette.subtle)
                            Spacer(minLength: 8)
                            if let raw = summary.output?.trimmingCharacters(in: .whitespacesAndNewlines), !raw.isEmpty {
                                Button("Raw") {
                                    fullScreenSheet = SheetPayload(title: "Result", text: raw, language: "json")
                                }
                                .font(.caption2.weight(.medium))
                                .foregroundStyle(Theme.Palette.subtle)
                                .buttonStyle(.plain)
                                .accessibilityIdentifier("tool-result-raw")
                            }
                        }
                        .padding(.horizontal, 11)
                        .padding(.top, 7)
                        .padding(.bottom, 3)
                        ForEach(Array(parsed.resultRows.enumerated()), id: \.element.id) { idx, row in
                            if idx > 0 { hairline.padding(.leading, 11) }
                            kvRow(row)
                        }
                    }
                    if let resBlock = parsed.resultBlock {
                        if !parsed.resultRows.isEmpty { hairline }
                        proseSection(resBlock, isOutput: true)
                    }
                }
            }
            .insetOutputCard()
            .fullScreenCover(item: $fullScreenSheet) { payload in
                CodeScreen(title: payload.title, content: .code(payload.text, language: payload.language, first: 1, marked: nil))
            }
        }
    }

    private var hairline: some View {
        Rectangle()
            .fill(Theme.Palette.border.opacity(0.38))
            .frame(height: 0.5)
    }

    private func kvRow(_ row: RowEntry) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text(row.label)
                .font(.caption)
                .foregroundStyle(Theme.Palette.subtle)
                .frame(width: 86, alignment: .leading)
                .lineLimit(1)
            Text(row.value)
                .font(row.monospaced ? Theme.Typeface.codeTiny : .caption)
                .foregroundStyle(Theme.Palette.muted)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(.horizontal, 11)
        .padding(.vertical, 6.5)
    }

    static func needsShowAll(value: String, rawText: String, isOutput: Bool) -> Bool {
        if ToolSummary.cut(value) != nil { return true }
        if rawText.count > value.count + 40 { return true }
        let limit = isOutput ? 12 : 8
        var newlines = 0
        for ch in value where ch == "\n" {
            newlines += 1
            if newlines >= limit { return true }
        }
        return false
    }

    private func proseSection(_ block: BlockEntry, isOutput: Bool) -> some View {
        let cut = ToolSummary.cut(block.value)
        let shownText = cut ?? block.value
        let lineLimit = isOutput ? 12 : 8
        let showsFullButton = Self.needsShowAll(value: block.value, rawText: block.rawText, isOutput: isOutput)
        return VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(block.label)
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(Theme.Palette.subtle)
                Spacer(minLength: 8)
                if showsFullButton {
                    Button("Show all") {
                        let lang = (block.rawText.first == "{" || block.rawText.first == "[") ? "json" : nil
                        fullScreenSheet = SheetPayload(title: block.label, text: block.rawText, language: lang)
                    }
                    .font(.caption2.weight(.medium))
                    .foregroundStyle(Theme.Palette.muted)
                    .buttonStyle(.plain)
                    .accessibilityIdentifier(isOutput ? "tool-show-all" : "tool-field-\(block.id)")
                }
            }
            Text(shownText)
                .font(block.monospaced ? Theme.Typeface.codeTiny : .footnote)
                .foregroundStyle(Theme.Palette.muted)
                .lineLimit(showsFullButton ? lineLimit : nil)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(.horizontal, 11)
        .padding(.vertical, 8)
    }

    struct InspectedTool: Equatable {
        var argRows: [RowEntry] = []
        var argBlocks: [BlockEntry] = []
        var resultRows: [RowEntry] = []
        var resultBlock: BlockEntry?
    }

    private static let priorityOrder: [String: Int] = [
        "op": 0, "action": 1, "kind": 2, "title": 3, "name": 4, "relationship": 5,
        "role": 6, "model": 7, "effort": 8, "host": 9, "warp": 10, "thread": 11,
        "id": 12, "cwd": 13, "path": 14, "query": 15, "url": 16, "offset": 17, "limit": 18,
    ]

    private static let proseKeys: Set<String> = [
        "prompt", "text", "message", "overview", "plan", "instructions", "context", "summary", "reminder",
    ]

    private static func humanLabel(_ raw: String) -> String {
        switch raw {
        case "op": return "Action"
        case "cwd": return "Folder"
        case "url": return "URL"
        case "id": return "ID"
        case "threadId": return "Thread"
        case "requestId": return "Request"
        case "contextWindow", "context_window": return "Context"
        case "timeoutMinutes", "timeout_minutes": return "Timeout"
        case "maxResults", "max_results": return "Max results"
        case "replace_all": return "Replace all"
        default:
            var words = ""
            for ch in raw {
                if ch == "_" || ch == "-" {
                    words.append(" ")
                } else if ch.isUppercase, !words.isEmpty, words.last != " " {
                    words.append(" ")
                    words.append(contentsOf: ch.lowercased())
                } else {
                    words.append(ch)
                }
            }
            guard let first = words.first else { return raw }
            return String(first).uppercased() + words.dropFirst()
        }
    }

    private static func isCodeLike(key: String, value: String) -> (mono: Bool, middle: Bool) {
        if key == "cwd" || key == "path" || key == "file" || value.hasPrefix("/") {
            return (true, true)
        }
        if key == "id" || key == "thread" || key == "host" || key == "warp" || key == "delivery" || key == "oid"
            || (value.count == 36 && value.filter({ $0 == "-" }).count == 4)
        {
            return (true, true)
        }
        return (false, false)
    }

    private static func isEmptyJSON(_ value: JSONValue?) -> Bool {
        switch value {
        case nil, .null?: return true
        case .string(let s)?: return s.isEmpty
        case .array(let a)?: return a.isEmpty
        case .object(let o)?: return o.isEmpty
        default: return false
        }
    }

    private static func formatNestedArray(_ items: [JSONValue]) -> String? {
        var lines: [String] = []
        for item in items {
            switch item {
            case .string(let s) where !s.isEmpty:
                lines.append("• \(s)")
            case .object(let obj):
                let nonEmptyKeys = Set(obj.keys.filter { !isEmptyJSON(obj[$0]) })
                if let q = obj["question"]?.stringValue, !q.isEmpty,
                   nonEmptyKeys.isSubset(of: ["question", "options", "multiple", "id"])
                {
                    let rawOpts = obj["options"]?.arrayValue ?? []
                    let opts = rawOpts.compactMap(\.stringValue)
                    guard opts.count == rawOpts.count else { return nil }
                    lines.append(opts.isEmpty ? q : "\(q)\n  Options: \(opts.joined(separator: " · "))")
                } else if let content = obj["content"]?.stringValue, !content.isEmpty,
                          nonEmptyKeys.isSubset(of: ["content", "status", "id"])
                {
                    let status = obj["status"]?.stringValue ?? ""
                    lines.append(status.isEmpty ? "• \(content)" : "• [\(status)] \(content)")
                } else {
                    var parts: [String] = []
                    for k in obj.keys.sorted() {
                        guard !isEmptyJSON(obj[k]) else { continue }
                        // Never silently discard a nested non-scalar field (e.g. `"error": {"code": 1}`):
                        // return `nil` so `inspect` falls back to complete pretty-printed JSON!
                        guard let v = scalarText(obj[k]) else { return nil }
                        parts.append("\(humanLabel(k)): \(v)")
                    }
                    if !parts.isEmpty { lines.append("• " + parts.joined(separator: ", ")) }
                }
            default:
                return nil
            }
        }
        return lines.isEmpty ? nil : lines.joined(separator: "\n")
    }

    private static func scalarText(_ value: JSONValue?) -> String? {
        switch value {
        case nil, .null?: return nil
        case .string(let s)?: return s.isEmpty ? nil : s
        case .bool(let b)?: return b ? "yes" : "no"
        case .number(let n)?:
            return Int(exactly: n).map(String.init) ?? String(n)
        case .array(let arr)?:
            if arr.isEmpty { return nil }
            let strs = arr.compactMap { scalarText($0) }
            if strs.count == arr.count, strs.joined(separator: ", ").count <= 80 {
                return strs.joined(separator: ", ")
            }
            return nil
        case .object?:
            return nil
        }
    }

    static func inspect(_ tool: ToolCall) -> InspectedTool {
        var out = InspectedTool()
        let args = ToolSummary.arguments(tool.arguments)
        let sortedKeys = args.keys.sorted { a, b in
            let pa = proseKeys.contains(a) ? 1000 : (priorityOrder[a] ?? 100)
            let pb = proseKeys.contains(b) ? 1000 : (priorityOrder[b] ?? 100)
            if pa != pb { return pa < pb }
            return a < b
        }

        for key in sortedKeys {
            guard let val = args[key] else { continue }
            let label = humanLabel(key)
            if let scalar = scalarText(val) {
                if !proseKeys.contains(key), !scalar.contains("\n"), scalar.count <= 96 {
                    let style = isCodeLike(key: key, value: scalar)
                    out.argRows.append(RowEntry(
                        id: "arg-\(key)", label: label, value: scalar,
                        monospaced: style.mono, truncateMiddle: style.middle))
                } else {
                    out.argBlocks.append(BlockEntry(
                        id: "arg-\(key)", label: label, value: scalar, rawText: scalar, monospaced: false))
                }
            } else if case .array(let arr) = val, !arr.isEmpty {
                let raw = prettyJSON(val)
                if let readable = formatNestedArray(arr) {
                    out.argBlocks.append(BlockEntry(
                        id: "arg-\(key)", label: label, value: readable, rawText: raw, monospaced: false))
                } else {
                    out.argBlocks.append(BlockEntry(
                        id: "arg-\(key)", label: label, value: raw, rawText: raw, monospaced: true))
                }
            } else if case .object(let obj) = val, !obj.isEmpty {
                let pairs = obj.keys.sorted().compactMap { subKey -> String? in
                    guard let sv = scalarText(obj[subKey]) else { return nil }
                    return "\(humanLabel(subKey)): \(sv)"
                }
                let raw = prettyJSON(val)
                if !pairs.isEmpty, pairs.count == obj.count, pairs.joined(separator: " · ").count <= 96 {
                    out.argRows.append(RowEntry(
                        id: "arg-\(key)", label: label, value: pairs.joined(separator: " · "),
                        monospaced: false, truncateMiddle: false))
                } else {
                    out.argBlocks.append(BlockEntry(
                        id: "arg-\(key)", label: label, value: raw, rawText: raw, monospaced: true))
                }
            }
        }

        // Parse output cleanly: if it is a compact JSON object (e.g. warp spawn/send/finish, commit, milestone),
        // extract non-null scalar rows rather than dumping raw curly-brace JSON with `null` fields.
        if let rawOutput = tool.output?.trimmingCharacters(in: .whitespacesAndNewlines), !rawOutput.isEmpty {
            if rawOutput.first == "{",
               let data = rawOutput.data(using: .utf8),
               let parsed = try? JSONCoding.decoder.decode(JSONValue.self, from: data),
               case .object(let obj) = parsed
            {
                let keys = obj.keys.sorted { a, b in
                    let pa = priorityOrder[a] ?? 100
                    let pb = priorityOrder[b] ?? 100
                    return pa != pb ? pa < pb : a < b
                }
                var rows: [RowEntry] = []
                var hadComplex = false
                for k in keys {
                    guard let v = obj[k] else { continue }
                    switch v {
                    case .null, .string(""), .array([]), .object([:]):
                        continue
                    default:
                        if let s = scalarText(v), !s.contains("\n"), s.count <= 110 {
                            let style = isCodeLike(key: k, value: s)
                            rows.append(RowEntry(
                                id: "res-\(k)", label: humanLabel(k), value: s,
                                monospaced: style.mono, truncateMiddle: style.middle))
                        } else if case .array(let arr) = v, let readable = formatNestedArray(arr), arr.count <= 4 {
                            rows.append(RowEntry(
                                id: "res-\(k)", label: humanLabel(k), value: readable,
                                monospaced: false, truncateMiddle: false))
                        } else {
                            hadComplex = true
                        }
                    }
                }
                if !rows.isEmpty, rows.count <= 10, !hadComplex {
                    out.resultRows = rows
                } else {
                    let pretty = prettyJSON(parsed)
                    out.resultBlock = BlockEntry(id: "output", label: "Result", value: pretty, rawText: pretty, monospaced: true)
                }
            } else {
                out.resultBlock = BlockEntry(id: "output", label: "Output", value: rawOutput, rawText: rawOutput, monospaced: true)
            }
        }
        return out
    }

    private static func prettyJSON(_ value: JSONValue) -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return (try? encoder.encode(value)).map { String(decoding: $0, as: UTF8.self) } ?? ""
    }
}

// MARK: - Messages from other threads

/// A message another thread sent this one: who it is from as a badge, the
/// message folded to its first lines until it is opened, and the way to
/// that thread.
struct PeerMessageCard: View, Equatable {
    let item: Item
    let fromTitle: String?
    let onOpenThread: (String) -> Void
    private let collapsedPreview: String
    @State private var flipped = false

    /// A message this short is shown whole from the start.
    private static let short = 280

    init(item: Item, fromTitle: String?, onOpenThread: @escaping (String) -> Void) {
        self.item = item
        self.fromTitle = fromTitle
        self.onOpenThread = onOpenThread
        self.collapsedPreview = item.text.count <= Self.short
            ? ""
            : item.text.prefix(240).split(whereSeparator: \.isNewline).joined(separator: " ")
    }

    nonisolated static func == (lhs: PeerMessageCard, rhs: PeerMessageCard) -> Bool {
        lhs.item == rhs.item && lhs.fromTitle == rhs.fromTitle
    }

    var body: some View {
        let open = (item.text.count <= Self.short) != flipped
        VStack(alignment: .leading, spacing: 8) {
            Button {
                withAnimation(.snappy(duration: 0.2)) { flipped.toggle() }
            } label: {
                HStack(spacing: 8) {
                    Label(fromTitle ?? "Another thread", systemImage: "arrow.triangle.branch")
                        .font(.caption.weight(.semibold))
                        .lineLimit(1)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 4)
                        .background(Theme.Palette.surface, in: Capsule())
                    Spacer(minLength: 0)
                    Image(systemName: "chevron.down")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(Theme.Palette.subtle)
                        .rotationEffect(.degrees(open ? 180 : 0))
                }
                .frame(minHeight: 30)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Message from \(fromTitle ?? "another thread")")
            .accessibilityValue(open ? "Expanded" : "Collapsed")
            .accessibilityIdentifier("peer-\(item.id)")
            if open {
                MarkdownView(text: item.text)
                MessageAttachmentsView(attachments: item.attachments ?? [], text: item.text, received: true)
            } else {
                Text(collapsedPreview)
                    .lineLimit(2)
                    .foregroundStyle(Theme.Palette.muted)
            }
            if let from = item.from, fromTitle != nil {
                Button {
                    onOpenThread(from)
                } label: {
                    Label("Open thread", systemImage: "arrow.up.forward")
                        .font(.footnote.weight(.semibold))
                        .frame(minHeight: 30)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("peer-open-\(item.id)")
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(Theme.Palette.panel, in: Theme.shape(Theme.Radius.bubble))
        .overlay(Theme.shape(Theme.Radius.bubble).stroke(Theme.Palette.border, lineWidth: 0.5))
    }
}

// MARK: - What a turn left

/// A plan or brief a run of work wrote: its kind, title and first words. A tap opens it.
struct ArtifactCard: View {
    let artifact: WorkArtifact
    let model: AppModel
    let key: ThreadKey

    var body: some View {
        let found = document
        Button {
            guard let found else {
                model.push(.docs(key.host))
                return
            }
            model.push(artifact.kind == .plan ? .plan(hostId: found.host, id: found.id) : .brief(hostId: found.host, id: found.id))
        } label: {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: artifact.kind == .plan ? "list.bullet.clipboard" : "doc.text")
                    .font(.body)
                    .foregroundStyle(Theme.Palette.muted)
                    .frame(width: 24)
                VStack(alignment: .leading, spacing: 3) {
                    Text(artifact.kind == .plan ? "Plan" : "Brief")
                        .font(Theme.Typeface.label).textCase(.uppercase).tracking(1.2).foregroundStyle(Theme.Palette.muted)
                    Text(found?.title ?? (artifact.title.isEmpty ? (artifact.kind == .plan ? "Plan" : "Brief") : artifact.title))
                        .font(.subheadline.weight(.semibold))
                        .lineLimit(2)
                        .multilineTextAlignment(.leading)
                    if !artifact.summary.isEmpty {
                        Text(artifact.summary).font(.footnote).foregroundStyle(Theme.Palette.muted).lineLimit(2).multilineTextAlignment(.leading)
                    }
                }
                Spacer(minLength: 0)
                Image(systemName: "chevron.right").font(.caption.weight(.semibold)).foregroundStyle(Theme.Palette.subtle).padding(.top, 3)
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .riverPilotCard()
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("artifact-\(artifact.kind.rawValue)-\(artifact.id)")
        .accessibilityHint("Opens the \(artifact.kind.rawValue)")
    }

    /// The document the card stands for, among those its computer lists: by
    /// its ID, else this thread's one of that title, else this thread's only one.
    private var document: (host: String, id: String, title: String)? {
        func pick<Doc>(_ all: [Listed<Doc>], thread: (Doc) -> String?, title: (Doc) -> String) -> (String, String, String)? {
            let own = all.filter { thread($0.doc) == key.thread }
            let match =
                all.first { $0.documentId == artifact.document }
                ?? own.first { !artifact.title.isEmpty && title($0.doc) == artifact.title }
                ?? (own.count == 1 ? own.first : nil)
            return match.map { ($0.host, $0.documentId, title($0.doc)) }
        }
        switch artifact.kind {
        case .plan: return pick(model.documents.plans(hosts: [key.host]), thread: \.threadId, title: \.title)
        case .brief: return pick(model.documents.briefs(hosts: [key.host]), thread: \.threadId, title: \.title)
        }
    }
}

/// What a finished turn took, and how long ago an output message arrived (`"just now"`, `"1h ago"`).
struct TurnFooter: View {
    let totals: TurnTotals?
    var arrivedAt: Date?
    var now: Date = Date()

    var body: some View {
        let turnLabel = totals?.label
        let ageLabel = arrivedAt.map { Theme.relativeAge($0, now: now) }
        let combined = [turnLabel, ageLabel].compactMap { $0 }.joined(separator: " · ")
        if !combined.isEmpty {
            Group {
                if turnLabel != nil {
                    Label(combined, systemImage: "clock")
                        .accessibilityIdentifier("turn-totals")
                } else {
                    Text(combined)
                }
            }
            .font(.caption2.monospacedDigit())
            .foregroundStyle(Theme.Palette.subtle)
            .accessibilityLabel(
                [turnLabel.map { "This turn took \($0)" }, ageLabel.map { "Arrived \($0)" }]
                    .compactMap { $0 }.joined(separator: ", "))
        }
    }
}

/// A turn that stopped with an error, or a notice from the computer: what it
/// says, in full once opened, with a button that copies it.
struct NoticeCard: View {
    let item: Item
    @State private var copied = false
    @State private var whole = false

    private var isError: Bool { item.kind == .error }

    /// `text` with the pages it names as links, underlined: on this card the
    /// tint alone barely tells them from the words around them.
    private static func linked(_ text: String, cut: Bool) -> AttributedString {
        var linked = TextReference.linkingPages(in: text, cut: cut)
        for page in linked.runs.filter({ $0.link != nil }).map(\.range) {
            linked[page].swiftUI.underlineStyle = .single
        }
        return linked
    }

    var body: some View {
        let text = item.text.trimmingCharacters(in: .whitespacesAndNewlines)
        // Only what "Show all" opens is cut, whatever the text size: a short
        // error may end with the command that fixes it.
        let cut = !whole && (text.count > 420 || text.filter(\.isNewline).count >= 6)
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Image(systemName: isError ? "exclamationmark.circle" : "info.circle")
                Text(isError ? "This turn stopped with an error." : "Notice").fontWeight(.semibold)
                Spacer(minLength: 0)
                if !text.isEmpty {
                    Button {
                        UIPasteboard.general.string = item.text
                        copied = true
                    } label: {
                        Image(systemName: copied ? "checkmark" : "square.on.square")
                            .frame(width: 36, height: 30).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(copied ? "Copied" : isError ? "Copy the error" : "Copy the notice")
                    .accessibilityIdentifier("notice-copy-\(item.id)")
                }
            }
            .font(.footnote)
            .foregroundStyle(isError ? Theme.Palette.error : Theme.Palette.muted)
            if !text.isEmpty {
                Text(Self.linked(text, cut: item.textBytes != nil))
                    .font(isError ? Theme.Typeface.codeSmall : .footnote)
                    .foregroundStyle(isError ? Color.primary : Theme.Palette.muted)
                    .lineLimit(cut ? 6 : nil)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                if cut {
                    Button("Show all") { whole = true }
                        .buttonStyle(.plain)
                        .font(.footnote.weight(.medium))
                        .foregroundStyle(Theme.Palette.muted)
                        .frame(minHeight: 28)
                        .accessibilityIdentifier("notice-show-all-\(item.id)")
                }
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background((isError ? Theme.Palette.error.opacity(0.08) : Theme.Palette.panel), in: Theme.shape(Theme.Radius.control))
        .overlay(Theme.shape(Theme.Radius.control).stroke(isError ? Theme.Palette.error.opacity(0.25) : Theme.Palette.border, lineWidth: 0.5))
        .task(id: copied) {
            guard copied, (try? await Task.sleep(for: .seconds(2))) != nil else { return }
            copied = false
        }
        .accessibilityIdentifier("\(isError ? "error" : "notice")-\(item.id)")
    }
}
