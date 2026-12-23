import RiverPilotKit
import SwiftUI

/// A thread as one row: its mark, title, a line, and a time or a chevron.
struct FleetRow: View {
    let thread: FleetThread
    let detail: String
    var time: Date?
    var chevron = false
    var twoLines = false
    var plain = false
    var mark: ThreadMark?

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            StatusMark(mark: mark ?? thread.mark)
                .padding(.top, 2)
            VStack(alignment: .leading, spacing: 2) {
                Text(thread.thread.title.isEmpty ? "Untitled" : thread.thread.title)
                    .font(thread.thread.unread ? Theme.Typeface.rowTitleUnread : Theme.Typeface.rowTitle)
                    .foregroundStyle(.primary)
                    .lineLimit(2)
                    .multilineTextAlignment(.leading)
                if !detail.isEmpty {
                    InlineText(detail)
                        .font(Theme.Typeface.detail)
                        .foregroundStyle(Theme.Palette.muted)
                        .lineLimit(twoLines ? 2 : 1)
                        .multilineTextAlignment(.leading)
                }
            }
            Spacer(minLength: 8)
            if let time {
                Text(Theme.shortTime(time)).font(.footnote).foregroundStyle(Theme.Palette.subtle).monospacedDigit()
            } else if chevron {
                Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(Theme.Palette.subtle).padding(.top, 3)
            }
        }
        .padding(.horizontal, plain ? 2 : 14)
        .padding(.vertical, 12)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

/// A recorded result as a row: the thread, the result's first sentences, the time.
struct ResultRow: View {
    let entry: HistoryEntry

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            StatusMark(mark: ThreadMark(status: .idle, unread: false)).padding(.top, 2)
            VStack(alignment: .leading, spacing: 2) {
                Text(entry.threadTitle.isEmpty ? "Untitled" : entry.threadTitle).font(Theme.Typeface.rowTitle).foregroundStyle(.primary).lineLimit(1)
                InlineText(entry.summary).font(Theme.Typeface.detail).foregroundStyle(Theme.Palette.muted).lineLimit(2)
            }
            Spacer(minLength: 8)
            if let date = entry.date {
                Text(Theme.shortTime(date)).font(.footnote).foregroundStyle(Theme.Palette.subtle).monospacedDigit()
            }
        }
        .padding(.horizontal, 2)
        .padding(.vertical, 12)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}

/// The hairline between two rows, from under the title.
struct RowDivider: View {
    let first: Bool
    var inset: CGFloat = 40

    var body: some View {
        if !first {
            Rectangle().fill(Theme.Palette.border).frame(height: 0.5).padding(.leading, inset)
        }
    }
}

/// A row under a finger: a quiet pill inside its card, firing `onPressBegan` on frame 1 of touch-down.
struct PressedRowStyle: ButtonStyle {
    var onPressBegan: (() -> Void)?

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background {
                if configuration.isPressed {
                    Theme.shape(10)
                        .fill(Theme.Palette.accent.opacity(0.11))
                        .padding(.horizontal, 5)
                        .padding(.vertical, 2)
                }
            }
            .contentShape(Rectangle())
            .onChange(of: configuration.isPressed) { _, pressed in
                if pressed { onPressBegan?() }
            }
    }
}

struct RowPrecomputed: Equatable {
    let connectionLabel: String?
    let silentAt: Date?
    let ageText: String?
    let isMoving: Bool
}

/// A thread as one line: its mark and title, then its pull request, its
/// computer, how much waits on the user, and how long ago it was used. A
/// second line shows only for a move. Read, Unread and Stop are in the row's
/// menu; it has no swipes.
struct ThreadRowButton: View {
    let model: AppModel
    let row: ThreadRow
    let depth: Int
    let showHost: Bool
    var moveError: String?
    var pullRequests: [HostedPR] = []
    /// Set for a row at the list's foot, which names its warp itself.
    var backlogWarp: WarpSection?
    /// The phone is loading the row's computer: its glyph pulses.
    var syncing = false
    /// Only the active list draws a mark, including for finished children.
    var placement: Placement = .active
    /// A move this list sent itself, said under the title until it lands.
    var busyNote: String?
    /// Keeps the row lit for a moment after its conversation closes.
    var highlight: ReturnHighlight?
    /// O(1) pre-indexed row metrics from `ThreadListView`, avoiding per-cell `store.hosts` scans.
    var precomputed: RowPrecomputed?
    @ScaledMetric(relativeTo: .callout) private var height: CGFloat = 37
    /// Where a thread's title starts in its card, past its mark.
    static let titleInset: CGFloat = 38
    @Environment(\.dynamicTypeSize) private var textSize

    var body: some View {
        let badge = pullRequests.isEmpty ? nil : ThreadPRBadge.hosted(pullRequests, model: model)
        let silentDate = precomputed != nil ? precomputed?.silentAt : model.store.silentAt[row.hostId]
        AtDeadline(date: silentDate) { silent in
            AtDeadline(date: badge?.freshUntil) { stale in button(silent: silent, badge: badge, stale: stale) }
        }
    }

    private func button(silent: Bool, badge: ThreadPRBadge?, stale: Bool) -> some View {
        let store = model.store
        let ownerSnapshot = precomputed != nil ? store.nonReactiveHost(row.hostId)?.snapshot : store.host(row.hostId)?.snapshot
        let thread = row.thread
        let connection = precomputed != nil
            ? precomputed?.connectionLabel
            : ThreadIndicators.connectionLabel(store: store, host: row.hostId)
        let status = ThreadIndicators(thread: thread, row: row, snapshot: ownerSnapshot, silent: silent, connection: connection)
        let moving = precomputed?.isMoving ?? store.moving.contains(row.key)
        let note = moving ? "Moving…" : busyNote ?? moveError
        let age = placement == .active && thread.status == .idle && thread.delegation != "finished" && thread.indicator?.sleepUntil == nil
            ? (precomputed != nil ? precomputed?.ageText : thread.lastUsed.map { Theme.age($0) })
            : nil
        let target = ThreadKey(host: row.hostId, thread: row.thread.id)
        return Button {
            Haptics.rowTap()
            highlight?.opened(target)
            model.paths[model.selectedTab] = [.thread(target)]
        } label: {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 8) {
                    if placement == .active { StatusMark(mark: status.mark, spins: true) }
                    HStack(spacing: 6) {
                        Text(thread.title.isEmpty ? "Untitled" : thread.title)
                            .font(thread.unread ? Theme.Typeface.threadRowUnread : Theme.Typeface.threadRow)
                            .foregroundStyle(placement == .retired ? AnyShapeStyle(Theme.Palette.muted) : AnyShapeStyle(.primary))
                            .opacity(row.hostOnline ? 1 : 0.6)
                            // One line, but at the accessibility sizes it would cut nearly every title short.
                            .lineLimit(textSize.isAccessibilitySize ? 3 : 1)
                            .multilineTextAlignment(.leading)
                        ThreadFlags(thread: thread)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    HStack(spacing: 8) { trailing(thread, waiting: status.requests, badge: badge, stale: stale, age: age) }
                }
                if let note {
                    Text(note).font(Theme.Typeface.detail)
                        .foregroundStyle(moveError == nil ? Theme.Palette.muted : Theme.Palette.error)
                        .multilineTextAlignment(.leading)
                        .padding(.leading, 24)
                        .padding(.bottom, 9)
                }
            }
            .padding(.leading, 14 + CGFloat(min(depth, 4)) * 18)
            .padding(.trailing, 14)
            .frame(minHeight: height)
            .contentShape(Rectangle())
        }
        .buttonStyle(PressedRowStyle {
            model.store.prewarmTranscript(target)
        })
        .background { if let highlight { ReturnHighlightPill(highlight: highlight, key: row.key) } }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel([
            status.accessibilityLabel, note, badge?.label(stale: stale), backlogWarp?.warpId == nil ? nil : backlogWarp?.title,
            showHost && !row.hostName.isEmpty ? row.hostName : nil, status.mark.state == .cached ? nil : connection,
            age,
        ].compactMap { $0 }.joined(separator: ", "))
        .accessibilityAddTraits(.isButton)
        .accessibilityIdentifier("thread-\(row.thread.id)")
    }

    @ViewBuilder
    private func trailing(_ thread: RiverPilotThread, waiting: Int, badge: ThreadPRBadge?, stale: Bool, age: String?) -> some View {
        if let name = backlogWarp?.warpId == nil ? nil : backlogWarp?.title {
            Text(name)
                .font(.caption2.weight(.semibold))
                .lineLimit(1)
                .foregroundStyle(backlogWarp?.color.map(Theme.Palette.warpInk) ?? Theme.Palette.muted)
                .padding(.horizontal, 4)
                .background(Theme.Palette.warpFill(backlogWarp?.color), in: Theme.shape(4))
                .frame(maxWidth: 110, alignment: .trailing)
                .fixedSize(horizontal: true, vertical: false)
        }
        if let badge { badge.icon(stale: stale) }
        if showHost || !row.hostOnline || syncing {
            HostGlyph.thread(row.hostName, online: row.hostOnline, syncing: syncing)
        }
        if waiting > 0 { NeedsBadge(count: waiting) }
        if placement == .active && thread.delegation == "finished" && (thread.status.isBusy || thread.status == .idle) {
            Text("Finished").font(Theme.Typeface.threadAge).foregroundStyle(Theme.Palette.muted)
        } else if let age {
            Text(age).font(Theme.Typeface.threadAge).foregroundStyle(Theme.Palette.muted).lineLimit(1).fixedSize()
        }
    }
}

/// The row the user opened, lit while its conversation is up and for a
/// moment after they come back. Only each row's pill reads it, so lighting
/// one neither groups the list again nor draws any row again.
@Observable
final class ReturnHighlight {
    private(set) var key: ThreadKey?
    @ObservationIgnored private var fade: Task<Void, Never>?

    /// How long the row stays clearly lit once the list is back, and how long it takes to fade.
    static let hold = Duration.milliseconds(950)
    static let fadeOut = 0.65

    func opened(_ key: ThreadKey) {
        fade?.cancel()
        if self.key != key {
            self.key = key
        }
    }

    func returned() {
        fade?.cancel()
        guard key != nil else { return }
        fade = Task {
            try? await Task.sleep(for: Self.hold)
            guard !Task.isCancelled else { return }
            withAnimation(.easeOut(duration: Self.fadeOut)) { key = nil }
        }
    }
}

/// Visible active/return highlight: a clean tinted rounded pill shown immediately on tap,
/// kept while open in two panes or under an interactive swipe-back, and faded out gently on return.
private struct ReturnHighlightPill: View {
    let highlight: ReturnHighlight
    let key: ThreadKey

    var body: some View {
        if highlight.key == key {
            let pill = Theme.shape(10)
            pill.fill(Theme.Palette.accent.opacity(0.11))
                .overlay {
                    pill.strokeBorder(Theme.Palette.accent.opacity(0.2), lineWidth: 0.5)
                }
                .padding(.horizontal, 5)
                .padding(.vertical, 2)
                .transition(.opacity)
                .allowsHitTesting(false)
        }
    }
}

/// Tells the highlight which thread's page is on the Threads stack. A view of
/// its own, so a push or a pop does not build the list again.
struct ReturnHighlightWatcher: View {
    let model: AppModel
    let highlight: ReturnHighlight

    private var opened: ThreadKey? {
        if case .thread(let key)? = model.path(.threads).first { return key }
        return nil
    }

    var body: some View {
        Color.clear
            .onChange(of: opened, initial: true) { old, next in
                if let next {
                    highlight.opened(next)
                } else if old != nil {
                    highlight.returned()
                }
            }
            .accessibilityHidden(true)
    }
}

/// What a long press on a thread's row offers. Its body runs when the menu
/// opens, not with every row the list draws.
struct ThreadRowMenu: View {
    let model: AppModel
    let row: ThreadRow
    /// Optional override; when `nil`, resolves lazily from `store.placementEdits` only when the menu opens.
    var edits: [PlacementEdit]? = nil
    var retired = false
    let peek: () -> Void
    let rename: (RiverPilotThread) -> Void
    let place: (PlacementEdit) -> Void
    /// Brings a retired thread back to Active, where its computer takes moves.
    var restore: (() -> Void)?

    var body: some View {
        let store = model.store
        let owner = store.host(row.hostId)
        let thread = owner?.thread(row.thread.id) ?? row.thread
        let resolvedEdits = edits ?? (retired ? [] : store.placementEdits[row.key] ?? [])
        Section {
            Button("Peek latest", systemImage: "eye", action: peek)
                .accessibilityIdentifier("row-peek")
            if !retired {
                Button(thread.unread ? "Mark as read" : "Mark as unread", systemImage: thread.unread ? "checkmark.circle" : "circle.fill") {
                    Task { await store.act(host: row.hostId, .setUnread(threadId: thread.id, unread: !thread.unread)) }
                }
                .accessibilityIdentifier("row-unread")
            }
            if thread.isRunning {
                Button(row.hostOnline ? "Stop" : "Stop (computer offline)", systemImage: "stop.circle") {
                    Task { await store.act(host: row.hostId, .stop(threadId: thread.id)) }
                }
                .disabled(!row.hostOnline)
                .accessibilityIdentifier("row-stop")
            }
        }
        if !retired {
            let choice = ThreadNotify.of(row.key, in: model.defaults)
            Menu {
                Picker("Notifications", selection: Binding(get: { choice }, set: { notify($0) })) {
                    ForEach(ThreadNotify.allCases) { choice in
                        Label(choice.name, systemImage: choice.symbol).tag(choice)
                    }
                }
                .accessibilityIdentifier("row-notify")
            } label: {
                Label("Notifications", systemImage: choice.symbol)
            }
            .accessibilityIdentifier("row-notifications")
        }
        if owner?.snapshot?.capabilities?.titleEdits == true, row.hostOnline {
            Button("Rename…", systemImage: "pencil") { rename(thread) }
                .accessibilityIdentifier("row-rename")
        }
        Section {
            if let restore {
                Button("Move to Active", systemImage: "tray.and.arrow.up", action: restore)
                    .accessibilityIdentifier("row-restore")
            }
            if row.thread.parent == nil, resolvedEdits.first?.from == row.thread.placement {
                ForEach(resolvedEdits, id: \.to) { edit in
                    Button(edit.confirmation == nil ? edit.label : "\(edit.label)…", role: edit.to == .retired ? .destructive : nil) { place(edit) }
                        .accessibilityIdentifier("row-move-\(edit.to.rawValue)")
                }
            }
        }
    }

    private func notify(_ choice: ThreadNotify) {
        guard choice != ThreadNotify.of(row.key, in: model.defaults) else { return }
        ThreadNotify.set(choice, for: row.key, in: model.defaults)
        (UIApplication.shared.delegate as? AppDelegate)?.notifier.preferencesChanged()
    }
}
