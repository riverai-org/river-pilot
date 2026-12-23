import RiverPilotKit
import SwiftUI

/// The desktop's thread list: the same warps, marks and order, each
/// warp a card in its colour and each thread one line. What the user acts on
/// most, the Chief of Staff, stays above the scroll.
struct ThreadListView: View {
    let model: AppModel
    /// Every thread shows: what waits on the user is marked in its row.
    private let focus = ThreadFocus.all
    @State private var placement: Placement = .active
    @State private var unfolded: Set<String> = []
    /// The warps whose threads are put away, one section ID a line.
    @AppStorage("collapsedWarps") private var collapsedWarps = ""
    /// The host and placement whose warps the arrange sheet shows.
    @State private var arranging: WarpArrangement?
    @State private var scopePicker: (isStop: Bool, hosts: [HostState])?
    @State private var stopTargets: [HostState]?
    @State private var confirming: PlacementEdit?
    @State private var reviewingMoves = false
    @State private var moveErrors: [ThreadKey: String] = [:]
    /// The archive at the list's foot is closed until asked for, and shows a page at a time.
    @State private var retiredLimit = RetiredArchive.page
    /// Retired threads on their way back to Active.
    @State private var restoring: Set<ThreadKey> = []
    @State private var highlight = ReturnHighlight()
    @State private var peeking: PeekTarget?
    /// Non-observable box holding the list's inner width for lifted context-menu previews, so dragging
    /// the iPhone Duo split divider never invalidates or regroups `ThreadListView`.
    @State private var liftedWidth = LiftedWidthBox()
    @State private var projectionCache = ThreadListProjectionCache()
    /// The row whose menu is open. Only then is the card drawn under it by the row above: left
    /// there, that slice would cover the row once the system puts its cell back on top.
    @State private var liftedRow: ThreadKey?
    /// A pull to refresh is under way.
    @State private var pulling = false
    /// The warp whose name's menu is open: its first row draws the card under the name meanwhile.
    @State private var liftedWarp: String?
    /// How far inside its warp's card a row is lit for its menu.
    private static let liftInset: CGFloat = 5
    @Environment(\.colorScheme) private var colorScheme
    @State private var renaming: RenameTarget?
    @State private var renameText = ""
    /// Why the last rename did not happen, said in its dialog when it opens again.
    @State private var renameFailure: String?

    private var entries: [HostState] { model.knownComputerEntries }
    private var host: HostState? { model.isUnifiedSidebar ? nil : entries.first { $0.id == model.orderingHost } }
    private var shownHosts: [HostState] { model.isUnifiedSidebar ? entries : host.map { [$0] } ?? [] }

    private var recoverableDrafts: [ThreadKey] {
        let visible = Set(shownHosts.map(\.id))
        return model.store.composers.keys.filter { visible.contains($0.host) && model.store.needsDraftRecovery($0) }
            .sorted { ($0.host, $0.thread) < ($1.host, $1.thread) }
    }

    private var fallbackHostId: String? {
        (!model.isUnifiedSidebar && model.isDirectlyPaired(model.orderingHost) ? model.orderingHost : nil)
            ?? model.pairings.first?.hostId
    }

    private var orderingBinding: Binding<String> {
        Binding(
            get: { model.isUnifiedSidebar ? ThreadGrouping.allHosts : model.orderingHost },
            set: { model.chooseOrderingHost($0) })
    }

    var body: some View {
        let moves = model.store.placementUndo.visible
        let shown = contents
        VStack(spacing: 0) {
            header(shown)
            threadList(shown)
                .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { liftedWidth.width = max(240, $0 - 2 * Theme.Metrics.list) }
                .frame(minHeight: 52) // Keep the root controls clear even with a long batch.
                .contentMargins(.bottom, moves.isEmpty ? Theme.Metrics.dockClearance : 8, for: .scrollContent)
            if !moves.isEmpty {
                PlacementUndoBar(store: model.store, moves: moves, expanded: $reviewingMoves)
                    .padding(.horizontal, Theme.Metrics.margin)
                    .padding(.top, 8)
                    .padding(.bottom, Theme.Metrics.dockHeight + 10)
                    .layoutPriority(1)
            }
        }
        .background { ReturnHighlightWatcher(model: model, highlight: highlight) }
        .onChange(of: moves.count) { if moves.count < 2 { reviewingMoves = false } }
        .rootChrome(model: model, title: placement == .backlog ? "Backlog" : placement == .retired ? "Retired" : "Threads", scrolled: false,
                    fadeHeight: moves.isEmpty ? 130 : 0, margin: Theme.Metrics.list) {
            if placement == .active, let chief = shown.chiefKey {
                ChiefButton(unread: shown.chiefUnread) {
                    Haptics.rowTap()
                    highlight.opened(chief)
                    model.push(.thread(chief))
                }
            }
            Menu {
                sidebarOptions
            } label: {
                BarButtonLabel(systemImage: "ellipsis")
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Sidebar options")
            .accessibilityIdentifier("sidebar-options")
        }
    }

    /// Non-observable box so geometry updates during split-divider drags never trigger `ThreadListView.body`.
    private final class LiftedWidthBox {
        var width: CGFloat = 340
    }

    private final class ThreadListProjectionCache {
        var fingerprint: Int?
        var contents = Contents()
    }

    /// What the list draws, grouped once and cached across non-sidebar events.
    private struct Contents {
        var sections: [WarpSection] = []
        var families: [[ThreadFamily]] = []
        var arranged: [ArrangedFamilies] = []
        var hostCount = 0
        var syncingHosts: Set<String> = []
        var precomputed: [ThreadKey: RowPrecomputed] = [:]
        var pullRequests: [ThreadKey: [HostedPR]] = [:]
        var recoverableDrafts: [ThreadKey] = []
        var chiefKey: ThreadKey?
        var chiefUnread = false
        var empty = ThreadListEmptyState.empty
        /// How many retired threads the shown computers keep, and the ones loaded once the archive is open.
        var retiredCount = 0
        var retired: RetiredArchive?
    }

    /// O(1) cache key using `store.sidebarRevision` so `ThreadListView.body` neither walks
    /// 3,500+ threads nor subscribes to `store.hosts` during background `tools` / `item` churn.
    private func computeSidebarFingerprint(store: ThreadStore, now: Date) -> Int {
        var h = Hasher()
        h.combine(store.sidebarRevision)
        h.combine(store.hostAvailabilityRevision)
        h.combine(store.dashboardRevision)
        h.combine(store.silentAt)
        h.combine(model.dashboard.snapshots.count)
        for (hostId, dash) in model.dashboard.snapshots {
            h.combine(hostId)
            h.combine(dash.prs)
            h.combine(dash.settled?.count ?? 0)
        }
        h.combine(placement)
        h.combine(model.isUnifiedSidebar)
        h.combine(model.orderingHost)
        h.combine(model.foldIdleThreads)
        h.combine(unfolded)
        h.combine(collapsedWarps)
        h.combine(retiredLimit)
        // Refresh relative age strings & 1-hour idle fold threshold every 30s without sub-second churn.
        h.combine(Int(now.timeIntervalSince1970 / 30))
        h.combine(store.moving)
        h.combine(store.composers.count)
        for (k, session) in store.composers where session.hasUnsentWork {
            h.combine(k)
        }
        h.combine(model.pairings.count)
        for p in model.pairings {
            h.combine(p.hostId)
            h.combine(p.hostName)
            h.combine(model.pairingStatuses[p.hostId]?.state)
        }
        let voiceOver = UIAccessibility.isVoiceOverRunning
        h.combine(voiceOver)
        if voiceOver {
            for host in store.hosts {
                for t in host.snapshot?.threads ?? [] {
                    h.combine(t.id)
                    h.combine(t.runningTools)
                    h.combine(t.waitingOnTools)
                }
            }
        }
        return h.finalize()
    }

    private var contents: Contents {
        let store = model.store
        let now = Date()
        let fp = computeSidebarFingerprint(store: store, now: now)
        if projectionCache.fingerprint == fp {
            return projectionCache.contents
        }

        let pairedNames = Dictionary(model.pairings.map { ($0.hostId, $0.hostName) }, uniquingKeysWith: { first, _ in first })
        // The Chief of Staff is pinned above the list and keeps its row in it, as on the desktop.
        let all = ThreadGrouping.byWarp(
            hosts: store.hosts, orderingHost: model.isUnifiedSidebar ? ThreadGrouping.allHosts : model.orderingHost,
            placement: placement == .active ? nil : placement, preferredOrderingHost: model.unifiedOrderingHost,
            pairedHostNames: pairedNames, liveHosts: ThreadIndicators.liveHosts(store))
        var shown = Contents()
        // The retired archive lists by when each thread was last active, not by warp.
        shown.sections = placement == .retired ? [] : all.filter { $0.placement == placement }
        shown.families = shown.sections.map { SidebarFocus.families($0.rows) }
        let settled = now.addingTimeInterval(-SidebarFocus.foldIdle)
        let foldsIdle = placement == .active && model.foldIdleThreads
        shown.arranged = zip(shown.sections, shown.families).map { section, families in
            SidebarFocus.arrange(
                families, focus: placement == .active ? focus : .all,
                unfolded: unfolded.contains(section.id), settledBefore: settled,
                foldsIdle: foldsIdle)
        }
        // Only the archive's own view counts and sorts its threads.
        if placement == .retired {
            let scope = model.isUnifiedSidebar ? ThreadGrouping.allHosts : model.orderingHost
            shown.retiredCount = ThreadGrouping.retiredCount(hosts: store.hosts, orderingHost: scope)
            if shown.retiredCount > 0 {
                shown.retired = ThreadGrouping.retired(
                    hosts: store.hosts, orderingHost: scope, limit: retiredLimit, now: now, pairedHostNames: pairedNames)
            }
        }

        let hostSet = Set(shown.sections.lazy.flatMap(\.rows).map(\.hostId))
            .union((shown.retired?.groups ?? []).lazy.flatMap(\.rows).map(\.hostId))
        shown.hostCount = hostSet.count
        shown.syncingHosts = Set(hostSet.filter { store.isSyncingNonReactive(host: $0) })

        var connectionLabelsByHost: [String: String?] = [:]
        for hid in hostSet {
            connectionLabelsByHost[hid] = ThreadIndicators.connectionLabelNonReactive(store: store, host: hid)
        }
        let silentMap = store.silentAt
        let movingKeys = store.moving
        var precomputed: [ThreadKey: RowPrecomputed] = [:]
        func populateRow(_ row: ThreadRow) {
            guard precomputed[row.key] == nil else { return }
            precomputed[row.key] = RowPrecomputed(
                connectionLabel: connectionLabelsByHost[row.hostId] ?? nil,
                silentAt: silentMap[row.hostId],
                ageText: row.thread.lastUsed.map { Theme.age($0, now: now) },
                isMoving: movingKeys.contains(row.key))
        }
        for section in shown.sections {
            for r in section.rows { populateRow(r) }
        }
        for group in shown.retired?.groups ?? [] {
            for r in group.rows { populateRow(r) }
        }
        shown.precomputed = precomputed
        shown.pullRequests = Dictionary(
            grouping: model.dashboard.pullRequests(store: store).filter { $0.pr.state.lowercased() == "open" },
            by: \.threadKey)
        shown.recoverableDrafts = recoverableDrafts
        if let chief = model.chief,
           let chiefThread = store.nonReactiveHost(chief.host)?.thread(chief.thread),
           chiefThread.placement != .retired
        {
            shown.chiefKey = chief
            shown.chiefUnread = chiefThread.unread
        }

        shown.empty = ThreadListEmptyState.resolve(
            hosts: shownHosts, store: store, pairingStatuses: model.pairingStatuses,
            fallbackHostId: fallbackHostId, hasPairings: !model.pairings.isEmpty)

        projectionCache.fingerprint = fp
        projectionCache.contents = shown
        return shown
    }

    private func header(_ shown: Contents) -> some View {
        let syncing = SyncBanner.shouldShow(hasRows: !shown.sections.isEmpty, emptyState: shown.empty)
        // With nothing pinned the list starts under the bar, with no rule above it;
        // the sync line draws nothing while every computer is up to date.
        let empty = placement == .active && model.stopAllNotice == nil
        return VStack(spacing: 6) {
            if placement != .active {
                HStack {
                    Text(placement == .retired ? "Retired" : "Backlog").font(Theme.Typeface.warpName).accessibilityAddTraits(.isHeader)
                    Spacer()
                    Button("Show active") {
                        Haptics.control()
                        placement = .active
                    }
                        .font(Theme.Typeface.warpName)
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("show-active")
                }
                .frame(minHeight: 32)
                .padding(.horizontal, 6)
            }
            // With threads to show, the sync line is the list's first row and scrolls away with it.
            if syncing, shown.sections.isEmpty {
                syncLine
            }
            if let notice = model.stopAllNotice {
                HStack(spacing: 8) {
                    Text(notice).font(.caption).foregroundStyle(Theme.Palette.muted).frame(maxWidth: .infinity, alignment: .leading)
                    Button("Dismiss", systemImage: "xmark") { model.clearStopAllNotice() }.labelStyle(.iconOnly).font(.caption2.weight(.semibold)).foregroundStyle(Theme.Palette.subtle).buttonStyle(.plain)
                }
                .padding(.horizontal, 6).padding(.vertical, 4)
                .accessibilityIdentifier("stop-resume-notice")
            }
        }
        .padding(.horizontal, Theme.Metrics.list)
        .padding(.bottom, empty ? 0 : 6)
        .frame(maxWidth: .infinity)
        .overlay(alignment: .bottom) { if !empty { Rectangle().fill(Theme.Palette.border).frame(height: 0.5) } }
    }

    private func isCollapsed(_ section: WarpSection) -> Bool {
        section.warpId != nil && focus == .all && collapsedWarps.split(separator: "\n").contains { $0 == section.id }
    }

    private func toggleCollapsed(_ id: String) {
        var ids = collapsedWarps.split(separator: "\n").map(String.init)
        Haptics.fold(collapsing: !ids.contains(id))
        if let index = ids.firstIndex(of: id) { ids.remove(at: index) } else { ids.append(id) }
        withAnimation(.snappy(duration: 0.2)) { collapsedWarps = ids.joined(separator: "\n") }
    }

    private var syncLine: SyncBanner {
        let store = model.store
        var line = SyncBanner(store: store, hosts: shownHosts, pairingStatuses: model.pairingStatuses) { offline in
            let only = offline.count == 1 ? offline[0].id : nil
            model.reconnect(hostId: only)
            store.resync(host: only)
        }
        line.saysBusy = false
        return line
    }

    private func threadList(_ shown: Contents) -> some View {
        let store = model.store
        let pairedNames = Dictionary(model.pairings.map { ($0.hostId, $0.hostName) }, uniquingKeysWith: { first, _ in first })
        let directHostIds = model.directHostIds
        let sections = shown.sections
        let showHost = shown.hostCount > 1
        let syncingHosts = shown.syncingHosts
        let pullRequests = shown.pullRequests
        func row(_ row: ThreadRow, depth: Int, warp: WarpSection? = nil, retired: Bool = false) -> some View {
            let restore: (() -> Void)? = retired && canRestore(row) ? { self.restore(row) } : nil
            let precomputed = shown.precomputed[row.key]
            func button(lifted: Bool) -> ThreadRowButton {
                ThreadRowButton(
                    model: model, row: row, depth: depth, showHost: showHost, moveError: moveErrors[row.key],
                    pullRequests: retired ? [] : (pullRequests[row.key] ?? []), backlogWarp: warp,
                    syncing: syncingHosts.contains(row.hostId), placement: placement,
                    busyNote: restoring.contains(row.key) ? "Moving…" : nil, highlight: lifted ? nil : highlight,
                    precomputed: precomputed
                )
            }
            return button(lifted: false)
            .contextMenu {
                ThreadRowMenu(
                    model: model, row: row, retired: retired,
                    peek: { peeking = PeekTarget(key: row.key) },
                    rename: { thread in startRenaming(.thread(row.key, title: thread.title)) },
                    place: { edit in
                        if edit.confirmation == nil { submit(edit) } else { confirming = edit }
                    },
                    restore: restore)
            } preview: {
                // The row lit where it lies, a little inside its warp, its title and marks in their
                // places. The system hides the cell it lifts; the row above draws the card under it
                // meanwhile (`WarpSlice.below`), so the warp stays whole around the lit row.
                button(lifted: true)
                    .frame(width: liftedWidth.width)
                    .padding(.horizontal, -Self.liftInset)
                    .background(Theme.Palette.card)
                    .clipped()
                    .environment(\.colorScheme, colorScheme)
                    .onAppear { liftedRow = row.key }
                    .onDisappear { if liftedRow == row.key { liftedRow = nil } }
            }
            .accessibilityActions {
                if let restore { Button("Move to Active", action: restore) }
                if !retired, row.thread.parent == nil {
                    placementButtons(row, edits: store.placementEdits[row.key] ?? [])
                }
            }
        }
        let bannerLine = syncLine
        return List {
            if !sections.isEmpty, !pulling, SyncBanner.shouldShow(hasRows: true, emptyState: shown.empty), bannerLine.hasVisibleContent {
                // As much page above the line as the first card leaves under it.
                bannerLine
                    .listRowInsets(EdgeInsets(top: WarpSlice.gap, leading: Theme.Metrics.list, bottom: 0, trailing: Theme.Metrics.list))
                    .listRowSeparator(.hidden)
                    .listRowBackground(Color.clear)
            }
            if !store.queuedThreads.isEmpty {
                QueuedThreadsList(model: model)
                    .listRowSeparator(.hidden)
                    .listRowBackground(Color.clear)
            }
            ForEach(shown.recoverableDrafts, id: \.self) { key in
                if let editor = store.composers[key], let owner = store.host(key.host) {
                    DisclosureGroup("Unsent draft · \(owner.name)") {
                        if editor.isUploading { ProgressView("Attaching…") }
                        if let error = editor.uploadError { Text(error).foregroundStyle(Theme.Palette.error) }
                        if !editor.recoveryText.isEmpty {
                            Text(verbatim: editor.recoveryText).textSelection(.enabled)
                            Button("Copy draft", systemImage: "doc.on.doc") { UIPasteboard.general.string = editor.recoveryText }
                        }
                    }
                    .listRowBackground(Color.clear)
                }
            }
            if placement == .retired, shown.retiredCount == 0 {
                ContentUnavailableView("No retired threads", systemImage: "archivebox", description: Text("Threads you retire appear here."))
                    .accessibilityIdentifier("retired-empty")
                    .listRowBackground(Color.clear)
                    .listRowSeparator(.hidden)
            } else if sections.isEmpty, placement != .retired {
                emptyState(shown.empty)
                    .listRowBackground(Color.clear)
                    .listRowSeparator(.hidden)
            }
            ForEach(Array(sections.enumerated()), id: \.element.id) { index, section in
                let collapsed = isCollapsed(section)
                let arranged = shown.arranged[index]
                if focus == .all || !arranged.shown.isEmpty {
                    let refolds = model.foldIdleThreads && unfolded.contains(section.id) && arranged.quiet > SidebarFocus.foldAfter
                    let named = section.warpId != nil
                    let folds = !collapsed && (arranged.folded || refolds)
                    let members = collapsed ? [] : arranged.shown.flatMap(\.members)
                    Section {
                        // Threads in no warp are one plain card, as on the desktop; only a warp has a header.
                        if named {
                            // Only a Mac that lets the phone reorder and rename warps offers the arrange sheet.
                            let arrange: (() -> Void)? = store.host(section.hostId)?.snapshot?.capabilities?.warpEdits == true
                                ? { arranging = WarpArrangement(store: store, hostId: section.hostId, placement: section.placement) }
                                : nil
                            // Only a computer that can start a thread now offers the button.
                            let warp = store.host(section.hostId).flatMap { owner in
                                owner.startsThreads ? owner.warps.first { $0.id == section.warpId } : nil
                            }
                            // The same computers rename a warp from its own menu.
                            let rename: (() -> Void)? = arrange == nil ? nil : section.warpId.map { id in
                                { startRenaming(.warp(host: section.hostId, id: id, name: section.title)) }
                            }
                            WarpHeader(
                                section: section, collapsed: collapsed,
                                hasRowsBelow: !members.isEmpty || folds,
                                selected: model.threadOnScreen,
                                arrange: arrange, rename: rename,
                                start: warp.map { warp in { model.compose(in: warp, on: section.hostId) } },
                                lift: WarpHeader.Lift(width: { liftedWidth.width }, scheme: colorScheme, whole: members.isEmpty && !folds) { open in
                                    if open { liftedWarp = section.id } else if liftedWarp == section.id { liftedWarp = nil }
                                }
                            ) {
                                if focus == .all { toggleCollapsed(section.id) }
                            }
                            .warpSlice(
                                section.color, top: true, bottom: members.isEmpty && !folds,
                                below: members.first?.row.key == liftedRow && liftedRow != nil ? members.count == 1 && !folds : nil)
                        }
                        ForEach(Array(members.enumerated()), id: \.element.row.id) { at, member in
                            let isBottom = at == members.count - 1 && !folds
                            row(member.row, depth: member.depth)
                                .padding(.bottom, named && isBottom ? 3 : 0)
                                .warpSlice(
                                    section.color, top: !named && at == 0, bottom: isBottom,
                                    below: at < members.count - 1 && members[at + 1].row.key == liftedRow ? at + 1 == members.count - 1 && !folds : nil,
                                    above: named && at == 0 && liftedWarp == section.id)
                        }
                        if folds {
                            Button {
                                Haptics.fold(collapsing: !arranged.folded)
                                withAnimation(.snappy(duration: 0.2)) {
                                    if arranged.folded { unfolded.insert(section.id) } else { unfolded.remove(section.id) }
                                }
                            } label: {
                                HStack(spacing: 5) {
                                    Text(!arranged.folded ? "Show fewer" : arranged.quiet == 1 ? "1 quiet thread" : "\(arranged.quiet) quiet threads")
                                    Image(systemName: arranged.folded ? "chevron.down" : "chevron.up").font(.caption2.weight(.semibold))
                                }
                                .font(.footnote)
                                .foregroundStyle(Theme.Palette.muted)
                                .padding(.leading, ThreadRowButton.titleInset)
                                .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .accessibilityIdentifier("fold-\(section.id)")
                            .warpSlice(section.color, top: !named && members.isEmpty, bottom: true)
                        }
                    }
                }
            }
            if placement == .retired, let archive = shown.retired {
                Section {
                    do {
                        let last = archive.hasMore ? nil : archive.groups.last?.rows.last?.id
                        ForEach(archive.groups) { group in
                            Text(group.heading)
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(Theme.Palette.subtle)
                                .padding(.leading, ThreadRowButton.titleInset)
                                .frame(maxWidth: .infinity, minHeight: 28, alignment: .leading)
                                .accessibilityAddTraits(.isHeader)
                                .warpSlice(nil, top: group.id == archive.groups.first?.id, bottom: false)
                            ForEach(group.rows) { retired in
                                row(retired, depth: 0, retired: true)
                                    .warpSlice(nil, top: false, bottom: retired.id == last)
                            }
                        }
                        if archive.hasMore {
                            Button {
                                Haptics.control()
                                retiredLimit += RetiredArchive.page
                            } label: {
                                Text("Load more retired…")
                                    .font(.footnote)
                                    .foregroundStyle(Theme.Palette.muted)
                                    .padding(.leading, ThreadRowButton.titleInset)
                                    .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                                    .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .accessibilityIdentifier("retired-more")
                            .warpSlice(nil, top: false, bottom: true)
                        }
                    }
                }
            }
        }
        .listStyle(.plain)
        .listSectionSpacing(0)
        .scrollContentBackground(.hidden)
        .contentMargins(.top, 0, for: .scrollContent)
        .environment(\.defaultMinListRowHeight, 1)
        .background { FastTouchListConfigurator().frame(width: 0, height: 0) }
        .sensoryFeedback(.selection, trigger: arranging?.id)
        .sheet(item: $arranging) { arrangement in
            ArrangeWarpsSheet(model: model, arrangement: arrangement)
                .presentationDetents([.medium, .large])
        }
        .sheet(item: $peeking) { target in
            // In a split layout the thread beside the list can be peeked: its transcript stays the detail pane's.
            ThreadPeekView(store: model.store, key: target.key, keepsTranscript: target.key == model.threadOnScreen) {
                model.push(.thread(target.key))
            }
                .presentationDetents([.medium, .large])
        }
        .alert(
            renaming?.isWarp == true ? "Rename warp" : "Rename thread",
            isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } }), presenting: renaming
        ) { target in
            TextField(target.isWarp ? "Warp name" : "Title", text: $renameText)
                .accessibilityIdentifier("rename-field")
            Button("Cancel", role: .cancel) { renameFailure = nil }.accessibilityIdentifier("rename-cancel")
            Button("Save") { rename(target) }.accessibilityIdentifier("rename-save")
        } message: { _ in
            if let renameFailure { Text(renameFailure) }
        }
        .confirmationDialog(
            scopePicker?.isStop == true ? "Choose which computer to stop" : "Choose which computer to resume",
            isPresented: Binding(get: { scopePicker != nil }, set: { if !$0 { scopePicker = nil } }), titleVisibility: .visible
        ) {
            if let picker = scopePicker {
                ForEach(picker.hosts) { target in
                    Button(StopAllReport.pickerLabel(host: target, allHosts: store.hosts, pairedHostNames: pairedNames, directHostIds: directHostIds)) {
                        applyScope(isStop: picker.isStop, targets: [target])
                    }
                }
                Button("All computers", role: picker.isStop ? .destructive : nil) {
                    applyScope(isStop: picker.isStop, targets: picker.hosts)
                }
            }
        }
        .alert("Stop all threads?", isPresented: Binding(get: { stopTargets != nil }, set: { if !$0 { stopTargets = nil } }), presenting: stopTargets) { targets in
            Button("Stop all", role: .destructive) {
                stopTargets = nil
                model.runStopOrResumeAll(isStop: true, targets: targets)
            }.accessibilityIdentifier("stop-all-confirm")
            Button("Cancel", role: .cancel) { stopTargets = nil }
        } message: { targets in Text(StopAllReport.confirmation(hosts: targets, allHosts: store.hosts, pairedHostNames: pairedNames, directHostIds: directHostIds)) }
        .alert(confirming?.to == .retired ? "Retire thread?" : "Move to Backlog?",
               isPresented: Binding(get: { confirming != nil }, set: { if !$0 { confirming = nil } }), presenting: confirming) { edit in
            Button("Cancel", role: .cancel) { confirming = nil }.keyboardShortcut(.defaultAction)
            Button(edit.label, role: edit.to == .retired ? .destructive : nil) {
                confirming = nil
                submit(edit)
            }
        } message: { edit in Text(edit.confirmation ?? "") }
        .onChange(of: placement) { moveErrors.removeAll() }
        .refreshable {
            moveErrors.removeAll()
            // The pull's own spinner stands for the sync it starts: it stays until the computers
            // are read, and the sync line stays out meanwhile, so the list moves once, not twice.
            pulling = true
            defer { pulling = false }
            store.resync(host: model.isUnifiedSidebar ? nil : host?.id)
            try? await Task.sleep(for: .milliseconds(300))
            let until = ContinuousClock.now + .seconds(10)
            while ContinuousClock.now < until, shownHosts.contains(where: { store.isSyncing(host: $0.id) }) {
                do { try await Task.sleep(for: .milliseconds(100)) } catch { return }
            }
        }
    }

    @ViewBuilder
    private func placementButtons(_ row: ThreadRow, edits: [PlacementEdit]) -> some View {
        if row.thread.parent == nil, edits.first?.from == row.thread.placement {
            ForEach(edits, id: \.to) { edit in
                Button(edit.label, role: edit.to == .retired ? .destructive : nil) {
                    if edit.confirmation == nil { submit(edit) }
                    else { confirming = edit }
                }
            }
        }
    }

    private func submit(_ edit: PlacementEdit) {
        moveErrors[edit.key] = nil
        Task {
            do { try await model.store.applyPlacement(edit) }
            catch { moveErrors[edit.key] = PlacementEdit.failure(error) }
        }
    }

    /// A retired thread comes back only on a computer that takes moves, is
    /// online, and whose list the phone holds as it is now: what the other
    /// moves ask too.
    private func canRestore(_ row: ThreadRow) -> Bool {
        let store = model.store
        return row.hostOnline && !restoring.contains(row.key) && store.hasCurrentSnapshot(row.hostId)
            && store.host(row.hostId)?.snapshot?.capabilities?.placementEdits == true
    }

    private func restore(_ row: ThreadRow) {
        let key = row.key
        let store = model.store
        moveErrors[key] = nil
        restoring.insert(key)
        Task {
            do { try await store.performAction(host: key.host, .setPlacement(threadId: key.thread, placement: .active)) }
            catch { moveErrors[key] = PlacementEdit.failure(error) }
            restoring.remove(key)
            // The reply can beat the change event; do not keep offering the move on a stale row.
            if store.hasCurrentSnapshot(key.host), store.host(key.host)?.thread(key.thread)?.placement == .retired {
                store.resync(host: key.host)
            }
        }
    }

    private func startRenaming(_ target: RenameTarget) {
        renameFailure = nil
        renameText = target.current
        renaming = target
    }

    /// Sends the typed name. One the computer refuses opens the dialog again
    /// with the name as typed and why, so it can be sent again.
    private func rename(_ target: RenameTarget) {
        let next = renameText.trimmingCharacters(in: .whitespacesAndNewlines)
        renameFailure = nil
        guard !next.isEmpty, next != target.current else { return }
        Task {
            let sent: Bool
            switch target {
            case .thread(let key, _): sent = await model.store.act(host: key.host, .setTitle(threadId: key.thread, title: next))
            case .warp(let host, let id, _): sent = await model.store.act(host: host, .renameWarp(warp: id, name: next))
            }
            guard !sent, renaming == nil else { return }
            renameFailure = "The computer did not rename it. Check the connection and try again."
            renameText = next
            renaming = target
        }
    }

    /// The computers whose warps the phone may arrange, among the ones the list shows.
    private var arrangeableHosts: [HostState] {
        let shown = Set(shownHosts.map(\.id))
        return WarpArrangement.computers(model.store).filter { shown.contains($0.id) }
    }

    private func applyScope(isStop: Bool, targets: [HostState]) {
        scopePicker = nil
        if isStop { stopTargets = targets }
        else { model.runStopOrResumeAll(isStop: false, targets: targets) }
    }

    private func triggerStopOrResume(isStop: Bool, scope: ThreadListStopAllScope) {
        switch scope {
        case .disabled: break
        case .immediate(let targets): applyScope(isStop: isStop, targets: targets)
        case .choose(let hosts): scopePicker = (isStop: isStop, hosts: hosts)
        }
    }

    @ViewBuilder
    private var sidebarOptions: some View {
        let history = model.store.placementUndo
        if !history.moves.isEmpty {
            if let latest = history.latest {
                Button("Undo move of “\(latest.title)”", systemImage: "arrow.uturn.backward") {
                    model.store.undoPlacements([latest])
                }
            }
            Button("Review thread moves", systemImage: "clock.arrow.circlepath") {
                history.review()
                reviewingMoves = history.moves.count > 1
            }
            Divider()
        }
        // Start on the selected computer, not the sleeping desktop that may order the list.
        let arrangeable = arrangeableHosts
        let selected = model.selectedHost?.id
        if let first = arrangeable.first(where: { $0.id == selected }) ?? arrangeable.first {
            Button("Arrange warps…", systemImage: "arrow.up.arrow.down") {
                arranging = WarpArrangement(store: model.store, hostId: first.id, placement: placement)
            }
            .accessibilityIdentifier("arrange-warps-menu")
            Divider()
        }
        let stopScope = ThreadListStopAllScope.resolve(model: model)
        Button("Stop all threads…") { triggerStopOrResume(isStop: true, scope: stopScope) }
            .disabled(stopScope == .disabled || model.stopAllBusy).accessibilityIdentifier("stop-all")
        Button("Resume stopped threads") { triggerStopOrResume(isStop: false, scope: stopScope) }
            .disabled(stopScope == .disabled || model.stopAllBusy).accessibilityIdentifier("resume-all")
        Divider()
        let missing = !model.isUnifiedSidebar && !entries.contains { $0.id == model.orderingHost }
        if entries.count > 1 || missing {
            Picker("Computers", selection: orderingBinding) {
                Text("All computers").tag(ThreadGrouping.allHosts)
                if missing { Text("Saved sidebar").tag(model.orderingHost) }
                ForEach(entries) { entry in
                    Text(ThreadHostAvailability.cleanHostDisplayName(entry.name) ?? "A computer").tag(entry.id)
                }
            }
            .accessibilityIdentifier("sidebar-host")
        }
        Picker("Placement", selection: $placement) {
            Text("Active").tag(Placement.active)
            Text("Backlog").tag(Placement.backlog)
            Text("Retired").tag(Placement.retired)
        }
        .accessibilityIdentifier("sidebar-placement")
    }

    @ViewBuilder
    private func emptyState(_ state: ThreadListEmptyState) -> some View {
        switch state {
        case .syncing:
            ContentUnavailableView("Syncing threads…", systemImage: "arrow.triangle.2.circlepath")
                .accessibilityIdentifier("threads-loading")
        case .connecting:
            ContentUnavailableView("Connecting…", systemImage: "network")
                .accessibilityIdentifier("threads-loading")
        case .unavailable(let retryHostId):
            ContentUnavailableView {
                Label("Threads unavailable", systemImage: "tray")
            } description: {
                Text("Try loading this list again.")
            } actions: {
                Button("Retry") { model.store.resync(host: retryHostId) }.accessibilityIdentifier("threads-retry")
            }
            .accessibilityIdentifier("threads-unavailable")
        case .offline(let retryHostId):
            ContentUnavailableView {
                Label(shownHosts.count > 1 ? "Computers offline" : "Computer offline", systemImage: "wifi.slash")
            } description: {
                Text("Your threads will appear once the connection returns.")
            } actions: {
                Button("Retry") {
                    model.reconnect(hostId: retryHostId)
                    model.store.resync(host: retryHostId)
                }
                .accessibilityIdentifier("threads-retry")
            }
            .accessibilityIdentifier("threads-unavailable")
        case .empty:
            ContentUnavailableView(
                "No threads", systemImage: "tray",
                description: Text(placement == .backlog ? "Threads moved to the backlog appear here." : "Threads you start on your computer appear here.")
            )
            .accessibilityIdentifier("threads-empty")
        }
    }
}

/// Disables UIKit's default 150ms `_UIScrollViewDelayedTouchesBeganGestureRecognizer` holdback on
/// `List`'s backing `UICollectionView` while keeping `canCancelContentTouches = true` so row taps
/// highlight and prewarm on frame 1 (`0 ms`) yet cancel cleanly into a scroll drag.
private struct FastTouchListConfigurator: UIViewRepresentable {
    func makeUIView(context: Context) -> ProbeView {
        let view = ProbeView()
        view.isUserInteractionEnabled = false
        return view
    }

    func updateUIView(_ uiView: ProbeView, context: Context) {
        uiView.configureListScrollViews()
    }

    final class ProbeView: UIView {
        override func didMoveToWindow() {
            super.didMoveToWindow()
            configureListScrollViews()
            DispatchQueue.main.async { [weak self] in
                self?.configureListScrollViews()
            }
        }

        func configureListScrollViews() {
            var root: UIView? = superview
            for _ in 0..<3 {
                guard let next = root?.superview else { break }
                root = next
            }
            guard let searchRoot = root else { return }
            Self.applyFastTouches(in: searchRoot, depth: 0)
        }

        private static func applyFastTouches(in view: UIView, depth: Int) {
            guard depth <= 5 else { return }
            if let scrollView = view as? UIScrollView {
                if scrollView.delaysContentTouches { scrollView.delaysContentTouches = false }
                if !scrollView.canCancelContentTouches { scrollView.canCancelContentTouches = true }
            }
            for sub in view.subviews {
                applyFastTouches(in: sub, depth: depth + 1)
            }
        }
    }
}

/// One row's slice of a card that spans several list rows: the card's ground,
/// its outline, and its rounded end at the first and last row. The system's
/// grouped list has the shape but cannot outline it.
private struct WarpSlice: View {
    let color: Int?
    let top: Bool
    let bottom: Bool
    /// A thread's row follows in this card, and whether it ends the card. Its slice is drawn here
    /// too, under it: a row's menu hides the row's whole cell, and this keeps the card whole there.
    var below: Bool?
    /// The card's name is lifted for its menu: its slice is drawn here, over where it was.
    var above = false
    /// A thread's row at its least, which is what is drawn under the next one.
    @ScaledMetric(relativeTo: .callout) private var rowHeight: CGFloat = 37

    /// The page between two cards.
    static let gap: CGFloat = 12

    var body: some View {
        slice(top: top, bottom: bottom)
            .padding(.top, top ? Self.gap : 0)
            .background(alignment: .top) {
                if above {
                    slice(top: true, bottom: false).frame(height: WarpHeader.height).offset(y: -WarpHeader.height)
                }
            }
            .background {
                if let below {
                    GeometryReader { cell in
                        slice(top: false, bottom: below).frame(height: rowHeight).offset(y: cell.size.height)
                    }
                }
            }
    }

    private func slice(top: Bool, bottom: Bool) -> some View {
        let radius = Theme.Radius.warp
        return UnevenRoundedRectangle(
            topLeadingRadius: top ? radius : 0, bottomLeadingRadius: bottom ? radius : 0,
            bottomTrailingRadius: bottom ? radius : 0, topTrailingRadius: top ? radius : 0, style: .circular
        )
        .fill(Theme.Palette.warpFill(color))
        .overlay { Edge(top: top, bottom: bottom).stroke(Theme.Palette.warpEdge(color), lineWidth: 1) }
        .padding(.horizontal, Theme.Metrics.list)
    }

    private nonisolated struct Edge: Shape {
        let top: Bool
        let bottom: Bool

        func path(in bounds: CGRect) -> Path {
            let radius = Theme.Radius.warp
            let rect = bounds.insetBy(dx: 0.5, dy: 0)
            let start = rect.minY + (top ? 0.5 : 0), end = rect.maxY - (bottom ? 0.5 : 0)
            var path = Path()
            // Down the left side and up the right one, meeting wherever the card ends.
            path.move(to: CGPoint(x: rect.minX, y: top ? start + radius : start))
            if bottom {
                path.addArc(tangent1End: CGPoint(x: rect.minX, y: end), tangent2End: CGPoint(x: rect.maxX, y: end), radius: radius)
                path.addArc(tangent1End: CGPoint(x: rect.maxX, y: end), tangent2End: CGPoint(x: rect.maxX, y: start), radius: radius)
            } else {
                path.addLine(to: CGPoint(x: rect.minX, y: end))
                path.move(to: CGPoint(x: rect.maxX, y: end))
            }
            path.addLine(to: CGPoint(x: rect.maxX, y: top ? start + radius : start))
            if top {
                path.addArc(tangent1End: CGPoint(x: rect.maxX, y: start), tangent2End: CGPoint(x: rect.minX, y: start), radius: radius)
                path.addArc(tangent1End: CGPoint(x: rect.minX, y: start), tangent2End: CGPoint(x: rect.minX, y: end), radius: radius)
            }
            return path
        }
    }
}

private extension View {
    /// Draws a list row as its slice of the card in its warp's colour.
    /// `below` is set where a thread's row follows in the same card: whether that row ends the card.
    /// `above` is set on a card's first row while its name's menu is open.
    func warpSlice(_ color: Int?, top: Bool, bottom: Bool, below: Bool? = nil, above: Bool = false) -> some View {
        listRowInsets(EdgeInsets(top: top ? WarpSlice.gap : 0, leading: Theme.Metrics.list, bottom: 0, trailing: Theme.Metrics.list))
            .listRowBackground(WarpSlice(color: color, top: top, bottom: bottom, below: below, above: above))
            .listRowSeparator(.hidden)
    }
}

/// A warp's name in its colour, how many of its threads work or wait, and a
/// button that starts a thread in it. A tap puts its threads away or back.
private struct WarpHeader: View {
    let section: WarpSection
    let collapsed: Bool
    var hasRowsBelow = true
    let selected: ThreadKey?
    /// Opens the sheet that reorders and renames the Mac's warps.
    let arrange: (() -> Void)?
    /// Asks for the warp's new name.
    let rename: (() -> Void)?
    /// Starts a thread in the warp.
    let start: (() -> Void)?
    /// How the name is lifted for its menu; none for the lifted copy itself.
    var lift: Lift?
    let toggle: () -> Void

    /// Expanded header height (`8 pt` top + `28 pt` line + `0 pt` bottom) so the gap to the first thread matches the card's top padding.
    static let height: CGFloat = 36

    struct Lift {
        let width: () -> CGFloat
        let scheme: ColorScheme
        /// The name is its whole card: no row follows it.
        let whole: Bool
        let changed: (Bool) -> Void
    }

    var body: some View {
        let color = section.color.map(Theme.Palette.warpInk) ?? Theme.Palette.muted
        let counts = WarpActivity(rows: section.rows, selected: selected)
        HStack(spacing: 8) {
            Button(action: toggle) {
                Image(systemName: "chevron.right")
                    .font(.footnote.weight(.semibold))
                    .rotationEffect(.degrees(collapsed ? 0 : 90))
                    .frame(minWidth: 16, minHeight: 28)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel("\(section.title) threads")
            .accessibilityValue(collapsed ? "Collapsed" : "Expanded")
            .accessibilityIdentifier("collapse-\(section.warpId ?? section.id)")
            Text(section.title).font(Theme.Typeface.warpName).lineLimit(1).accessibilityAddTraits(.isHeader)
            Spacer(minLength: 8)
            if collapsed && counts.requests > 0 {
                NeedsBadge(count: counts.requests)
                    .accessibilityHidden(false)
                    .accessibilityLabel(FleetState.needsYou.phrase(counts.requests))
            }
            HStack(spacing: 2) {
                if counts.waiting > 0 {
                    StatusMark(mark: ThreadMark(status: .waiting, unread: false))
                    Text("\(counts.waiting)").accessibilityLabel(FleetState.needsYou.phrase(counts.waiting))
                }
                if counts.working > 0 {
                    StatusMark(mark: ThreadMark(status: .running, unread: false))
                    Text("\(counts.working)").accessibilityLabel(FleetState.working.phrase(counts.working))
                }
            }
            .font(.footnote.monospacedDigit())
            .accessibilityElement(children: .combine)
            if let start {
                Button {
                    Haptics.control()
                    start()
                } label: {
                    Image(systemName: "plus")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(section.color.map(Theme.Palette.warpInkMuted) ?? Theme.Palette.muted)
                        .frame(width: 44, height: 28)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("New thread in \(section.title)")
                .accessibilityIdentifier("new-in-\(section.warpId ?? section.id)")
            }
        }
        .foregroundStyle(color)
        .padding(.leading, 14)
        // The button's target reaches the card's edge; its glyph lines up with the rows' ends.
        .padding(.trailing, start == nil ? 14 : 0)
        .padding(.top, hasRowsBelow ? 8 : 5)
        .padding(.bottom, hasRowsBelow ? 0 : 5)
        .frame(minHeight: hasRowsBelow ? 36 : 38)
        .contentShape(Rectangle())
        .onTapGesture(perform: toggle)
        // A long press offers what the warp can do; a computer that takes none of it shows no menu.
        .contextMenu {
            if lift != nil, let start {
                Button("New thread in \(section.title)…", systemImage: "plus.bubble", action: start)
                    .accessibilityIdentifier("warp-new-\(section.warpId ?? section.id)")
            }
            if let rename {
                Button("Rename warp…", systemImage: "pencil", action: rename)
                    .accessibilityIdentifier("warp-rename-\(section.warpId ?? section.id)")
            }
            if let arrange {
                Button("Arrange warps…", systemImage: "arrow.up.arrow.down", action: arrange)
                    .accessibilityIdentifier("warp-arrange-\(section.warpId ?? section.id)")
            }
        } preview: {
            if let lift { lifted(lift) }
        }
        .accessibilityAction(named: "Rename warp") { rename?() }
        .accessibilityAction(named: "Arrange warps") { arrange?() }
    }

    /// The name lit where it lies for its menu, as a thread's row is. The system hides the cell
    /// it lifts: a name with rows under it has its slice of the card drawn by the first of them
    /// meanwhile, and a name that is its whole card is lifted as that card.
    private func lifted(_ lift: Lift) -> some View {
        var copy = self
        copy.lift = nil
        let card = Theme.shape(Theme.Radius.warp)
        return AnyView(copy)
            .frame(width: lift.width())
            .padding(.horizontal, lift.whole ? 0 : -5)
            .background {
                if lift.whole {
                    card.fill(Theme.Palette.warpFill(section.color))
                        .overlay(card.strokeBorder(Theme.Palette.warpEdge(section.color), lineWidth: 1))
                        .background(Theme.Palette.page)
                } else {
                    Theme.Palette.card
                }
            }
            .clipped()
            .environment(\.colorScheme, lift.scheme)
            .onAppear { lift.changed(true) }
            .onDisappear { lift.changed(false) }
    }
}

struct WarpActivity {
    var waiting = 0, working = 0, requests = 0

    init(rows: [ThreadRow], selected: ThreadKey? = nil) {
        // A collapsed warp skips finished branches unless they contain the selection.
        var path = selected
        var pending: [ThreadKey: Int] = [:]
        for row in rows.reversed() {
            if row.thread.delegation != "finished", row.thread.placement != .retired {
                if row.live && row.thread.status == .running { working += 1 }
                if row.thread.status == .waiting { waiting += 1 }
            }
            let count = row.requestCount + (pending[row.key] ?? 0)
            if let parent = row.resolvedParentKey ?? nil {
                if path == row.key { path = parent }
                else if row.thread.delegation == "finished" { continue }
                if count > 0 { pending[parent, default: 0] += count }
            } else {
                requests += count
            }
        }
    }
}

/// The thread whose latest messages the peek sheet shows.
private struct PeekTarget: Identifiable {
    let key: ThreadKey
    var id: String { "\(key.host)/\(key.thread)" }
}

/// What the list's rename dialog names: a thread, or a warp on its computer.
private enum RenameTarget: Equatable {
    case thread(ThreadKey, title: String)
    case warp(host: String, id: String, name: String)

    var isWarp: Bool {
        if case .warp = self { return true }
        return false
    }

    var current: String {
        switch self {
        case .thread(_, let title): title
        case .warp(_, _, let name): name
        }
    }
}

/// The Chief of Staff in the list's bar: its mark, with a dot while it has
/// something unread. A tap opens its conversation.
private struct ChiefButton: View {
    let unread: Bool
    let open: () -> Void

    var body: some View {
        Button(action: open) {
            DelegateMark()
                .scaleEffect(1.3)
                .frame(width: Theme.Metrics.barButton, height: Theme.Metrics.barButton)
                .riverPilotGlass(Circle(), interactive: true)
                .overlay(alignment: .topTrailing) {
                    if unread { Circle().fill(Theme.Palette.unread).frame(width: 8, height: 8).offset(x: -1, y: 1) }
                }
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Chief of Staff")
        .accessibilityValue(unread ? "unread" : "")
        .accessibilityIdentifier("chief-card")
    }
}

/// Resolves whether Stop All / Resume acts immediately on one host or opens a scope picker.
enum ThreadListStopAllScope: Equatable {
    case disabled, immediate([HostState]), choose([HostState])

    @MainActor
    static func resolve(model: AppModel) -> Self {
        let store = model.store
        let online = store.hosts.filter {
            $0.online && (store.hostConnections[$0.id] ?? model.pairingStatuses[$0.id]?.state ?? store.connection) == .open
        }.sorted { $0.id < $1.id }
        if !model.isUnifiedSidebar { return online.first(where: { $0.id == model.orderingHost }).map { .immediate([$0]) } ?? .disabled }
        if model.knownComputerEntries.count <= 1 { return online.first.map { .immediate([$0]) } ?? .disabled }
        return online.isEmpty ? .disabled : (online.count == 1 ? .immediate(online) : .choose(online))
    }

    @MainActor
    static func execute(
        isStop: Bool, targets: [HostState], store: ThreadStore, pairedNames: [String: String] = [:],
        perHostTimeout: Duration = ThreadStore.stopAllPerHostTimeout
    ) async -> String {
        if targets.count == 1 {
            do {
                return isStop
                    ? StopAllReport.stopped(try await store.stopAll(host: targets[0].id, perHostTimeout: perHostTimeout), hosts: store.hosts, pairedHostNames: pairedNames)
                    : StopAllReport.resumed(try await store.resumeAll(host: targets[0].id, perHostTimeout: perHostTimeout), hosts: store.hosts, pairedHostNames: pairedNames)
            } catch is CancellationError where Task.isCancelled {
                return ""
            } catch {
                let label = ThreadHostAvailability.cleanHostDisplayName(targets[0].name) ?? "The computer"
                return "\(label) did not confirm it: \(ThreadStore.hostFailureReason(error))"
            }
        }
        if isStop {
            let (ok, res) = await store.stopAll(hosts: targets, perHostTimeout: perHostTimeout)
            return StopAllReport.stoppedAll(succeeded: ok, result: res, hosts: store.hosts, pairedHostNames: pairedNames)
        }
        let (ok, res) = await store.resumeAll(hosts: targets, perHostTimeout: perHostTimeout)
        return StopAllReport.resumedAll(succeeded: ok, result: res, hosts: store.hosts, pairedHostNames: pairedNames)
    }
}

/// Never returns `.empty` ("No threads") while the host has no snapshot and is connecting, syncing, or offline.
enum ThreadListEmptyState: Equatable {
    case syncing, connecting, empty
    case unavailable(retryHostId: String?)
    case offline(retryHostId: String?)

    @MainActor
    fileprivate static func effectiveConnection(
        for hostId: String,
        store: ThreadStore,
        pairingStatuses: [String: PairingConnectionStatus]
    ) -> ConnectionState {
        store.hostConnections[hostId] ?? pairingStatuses[hostId]?.state ?? store.connection
    }

    /// Whether `hostId`'s `.connecting` state comes solely from automatic background retries rather
    /// than an initial connect or an explicit user/foreground reconnect. Proxied computers have no
    /// direct slot entry, so once their hub drops from `hostConnections` they fall back to the
    /// aggregate connection and inherit retrying from the active pairing slots.
    @MainActor
    fileprivate static func isBackgroundRetrying(
        for hostId: String?,
        store: ThreadStore,
        pairingStatuses: [String: PairingConnectionStatus]
    ) -> Bool {
        if let hostId {
            if let status = pairingStatuses[hostId] { return status.retrying }
            if store.hostConnections[hostId] != nil { return false }
        }
        let connecting = pairingStatuses.values.filter { $0.state == .connecting }
        if !connecting.isEmpty { return connecting.allSatisfy(\.retrying) }
        return !pairingStatuses.isEmpty && pairingStatuses.values.allSatisfy(\.retrying)
    }

    @MainActor
    static func resolve(
        hosts: [HostState],
        store: ThreadStore,
        pairingStatuses: [String: PairingConnectionStatus] = [:],
        fallbackHostId: String? = nil,
        hasPairings: Bool = false
    ) -> ThreadListEmptyState {
        if hosts.isEmpty {
            let state = fallbackHostId.map {
                effectiveConnection(for: $0, store: store, pairingStatuses: pairingStatuses)
            } ?? store.connection
            let retrying = isBackgroundRetrying(for: fallbackHostId, store: store, pairingStatuses: pairingStatuses)
            if state == .connecting && !retrying { return .connecting }
            if hasPairings { return .offline(retryHostId: fallbackHostId) }
            if case .offline = state { return .offline(retryHostId: fallbackHostId) }
            return .empty
        }
        if hosts.contains(where: { effectiveConnection(for: $0.id, store: store, pairingStatuses: pairingStatuses) == .open && $0.online && $0.error == nil && (store.isSyncing(host: $0.id) || $0.snapshot == nil) }) { return .syncing }
        if hosts.contains(where: { $0.snapshot == nil && $0.error == nil && effectiveConnection(for: $0.id, store: store, pairingStatuses: pairingStatuses) == .connecting && !isBackgroundRetrying(for: $0.id, store: store, pairingStatuses: pairingStatuses) }) { return .connecting }
        let anySnapshot = hosts.contains { $0.snapshot != nil && $0.error == nil }
        let errored = hosts.filter { $0.error != nil }
        if !anySnapshot, !errored.isEmpty { return .unavailable(retryHostId: errored.count == 1 ? errored[0].id : nil) }
        if !anySnapshot { return .offline(retryHostId: hosts.count == 1 ? hosts[0].id : nil) }
        return .empty
    }

    @MainActor
    static func resolve(
        host: HostState?, store: ThreadStore, pairingStatuses: [String: PairingConnectionStatus] = [:],
        fallbackHostId: String? = nil, hasPairings: Bool = false
    ) -> ThreadListEmptyState {
        resolve(hosts: host.map { [$0] } ?? [], store: store, pairingStatuses: pairingStatuses, fallbackHostId: fallbackHostId, hasPairings: hasPairings)
    }
}

/// A concise, prominent sync state indicator from real connection + snapshot state.
struct SyncBanner: View {
    let store: ThreadStore
    let hosts: [HostState]
    var pairingStatuses: [String: PairingConnectionStatus] = [:]
    /// Tries the computers that are offline or failed to sync again.
    var retry: (([HostState]) -> Void)?
    /// Whether syncing and connecting get a line. The Threads list leaves them to its bar's mark.
    var saysBusy = true

    init(store: ThreadStore, hosts: [HostState], pairingStatuses: [String: PairingConnectionStatus] = [:], retry: (([HostState]) -> Void)? = nil) {
        self.store = store; self.hosts = hosts; self.pairingStatuses = pairingStatuses; self.retry = retry
    }
    init(store: ThreadStore, host: HostState?, pairingStatuses: [String: PairingConnectionStatus] = [:]) {
        self.store = store; self.hosts = host.map { [$0] } ?? []; self.pairingStatuses = pairingStatuses
    }

    /// Suppresses the banner when the empty state already displays sync/connect/offline status.
    static func shouldShow(hasRows: Bool, emptyState: ThreadListEmptyState) -> Bool {
        hasRows || emptyState == .empty
    }

    var hasVisibleContent: Bool {
        if !offlineLines.isEmpty { return true }
        let busyShown = isBusy && saysBusy
        return busyShown || (!busyShown && !effectiveTroubledHosts.isEmpty)
    }

    var body: some View {
        // Nothing shows once every computer is up to date.
        let troubled = effectiveTroubledHosts
        let offline = offlineLines
        let busyShown = isBusy && saysBusy
        if !offline.isEmpty {
            // Several computers, some away: each says so on a line of its own, with its own Retry.
            VStack(spacing: 4) {
                ForEach(offline) { host in
                    line(
                        busy: false, glyph: host.name,
                        label: ThreadGrouping.offlineLine(name: host.name, since: host.lastSeen, cached: Self.cached(host), now: Date()),
                        retryId: "sync-retry-\(host.id)", retry: retry.map { retry in { retry([host]) } })
                    .accessibilityIdentifier("sync-offline-\(host.id)")
                }
            }
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("sync-banner")
        } else if busyShown || (!busyShown && !troubled.isEmpty) {
            line(
                busy: busyShown, glyph: troubled.first?.name ?? "", label: syncLabel, retryId: "sync-retry",
                retry: busyShown ? nil : retry.map { retry in { retry(troubled) } })
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier("sync-banner")
        }
    }

    private func line(busy: Bool, glyph: String, label: String, retryId: String, retry: (() -> Void)?) -> some View {
        HStack(spacing: 8) {
            if busy {
                ProgressView().controlSize(.mini)
            } else {
                HostGlyph(name: glyph, online: false)
            }
            Text(label).font(.caption).foregroundStyle(Theme.Palette.muted).lineLimit(1)
            Spacer(minLength: 0)
            if let retry {
                Button {
                    Haptics.control()
                    retry()
                } label: {
                    Text("Retry").font(.caption.weight(.semibold)).foregroundStyle(.primary)
                        .padding(.horizontal, 10).frame(minHeight: 30).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier(retryId)
            }
        }
        // A plain line under the bar, starting where the warps' names do.
        .padding(.leading, 14)
        .frame(minHeight: 30)
    }

    /// The offline computers that each get a line: only among several, once
    /// nothing shown here is syncing or connecting and none failed to sync, which the one
    /// line says first. When `saysBusy` is false (the Thread List's bar ring owns sync),
    /// an online computer refreshing must never hide another offline computer's row.
    var offlineLines: [HostState] {
        let blockedByBusy = saysBusy ? isBusy : !connectingHosts.isEmpty
        guard hosts.count > 1, !blockedByBusy, !hosts.contains(where: { $0.error != nil }) else { return [] }
        return hosts.filter { !$0.online || activeConnection(for: $0) != .open }
    }

    private var effectiveTroubledHosts: [HostState] {
        let connectingIDs = Set(connectingHosts.map(\.id))
        return troubledHosts.filter { !connectingIDs.contains($0.id) }
    }

    /// How many of an offline computer's threads the phone still lists.
    static func cached(_ host: HostState) -> Int {
        guard let snapshot = host.snapshot else { return 0 }
        let own = snapshot.threads.count { $0.placement != .retired }
        return own > 0 ? own : (snapshot.sidebarThreads ?? []).count { $0.host == host.id && $0.thread.placement != .retired }
    }

    var isBusy: Bool { !syncingHosts.isEmpty || !connectingHosts.isEmpty }
    /// The computers a retry would help: each failed to sync, or is offline.
    private var troubledHosts: [HostState] {
        let errored = hosts.filter { $0.error != nil }
        return errored.isEmpty ? hosts.filter { !$0.online || activeConnection(for: $0) != .open } : errored
    }

    private func activeConnection(for host: HostState) -> ConnectionState {
        ThreadListEmptyState.effectiveConnection(for: host.id, store: store, pairingStatuses: pairingStatuses)
    }

    private var syncingHosts: [HostState] {
        hosts.filter {
            activeConnection(for: $0) == .open && $0.online && $0.error == nil
                && ($0.snapshot == nil || store.isSyncing(host: $0.id) || !store.isSynced(host: $0.id))
        }
    }

    private var connectingHosts: [HostState] {
        hosts.filter { !$0.online && $0.error == nil && activeConnection(for: $0) == .connecting && !ThreadListEmptyState.isBackgroundRetrying(for: $0.id, store: store, pairingStatuses: pairingStatuses) }
    }

    var syncLabel: String {
        guard !hosts.isEmpty else { return "" }
        let multi = hosts.count > 1
        let syncing = syncingHosts
        if !syncing.isEmpty {
            if syncing.count > 1 { return "Syncing \(syncing.count) computers…" }
            let name = multi ? ThreadHostAvailability.cleanHostDisplayName(syncing[0].name) : nil
            return name.map { "Syncing \($0)…" } ?? "Syncing…"
        }
        let connecting = connectingHosts
        if !connecting.isEmpty {
            if !multi { return "Connecting…" }
            return connecting.count == 1 ? (ThreadHostAvailability.cleanHostDisplayName(connecting[0].name).map { "Connecting to \($0)…" } ?? "Connecting…") : "Connecting to \(connecting.count) computers…"
        }
        let errored = hosts.filter { $0.error != nil }
        if !errored.isEmpty {
            if !multi { return "Sync error" }
            return errored.count == 1 ? (ThreadHostAvailability.cleanHostDisplayName(errored[0].name).map { "Couldn’t sync \($0)" } ?? "Sync error") : "Sync error on \(errored.count) computers"
        }
        let offline = hosts.filter { !$0.online || activeConnection(for: $0) != .open }
        if !offline.isEmpty {
            if !multi || offline.count == hosts.count { return "Offline" }
            return offline.count == 1 ? (ThreadHostAvailability.cleanHostDisplayName(offline[0].name).map { "\($0) offline" } ?? "1 computer offline") : "\(offline.count) computers offline"
        }
        return "Up to date"
    }
}
