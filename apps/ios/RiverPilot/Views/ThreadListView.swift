import RiverPilotKit
import SwiftUI

/// The desktop's thread list: the same warps, marks and order, each
/// warp a card in its colour. A busy row also says what the thread is
/// doing, since a phone has no hover to ask.
struct ThreadListView: View {
    let model: AppModel
    @AppStorage("threadFocus") private var focus = ThreadFocus.all
    @State private var placement: Placement = .active
    @State private var unfolded: Set<String> = []
    @State private var scrolled = false
    /// The host and placement whose warps the arrange sheet shows.
    @State private var arranging: WarpArrangement?

    private var host: HostState? { model.selectedHost }

    private var orderingBinding: Binding<String> {
        Binding(
            get: { host?.id ?? model.orderingHost },
            set: { model.chooseOrderingHost($0) })
    }

    var body: some View {
        let store = model.store
        let chief = placement == .active ? model.chief : nil
        // The Chief of Staff is pinned above the list and keeps its row in it, as on the desktop.
        let sections = ThreadGrouping.byWarp(
            hosts: store.hosts, orderingHost: host?.id,
            placement: placement)
        let families = sections.map { SidebarFocus.families($0.rows) }
        let rows = sections.flatMap(\.rows)
        let count = FleetCount(rows.map { row in
            FleetThread(hostId: row.hostId, hostName: row.hostName, thread: row.thread, alerts: row.attention == .waiting ? 1 : 0)
        })
        let parts = BarPart.threads(count)
        let needs = rows.filter { Urgency($0) <= .failed }.count
        let loading = host.map { $0.online && $0.snapshot == nil && $0.error == nil } ?? false
        let settled = Date().addingTimeInterval(-SidebarFocus.foldIdle)
        List {
            Group {
                RootHeader(
                    label: placement == .backlog ? "Backlog" : "Threads",
                    headline: rows.count == 1 ? "1 thread" : "\(rows.count) threads",
                    bar: parts, key: parts)
                SyncBanner(store: store, host: host)
                if let chief, let thread = Fleet.threads(hosts: store.hosts).first(where: { $0.key == chief }) {
                    ChiefCard(chief: thread, waiting: NeedsYou.count(model: model)) { model.push(.thread(chief)) }
                        .padding(.horizontal, -4)
                        .padding(.bottom, 14)
                }
                // The card and the switch span the list's width, past the header's text inset.
                FocusSwitch(focus: $focus, needsYou: needs)
                    .padding(.horizontal, -4)
            }
            .listRowInsets(EdgeInsets(top: 0, leading: 4, bottom: 0, trailing: 4))
            .listRowBackground(Color.clear)
            .listRowSeparator(.hidden)
            if sections.isEmpty {
                emptyState(loading: loading)
                    .listRowBackground(Color.clear)
                    .listRowSeparator(.hidden)
            }
            ForEach(Array(sections.enumerated()), id: \.element.id) { index, section in
                let arranged = SidebarFocus.arrange(
                    families[index], focus: focus, unfolded: unfolded.contains(section.id), settledBefore: settled)
                if focus == .all || !arranged.shown.isEmpty {
                    let refolds = unfolded.contains(section.id) && arranged.quiet > SidebarFocus.foldAfter
                    Section {
                        // Threads in no warp are one plain card, as on the desktop; only a warp has a header.
                        if section.warpId != nil {
                            // Only a Mac that lets the phone reorder and rename warps offers the arrange sheet.
                            let arrange: (() -> Void)? = store.host(section.hostId)?.snapshot?.capabilities?.warpEdits == true
                                ? { arranging = WarpArrangement(hostId: section.hostId, placement: section.placement, sections: sections) }
                                : nil
                            ProjectHeader(section: section, families: families[index], fold: refolds, arrange: arrange) {
                                unfolded.remove(section.id)
                            }
                            .listRowBackground(Theme.Palette.tint(section.color))
                        }
                        ForEach(arranged.shown) { family in
                            ForEach(family.members, id: \.row.id) { member in
                                ThreadRowButton(model: model, row: member.row, depth: member.depth, showHost: store.hosts.count > 1)
                                    .listRowBackground(Theme.Palette.tint(section.color))
                            }
                        }
                        if arranged.folded {
                            Button {
                                unfolded.insert(section.id)
                            } label: {
                                HStack(spacing: 5) {
                                    Text(arranged.quiet == 1 ? "1 quiet thread" : "\(arranged.quiet) quiet threads")
                                    Image(systemName: "chevron.down").font(.caption2.weight(.semibold))
                                }
                                .font(.subheadline)
                                .foregroundStyle(Theme.Palette.muted)
                                .padding(.leading, 26)
                            }
                            .buttonStyle(.plain)
                            .listRowBackground(Theme.Palette.tint(section.color))
                            .accessibilityIdentifier("fold-\(section.id)")
                        } else if refolds, section.warpId == nil {
                            Button {
                                unfolded.remove(section.id)
                            } label: {
                                HStack(spacing: 5) {
                                    Text("Show fewer")
                                    Image(systemName: "chevron.up").font(.caption2.weight(.semibold))
                                }
                                .font(.subheadline)
                                .foregroundStyle(Theme.Palette.muted)
                                .padding(.leading, 26)
                            }
                            .buttonStyle(.plain)
                            .listRowBackground(Theme.Palette.tint(section.color))
                            .accessibilityIdentifier("fold-\(section.id)")
                        }
                    }
                }
            }
        }
        .listStyle(.insetGrouped)
        .listSectionSpacing(14)
        .scrollContentBackground(.hidden)
        .contentMargins(.bottom, Theme.Metrics.dockClearance, for: .scrollContent)
        .contentMargins(.top, 0, for: .scrollContent)
        .environment(\.defaultMinListRowHeight, 40)
        .onScrolledPastHeader($scrolled)
        .rootChrome(model: model, title: placement == .backlog ? "Backlog" : "Threads", scrolled: scrolled) {
            Menu {
                sidebarOptions
            } label: {
                BarButtonLabel(systemImage: "line.3.horizontal.decrease")
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Sidebar options")
            .accessibilityIdentifier("sidebar-options")
        }
        .sensoryFeedback(.selection, trigger: arranging?.id)
        .sheet(item: $arranging) { arrangement in
            ArrangeWarpsSheet(model: model, arrangement: arrangement)
                .presentationDetents([.medium, .large])
        }
        .onChange(of: store.hosts.map(\.id), initial: true) { _, ids in
            if model.orderingHost.isEmpty, let first = ids.sorted().first { model.chooseOrderingHost(first) }
        }
        .refreshable { store.resync(host: host?.id) }
    }

    @ViewBuilder
    private var sidebarOptions: some View {
        let store = model.store
        if store.hosts.count > 1 || (!model.orderingHost.isEmpty && host == nil) {
            Picker("Sidebar on", selection: orderingBinding) {
                if !model.orderingHost.isEmpty && host == nil { Text("Saved sidebar").tag(model.orderingHost) }
                ForEach(store.hosts.sorted { $0.id < $1.id }) { host in
                    Text(host.name).tag(host.id)
                }
            }
            .accessibilityIdentifier("sidebar-host")
        }
        Picker("Placement", selection: $placement) {
            Text("Active").tag(Placement.active)
            Text("Backlog").tag(Placement.backlog)
        }
        .accessibilityIdentifier("sidebar-placement")
    }

    @ViewBuilder
    private func emptyState(loading: Bool) -> some View {
        if let host, host.snapshot == nil, host.error != nil {
            ContentUnavailableView {
                Label("Threads unavailable", systemImage: "tray")
            } description: {
                Text("Try loading this list again.")
            } actions: {
                Button("Retry") { model.store.resync(host: host.id) }
                    .accessibilityIdentifier("threads-retry")
            }
            .accessibilityIdentifier("threads-unavailable")
        } else {
            ContentUnavailableView(
                loading ? "Loading threads…" : "No threads", systemImage: "tray",
                description: Text(loading ? "" : placement == .backlog ? "Threads moved to the backlog appear here." : "Threads you start on your computer appear here.")
            )
            .accessibilityIdentifier(loading ? "threads-loading" : "threads-empty")
        }
    }
}

/// All, or only what waits on the user, with their counts; the Needs you
/// count in amber. The desktop's switch.
private struct FocusSwitch: View {
    @Binding var focus: ThreadFocus
    let needsYou: Int

    var body: some View {
        HStack(spacing: 3) {
            segment(.all, "All", nil)
            segment(.needsYou, "Needs you", needsYou)
        }
        .padding(3)
        .background(Color.primary.opacity(0.07), in: Capsule())
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("focus")
    }

    /// A segment; only Needs you carries a count, since the headline already counts every thread.
    private func segment(_ value: ThreadFocus, _ title: String, _ count: Int?) -> some View {
        let selected = focus == value
        return Button {
            withAnimation(.snappy(duration: 0.2)) { focus = value }
        } label: {
            HStack(spacing: 6) {
                Text(title).font(.subheadline.weight(selected ? .semibold : .medium))
                if let count {
                    Text("\(count)")
                        .font(.caption.weight(.bold))
                        .monospacedDigit()
                        .padding(.horizontal, 6)
                        .frame(minWidth: 20, minHeight: 20)
                        .foregroundStyle(Theme.Palette.muted)
                        .background(Color.primary.opacity(0.08), in: Capsule())
                }
            }
            .foregroundStyle(selected ? Color.primary : Theme.Palette.muted)
            .frame(maxWidth: .infinity, minHeight: 34)
            .background {
                if selected { Capsule().fill(Theme.Palette.card).shadow(color: .black.opacity(0.1), radius: 3, y: 1) }
            }
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(count.map { "\(title), \($0)" } ?? title)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier("focus-\(value.rawValue)")
    }
}

/// A warp's name with its dot, its counts as marks, and, once unfolded,
/// a control to fold its quiet threads again.
private struct ProjectHeader: View {
    let section: WarpSection
    let families: [ThreadFamily]
    let fold: Bool
    /// Opens the sheet that reorders and renames the Mac's warps; a long press calls it.
    let arrange: (() -> Void)?
    let refold: () -> Void

    var body: some View {
        let rows = families.flatMap(\.members).map(\.row)
        let marks: [(ThreadMark, Int, FleetState)] = [
            (ThreadMark(status: .waiting, unread: false), rows.filter { $0.attention == .waiting }.count, .needsYou),
            (
                ThreadMark(status: .failed, unread: false),
                rows.filter { $0.attention != .waiting && ($0.thread.status == .failed || $0.thread.status == .disconnected) }.count,
                .stopped
            ),
            (ThreadMark(status: .running, unread: false), rows.filter { $0.attention == .running }.count, .working),
            (ThreadMark(status: .idle, unread: true), rows.filter { $0.attention == .unread }.count, .finished),
        ]
        HStack(spacing: 8) {
            if let color = section.color {
                Circle().fill(Theme.Palette.warp(color)).frame(width: 9, height: 9)
            }
            Text(section.title).font(.headline).foregroundStyle(.primary).lineLimit(1)
            Spacer(minLength: 8)
            HStack(spacing: 8) {
                ForEach(Array(marks.enumerated()), id: \.offset) { _, entry in
                    if entry.1 > 0 {
                        HStack(spacing: 2) {
                            StatusMark(mark: entry.0).scaleEffect(0.8)
                            Text("\(entry.1)").font(.footnote.weight(.medium)).monospacedDigit().foregroundStyle(Theme.Palette.muted)
                        }
                    }
                }
            }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(marks.filter { $0.1 > 0 }.map { $0.2.phrase($0.1) }.joined(separator: ", "))
            if fold {
                Button(action: refold) {
                    Image(systemName: "chevron.up").font(.caption.weight(.semibold)).foregroundStyle(Theme.Palette.subtle)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Fold quiet threads")
            }
        }
        .padding(.top, 4)
        .contentShape(Rectangle())
        .onLongPressGesture(minimumDuration: 0.45) { arrange?() }
        .accessibilityAction(named: "Arrange warps") { arrange?() }
    }
}

/// A thread as a row: its mark, its title, what it is doing, and when it
/// was last used. Swipe for Read or Unread, and Stop while it works.
struct ThreadRowButton: View {
    let model: AppModel
    let row: ThreadRow
    let depth: Int
    let showHost: Bool

    var body: some View {
        let store = model.store
        let owner = store.host(row.hostId)
        let thread = owner?.thread(row.thread.id) ?? row.thread
        let items = (owner?.snapshot?.items ?? []).filter { $0.threadId == thread.id }
        let requests = items.filter(\.isPendingRequest)
        let alerts = owner?.snapshot?.alerts[thread.id] ?? 0
        let running = (owner?.snapshot?.threads ?? []).filter { $0.parent == thread.id && $0.status.isBusy }.count
        let activity = ThreadActivity(
            thread: thread, requests: requests, alerts: alerts, runningChildren: running,
            toolNames: ThreadActivity.toolNames(items))
        let detail = [activity.label, showHost ? row.hostName : nil].compactMap { $0 }.joined(separator: " · ")
        let state = FleetState(thread, needsYou: row.attention == .waiting)
        Button {
            model.push(.thread(ThreadKey(host: row.hostId, thread: row.thread.id)))
        } label: {
            HStack(alignment: .top, spacing: 10) {
                StatusMark(mark: row.mark).padding(.top, 2)
                VStack(alignment: .leading, spacing: 2) {
                    Text(thread.title.isEmpty ? "Untitled" : thread.title)
                        .font(thread.unread ? Theme.Typeface.rowTitleUnread : Theme.Typeface.rowTitle)
                        .foregroundStyle(.primary)
                        .lineLimit(2)
                        .multilineTextAlignment(.leading)
                    if !detail.isEmpty {
                        Text(detail).font(Theme.Typeface.detail).foregroundStyle(Theme.Palette.muted).lineLimit(1)
                    }
                }
                Spacer(minLength: 8)
                if let used = thread.lastUsed {
                    Text(Theme.shortTime(used)).font(.footnote).foregroundStyle(Theme.Palette.subtle).monospacedDigit()
                }
            }
            .padding(.leading, CGFloat(min(depth, 4)) * 22)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(accessibilityLabel(thread: thread, state: state, detail: detail))
        .accessibilityAddTraits(.isButton)
        .accessibilityIdentifier("thread-\(row.thread.id)")
        .swipeActions(edge: .trailing, allowsFullSwipe: false) {
            if thread.isRunning {
                Button {
                    Task { await store.act(host: row.hostId, .stop(threadId: thread.id)) }
                } label: {
                    Label("Stop", systemImage: "stop.fill")
                }
                .tint(Theme.Palette.error)
            }
            Button {
                Task { await store.act(host: row.hostId, .setUnread(threadId: thread.id, unread: !thread.unread)) }
            } label: {
                Label(thread.unread ? "Read" : "Unread", systemImage: thread.unread ? "checkmark" : "circle.fill")
            }
            .tint(Theme.Palette.accent)
        }
    }

    private func accessibilityLabel(thread: RiverPilotThread, state: FleetState, detail: String) -> String {
        let word: String? =
            switch thread.status {
            case .failed: "failed"
            case .disconnected: "disconnected"
            case .killed: "stopped"
            default:
                switch state {
                case .needsYou: "needs you"
                case .working: "working"
                case .finished: "unread"
                case .stopped, .quiet: nil
                }
            }
        return [thread.title.isEmpty ? "Untitled" : thread.title, word, detail.isEmpty ? nil : detail].compactMap { $0 }.joined(separator: ", ")
    }
}

/// The Chief of Staff, pinned above the list: the thread that runs the others
/// and tells the user what needs them, larger than a row, with how many
/// threads wait on the user. A tap opens its conversation.
private struct ChiefCard: View {
    let chief: FleetThread
    let waiting: Int
    let open: () -> Void

    var body: some View {
        Button(action: open) {
            HStack(spacing: 14) {
                Image(systemName: "shield.fill")
                    .font(.system(size: 19, weight: .semibold))
                    .foregroundStyle(Theme.Palette.page)
                    .frame(width: 46, height: 46)
                    .background(Theme.Palette.accent, in: Circle())
                    .overlay(alignment: .bottomTrailing) {
                        StatusMark(mark: chief.mark)
                            .scaleEffect(0.8)
                            .padding(3)
                            .background(Theme.Palette.card, in: Circle())
                            .offset(x: 4, y: 4)
                    }
                VStack(alignment: .leading, spacing: 3) {
                    Text(chief.thread.title.isEmpty ? "Chief of Staff" : chief.thread.title)
                        .font(.headline)
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                    Text(chief.activity.label ?? "Runs your threads and tells you what needs you")
                        .font(Theme.Typeface.detail)
                        .foregroundStyle(Theme.Palette.muted)
                        .lineLimit(1)
                }
                Spacer(minLength: 8)
                if waiting > 0 {
                    Text("\(waiting)")
                        .font(.footnote.weight(.bold))
                        .monospacedDigit()
                        .foregroundStyle(Theme.Palette.needsYouInk)
                        .padding(.horizontal, 8)
                        .frame(minHeight: 24)
                        .background(Theme.Palette.needsYou, in: Capsule())
                }
                Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(Theme.Palette.subtle)
            }
            .padding(16)
            .background(Theme.Palette.card.mix(with: Theme.Palette.accent, by: 0.06), in: Theme.shape(Theme.Radius.card))
            .overlay(Theme.shape(Theme.Radius.card).stroke(Theme.Palette.border, lineWidth: 0.5))
            .contentShape(Theme.shape(Theme.Radius.card))
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .combine)
        .accessibilityValue(waiting > 0 ? "\(waiting) need you" : "")
        .accessibilityIdentifier("chief-card")
    }
}

/// A concise sync state indicator from real connection + snapshot state.
struct SyncBanner: View {
    let store: ThreadStore
    let host: HostState?

    var body: some View {
        let label = syncLabel
        if !label.isEmpty {
            HStack(spacing: 6) {
                if syncing {
                    ProgressView().controlSize(.mini)
                }
                Text(label)
                    .font(.caption)
                    .foregroundStyle(Theme.Palette.muted)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.vertical, 2)
            .accessibilityIdentifier("sync-banner")
        }
    }

    private var syncing: Bool {
        guard let host else { return false }
        return host.online && (host.snapshot == nil || !store.isSynced(host: host.id))
    }

    private var syncLabel: String {
        guard let host else { return "" }
        if host.error != nil { return "Sync error" }
        if !host.online { return "Offline" }
        if host.snapshot == nil { return "Resyncing…" }
        if !store.isSynced(host: host.id) { return "Resyncing…" }
        let lag = store.syncLag(host: host.id)
        if lag > 0 { return "Syncing · \(lag) behind" }
        return "Up to date"
    }
}
