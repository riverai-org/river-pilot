import RiverPilotKit
import SwiftUI

/// The shell: four tabs, each its own navigation stack, under one tab bar
/// the app draws itself, with New thread beside it.
/// The system's tab bar is hidden, so a pushed thread has the whole screen.
struct RootView: View {
    @Bindable var model: AppModel
    @AppStorage(Appearance.key) private var appearance = Appearance.automatic
    @AppStorage(PaletteID.key) private var palette = PaletteID.standard
    @AppStorage(Theme.pureBlackKey) private var pureBlack = false
    @Environment(SampleMode.self) private var sample: SampleMode?
    @State private var fold = FoldState()
    @State private var window = WindowMetrics(total: 0, leading: 0)
    /// The window is wide and nothing was there to open beside the list yet.
    @State private var awaitsUnfold = false
    @State private var showingNeeds = false
    @State private var sheetDraftID = UUID()
    @State private var visitedTabs: Set<AppTab> = [.threads]

    var body: some View {
        Group {
            if model.connects {
                shell
                    // While another River Pilot is still paired, a link's progress and failure show here.
                    .safeAreaInset(edge: .top, spacing: 0) {
                        if model.pairingState != .idle {
                            PairingBanner(model: model)
                        }
                    }
            } else {
                NavigationStack {
                    PairingView(model: model, page: sample?.pairing == true ? .computer : nil, fromSample: sample?.pairing == true)
                        .reportsScreen(.pairing, to: model)
                }
            }
        }
        .font(Theme.Typeface.body)
        .environment(\.palette, palette)
        .environment(\.pureBlack, pureBlack)
        .onChange(of: pureBlack) { wear() }
        .onAppear { wear() }
        .onChange(of: palette) { wear() }
        .onChange(of: appearance) { wear() }
        .onChange(of: model.connects) { wear() }
        .alert(
            model.offeredLink?.confirmationTitle ?? "Pair with this River Pilot?",
            isPresented: Binding(get: { model.offeredLink != nil }, set: { if !$0 { model.offeredLink = nil } }),
            presenting: model.offeredLink
        ) { link in
            // The link this alert presents: SwiftUI ignores a change after presentation.
            Button("Pair") { model.acceptOfferedLink(link) }
            Button("Cancel", role: .cancel) { model.offeredLink = nil }
        } message: { link in
            Text(
                "This phone will connect to \(link.destination) and send it what you type. Pair only with a code you just made in River Pilot’s Settings → Phones on your own computer."
            )
        }
    }

    private var twoPane: Bool { SplitLogic.mode(width: window.total) == .twoPane }

    /// The thread open on Threads, under whatever it pushed.
    private var openThread: ThreadKey? {
        if case .thread(let key)? = model.path(.threads).first { return key }
        return nil
    }

    private var shell: some View {
        let twoPane = twoPane
        return SplitLayout(
            fold: fold, twoPane: twoPane, total: window.total, leadingInset: window.leading, defaults: model.defaults
        ) {
            tabs(twoPane: twoPane)
        } detail: {
            detailPane(model.selectedTab)
        }
        // Past the front camera or a corner the safe area does not clear.
        // A navigation stack does not pass safe-area padding on to its pages, so the root bar reads this.
        .environment(\.topBarClearance, fold.topClearance)
        .onGeometryChange(for: WindowMetrics.self) { proxy in
            WindowMetrics(
                total: proxy.size.width + proxy.safeAreaInsets.leading + proxy.safeAreaInsets.trailing,
                leading: proxy.safeAreaInsets.leading)
        } action: { window = $0 }
        .background { FoldReader(fold: fold).ignoresSafeArea().accessibilityHidden(true) }
        .background { PlacementUndoShortcut(store: model.store) }
        .onAppear { fold.loadWidth(model.defaults) }
        .onChange(of: twoPane, initial: true) { _, wide in
            if wide { unfold() } else { awaitsUnfold = false }
        }
        // The Chief of Staff, or the thread last open, arriving after the window grew wide.
        .onChange(of: model.chief) { if twoPane, awaitsUnfold { unfold() } }
        .onChange(of: openThread) { _, key in
            if let key { model.defaults.set(SplitLogic.encode(key), forKey: SplitLogic.lastThreadKey) }
        }
        .onChange(of: ShownPath(tab: model.selectedTab, routes: model.path(model.selectedTab))) { old, new in
            guard twoPane, old.tab == new.tab else { return }
            if !new.routes.isEmpty { awaitsUnfold = false }
            // A row of the list opens its page in place of the one beside it.
            let listEdge = window.leading + SplitLogic.clamp(fold.listWidth, total: window.total - window.leading)
            if let routes = SplitLogic.replacing(old: old.routes, new: new.routes, fromList: fold.lastTouchX <= listEdge) {
                model.paths[new.tab] = routes
            }
        }
        .tracksNeeds(model.store)
        .sheet(isPresented: $showingNeeds) {
            NeedsInboxView(store: model.store, showing: model.threadOnScreen) { key in
                let shown = model.selectedTab == .threads && model.threadOnScreen == key
                model.selectedTab = .threads
                if twoPane {
                    model.open(host: key.host, thread: key.thread)
                } else if !shown {
                    model.push(.thread(key))
                }
            }
            .reportsScreen(.needs, to: model)
        }
        .onChange(of: model.composing) { _, open in
            if open {
                let next = UUID()
                sheetDraftID = next
                model.activeSheetDraftID = next
            } else {
                model.activeSheetDraftID = nil
            }
        }
        .sheet(isPresented: $model.composing) {
            NavigationStack {
                NewMessageView(model: model, draftID: sheetDraftID, warp: model.composingWarp, host: model.composingHost)
                    .reportsScreen(.newThread, to: model)
            }
        }
        .sheet(isPresented: $model.showingSettings) { SettingsView(model: model).reportsScreen(.settings, to: model) }
        .sheet(isPresented: $model.showingAddComputer, onDismiss: { model.closeAddComputer() }) {
            NavigationStack {
                PairingView(model: model, adding: true, targetHostName: model.pairingTarget?.hostName)
                    .reportsScreen(.pairing, to: model)
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button("Cancel") { model.closeAddComputer() }
                        }
                    }
            }
        }
        .sheet(isPresented: $model.showingOffline) {
            OfflineSheet(model: model).presentationDetents([.medium])
        }
        // A new store, when another River Pilot pairs, follows anew, into its own dashboard.
        .task(id: ObjectIdentifier(model.store)) { await model.dashboard.follow(store: model.store) }
    }

    /// The four tabs under the dock, hosted in a lazy `ZStack` rather than `TabView` so
    /// `UITabBarController` never injects a hidden top floating-tab-bar safe-area inset on
    /// `UIDeviceFamily = [1, 2]` / Closed iPhone Duo, while keeping visited tabs' scroll state alive.
    private func tabs(twoPane: Bool) -> some View {
        ZStack {
            ForEach(AppTab.allCases) { tab in
                let isSelected = model.selectedTab == tab
                if isSelected || visitedTabs.contains(tab) {
                    NavigationStack(path: twoPane ? .constant([]) : path(tab)) {
                        root(tab)
                            .navigationDestination(for: Route.self) { route in
                                destination(route)
                            }
                    }
                    .environment(\.isTabActive, isSelected)
                    .opacity(isSelected ? 1 : 0)
                    .allowsHitTesting(isSelected)
                    .accessibilityHidden(!isSelected)
                    .zIndex(isSelected ? 1 : 0)
                }
            }
        }
        .onChange(of: model.selectedTab, initial: true) { _, selected in
            visitedTabs.insert(selected)
        }
        .overlay(alignment: .bottom) {
            TabDockOverlay(model: model, fold: fold, twoPane: twoPane) { showingNeeds = true }
        }
    }

    /// The pane beside the list: the tab's first pushed page as the root of
    /// its own stack, and the rest of the tab's path on that stack.
    @ViewBuilder
    private func detailPane(_ tab: AppTab) -> some View {
        if let first = model.path(tab).first {
            NavigationStack(
                path: Binding(
                    get: { Array(model.path(tab).dropFirst()) },
                    set: { rest in
                        guard let head = model.path(tab).first else { return }
                        model.paths[tab] = [head] + rest
                    })
            ) {
                destination(first)
                    .environment(\.inSplitDetail, true)
                    .navigationDestination(for: Route.self) { destination($0) }
            }
            // Another page beside the list is another stack, not a push on this one.
            .id(ShownPath(tab: tab, routes: [first]))
        } else {
            SplitPlaceholder(tab: tab) { model.compose() }
        }
    }

    /// The window grew wide with nothing open on Threads: the thread last
    /// open shows beside the list, else the Chief of Staff, else the empty
    /// pane until one of them arrives.
    private func unfold() {
        guard model.path(.threads).isEmpty else { return awaitsUnfold = false }
        let store = model.store
        let target = SplitLogic.unfoldTarget(
            lastActive: SplitLogic.decode(model.defaults.string(forKey: SplitLogic.lastThreadKey)), chief: model.chief
        ) { store.host($0.host)?.thread($0.thread) != nil }
        awaitsUnfold = target == nil
        if let target { model.paths[.threads] = [.thread(target)] }
    }

    private func path(_ tab: AppTab) -> Binding<[Route]> {
        Binding(get: { model.path(tab) }, set: { model.paths[tab] = $0 })
    }

    @ViewBuilder
    private func root(_ tab: AppTab) -> some View {
        switch tab {
        case .threads: ThreadListView(model: model).reportsScreen(.threads, to: model)
        case .docs: DocsView(model: model).reportsScreen(.docs, to: model)
        case .pullRequests: PullRequestsView(model: model).reportsScreen(.pullRequests, to: model)
        case .search: SearchView(model: model).reportsScreen(.search, to: model)
        }
    }

    @ViewBuilder
    private func destination(_ route: Route) -> some View {
        switch route {
        case .thread(let key):
            ThreadView(model: model, key: key).reportsScreen(.thread, to: model)
        case .newThread(let draft):
            NewMessageView(model: model, draftID: draft.draftID, warp: draft.warp, host: draft.host)
                .reportsScreen(.newThread, to: model)
        case .docs(let hostId):
            DocsView(model: model, hostId: hostId).reportsScreen(.docs, to: model)
        case .plan(let hostId, let id):
            PlanDetailView(model: model, hostId: hostId, planId: id).reportsScreen(.plan, to: model)
        case .brief(let hostId, let id):
            BriefDetailView(model: model, hostId: hostId, briefId: id).reportsScreen(.brief, to: model)
        }
    }
}

/// The window's whole width, safe areas included, and its leading safe area.
nonisolated struct WindowMetrics: Equatable, Sendable {
    var total: CGFloat
    var leading: CGFloat
}

/// A tab and what it has pushed.
struct ShownPath: Hashable {
    let tab: AppTab
    let routes: [Route]
}

/// Hosts the floating tab dock so keyboard visibility updates only invalidate the dock overlay.
struct TabDockOverlay: View {
    let model: AppModel
    let fold: FoldState
    let twoPane: Bool
    let openNeeds: () -> Void

    static func shouldShow(twoPane: Bool, pathEmpty: Bool, keyboardCoversBottom: Bool) -> Bool {
        (twoPane || pathEmpty) && !keyboardCoversBottom
    }

    var body: some View {
        let pathEmpty = model.path(model.selectedTab).isEmpty
        Group {
            // The keyboard takes the dock's place. In two panes the dock stays with the list, clear of the seam.
            if Self.shouldShow(twoPane: twoPane, pathEmpty: pathEmpty, keyboardCoversBottom: fold.keyboardCoversBottom) {
                TabDock(model: model, openNeeds: openNeeds)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .animation(.snappy(duration: 0.25), value: pathEmpty)
    }
}

/// The tab bar: a glass capsule of icons, 64 by 44 pt a tab, and New
/// message as a round button in the same glass beside it.
struct TabDock: View {
    @Bindable var model: AppModel
    /// Opens the Needs you inbox; its button shows over the dock on Threads while anything waits.
    var openNeeds: (() -> Void)?

    var body: some View {
        VStack(spacing: 8) {
            if let openNeeds, model.selectedTab == .threads {
                NeedsInboxButton(store: model.store, open: openNeeds)
            }
            bar
        }
    }

    private var bar: some View {
        // The same count the inbox's pill shows, so the two never disagree.
        let waiting = max(NeedsYou.count(model: model), NeedsInboxView.needsCount(store: model.store))
        return HStack(spacing: 10) {
            HStack(spacing: 4) {
                ForEach(AppTab.allCases) { tab in
                    let selected = model.selectedTab == tab
                    Button {
                        if selected { model.paths[tab] = [] } else { model.selectedTab = tab }
                    } label: {
                        Image(systemName: tab.symbol(selected: selected))
                            .font(.system(size: 18, weight: .semibold))
                            .foregroundStyle(selected ? Color.primary : Color.primary.opacity(0.55))
                            .frame(width: 52, height: 44)
                            .background {
                                if selected { Capsule().fill(Color.primary.opacity(0.1)) }
                            }
                            .overlay(alignment: .topTrailing) {
                                if tab == .docs, model.briefMarks.unreadCount > 0 {
                                    Circle().fill(Theme.Palette.unread).frame(width: 8, height: 8)
                                        .offset(x: -14, y: 8)
                                        .accessibilityHidden(true)
                                }
                                if tab == .threads, waiting > 0 {
                                    Text("\(waiting)")
                                        .font(.caption2.weight(.bold))
                                        .monospacedDigit()
                                        .foregroundStyle(Theme.Palette.needsYouInk)
                                        .padding(.horizontal, 5)
                                        .frame(minWidth: 18, minHeight: 18)
                                        .background(Theme.Palette.needsYou, in: Capsule())
                                        .offset(x: -12, y: 3)
                                }
                            }
                            .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(tab.title)
                    .accessibilityValue(tab == .threads && waiting > 0 ? "\(waiting) need you" : "")
                    .accessibilityAddTraits(selected ? .isSelected : [])
                    .accessibilityIdentifier("tab-\(tab.rawValue)")
                }
            }
            .padding(5)
            .riverPilotGlass(Capsule(), interactive: true)
            Button {
                model.compose()
            } label: {
                Image(systemName: "plus")
                    .font(.system(size: 21, weight: .semibold))
                    .foregroundStyle(.primary)
                    .frame(width: 54, height: 54)
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .riverPilotGlass(Circle(), interactive: true)
            .accessibilityLabel("New thread")
            .accessibilityIdentifier("new-message")
        }
        .padding(.bottom, 4)
        .frame(height: Theme.Metrics.dockHeight)
    }
}

/// The way into the Needs you inbox: how many requests wait, on every
/// computer. It reads the count itself, so a change draws the dock alone.
private struct NeedsInboxButton: View {
    let store: ThreadStore
    let open: () -> Void
    @AppStorage(Theme.showNeedsYouKey) private var shown = true

    var body: some View {
        let count = shown ? NeedsInboxView.needsCount(store: store) : 0
        if count > 0 {
            Button(action: open) {
                HStack(spacing: 7) {
                    Circle().fill(Theme.Palette.needsYou).frame(width: 8, height: 8)
                    Text(count == 1 ? "1 needs you" : "\(count) need you")
                        .font(.footnote.weight(.semibold))
                        .monospacedDigit()
                        .foregroundStyle(.primary)
                    Image(systemName: "chevron.up")
                        .font(.caption2.weight(.bold))
                        .foregroundStyle(Theme.Palette.muted)
                }
                .padding(.horizontal, 14)
                .frame(height: 36)
                .contentShape(Capsule())
            }
            .buttonStyle(.plain)
            .riverPilotGlass(Capsule(), interactive: true)
            .accessibilityLabel("Needs you")
            .accessibilityValue("\(count)")
            .accessibilityIdentifier("needs-inbox-open")
        }
    }
}

/// The Threads tab's badge, as the desktop counts it on its Chief of Staff:
/// the threads that wait on the user, the Chief of Staff's alerts among them.
enum NeedsYou {
    @MainActor
    static func count(model: AppModel) -> Int {
        Fleet.waitingThreadCount(hosts: model.store.hosts)
    }
}

/// What every root page shares: the Mac it shows on the left of the bar,
/// the page's name in the bar once its headline scrolls away, the page's own
/// control on the right, and the page's ground.
///
/// The bar is drawn here rather than by the navigation bar: the system bar
/// holds its buttons at 44 pt, and its menu animation cut off a smaller
/// button drawn inside it.
struct RootChrome<Trailing: View>: ViewModifier {
    let model: AppModel
    let title: String
    let scrolled: Bool
    let trailing: Trailing
    var fadeHeight: CGFloat = 130
    var margin = Theme.Metrics.margin
    @Environment(SampleMode.self) private var sample: SampleMode?
    @Environment(\.topBarClearance) private var topBarClearance

    func body(content: Content) -> some View {
        content
            // The page runs under the tab bar and fades toward the screen's foot, as the transcript does under the message box.
            .fadesTowardFoot(height: fadeHeight)
            .background(Theme.Palette.page)
            .navigationTitle(title)
            .toolbar(.hidden, for: .navigationBar)
            .safeAreaInset(edge: .top, spacing: 0) {
                ZStack {
                    Text(title)
                        .font(.headline)
                        .opacity(scrolled ? 1 : 0)
                        .accessibilityHidden(!scrolled)
                        .accessibilityAddTraits(.isHeader)
                    HStack {
                        HostButton(model: model, compact: scrolled)
                        Spacer(minLength: 0)
                        if let sample, sample.model === model, !sample.capturing { LeaveSampleButton(sample: sample) }
                        trailing
                    }
                }
                .padding(.horizontal, margin)
                .frame(height: 52)
                .padding(.top, topBarClearance)
                .frame(maxWidth: .infinity)
            }
            .animation(.easeOut(duration: 0.15), value: scrolled)
    }
}

/// The way out of the sample computer, on every root page: back to the
/// welcome, or to the user's own computers.
struct LeaveSampleButton: View {
    let sample: SampleMode

    var body: some View {
        Button { sample.leave() } label: {
            Text("Exit sample")
                .font(.footnote.weight(.semibold))
                .foregroundStyle(.primary)
                .padding(.horizontal, 14)
                .frame(height: Theme.Metrics.barButton)
                .background(Capsule().fill(Theme.Palette.card))
                .overlay(Capsule().stroke(Theme.Palette.border, lineWidth: 0.5))
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("leave-sample")
    }
}

/// A round button at a root page's top, the size of the Mac's mark.
struct BarButtonLabel: View {
    let systemImage: String

    var body: some View {
        Image(systemName: systemImage)
            .font(.body.weight(.medium))
            .foregroundStyle(.primary)
            .frame(width: Theme.Metrics.barButton, height: Theme.Metrics.barButton)
            .riverPilotGlass(Circle(), interactive: true)
            .contentShape(Circle())
    }
}

extension View {
    func rootChrome(model: AppModel, title: String, scrolled: Bool) -> some View {
        modifier(RootChrome(model: model, title: title, scrolled: scrolled, trailing: EmptyView()))
    }

    func rootChrome(model: AppModel, title: String, scrolled: Bool, fadeHeight: CGFloat = 130, margin: CGFloat = Theme.Metrics.margin,
                    @ViewBuilder trailing: () -> some View) -> some View {
        modifier(RootChrome(model: model, title: title, scrolled: scrolled, trailing: trailing(), fadeHeight: fadeHeight, margin: margin))
    }

    /// Reports whether the page has scrolled past its headline.
    func onScrolledPastHeader(_ scrolled: Binding<Bool>) -> some View {
        onScrollGeometryChange(for: Bool.self) { $0.contentOffset.y + $0.contentInsets.top > 96 } action: { _, value in
            scrolled.wrappedValue = value
        }
    }
}

/// The Mac the page shows, with the app's mark and a dot for its
/// connection: it opens Settings, or, through a sustained outage, turns
/// the dot red and opens what to check.
struct HostButton: View {
    let model: AppModel
    /// Once the page's headline scrolls away and its name takes the bar's
    /// centre, only the mark and its dot stay.
    var compact = false
    @State private var notice = ConnectionNotice()

    private var host: HostState? { model.selectedHost }
    var isShowingAllComputers: Bool { model.isShowingAllComputers }

    var selectedId: String? {
        if isShowingAllComputers { return nil }
        return host?.id
            ?? (!ThreadGrouping.isAllHosts(model.orderingHost) && model.isDirectlyPaired(model.orderingHost) ? model.orderingHost : nil)
            ?? model.pairings.first?.hostId
    }

    var displayName: String {
        if isShowingAllComputers { return "All computers" }
        return ThreadHostAvailability.cleanHostDisplayName(host?.name)
            ?? ThreadHostAvailability.cleanHostDisplayName(selectedId.flatMap { model.pairing(for: $0)?.hostName })
            ?? "River Pilot"
    }

    /// Open and either synced or actively syncing, so a long snapshot stays Syncing past 8s
    /// while genuinely unreachable or errored hosts still flip to Offline.
    static func isHostReachable(_ host: HostState, store: ThreadStore) -> Bool {
        store.connectionState(for: host.id) == .open
            && host.online && host.error == nil
            && (host.syncGeneration > 0 || store.isSyncing(host: host.id))
    }

    static func isHostConnected(_ host: HostState, store: ThreadStore) -> Bool {
        store.connectionState(for: host.id) == .open
            && host.online && host.error == nil
            && host.syncGeneration > 0 && !store.isSyncing(host: host.id)
    }

    var available: Bool {
        isShowingAllComputers
            ? model.store.hosts.contains { Self.isHostReachable($0, store: model.store) }
            : (host.map { Self.isHostReachable($0, store: model.store) } ?? false)
    }
    var isConnected: Bool {
        isShowingAllComputers
            ? model.store.hosts.contains { Self.isHostConnected($0, store: model.store) }
            : (host.map { Self.isHostConnected($0, store: model.store) } ?? false)
    }
    var isSyncing: Bool { !isConnected && available }
    /// Any computer the list shows is syncing or connecting, as the list's own line had it.
    /// The same computers the list reads: a paired one that has not announced itself yet is
    /// among them, so one still connecting for the first time turns the ring too.
    var busy: Bool {
        let entries = model.knownComputerEntries
        let hosts = model.isUnifiedSidebar ? entries : entries.filter { $0.id == model.orderingHost }
        return SyncBanner(store: model.store, hosts: hosts, pairingStatuses: model.pairingStatuses).isBusy
    }

    var body: some View {
        Group {
            if available {
                button(offline: false)
            } else {
                TimelineView(.periodic(from: .now, by: 1)) { context in
                    button(offline: notice.isVisible(at: context.date))
                }
            }
        }
        .onChange(of: selectedId) { _, _ in
            notice = ConnectionNotice()
            notice.update(available: available, at: Date())
        }
        .onChange(of: available, initial: true) { _, value in
            notice.update(available: value, at: Date())
        }
    }

    @ViewBuilder
    private func button(offline: Bool) -> some View {
        let entries = model.knownComputerEntries
        let switchesComputers = entries.count > 1 && !offline
        let label = HStack(spacing: 8) {
            BrandMark()
                .foregroundStyle(Theme.Palette.page)
                .padding(8)
                .frame(width: 34, height: 34)
                .background(Circle().fill(Theme.Palette.accent))
                // While a computer is being read or reached, a ring turns around the mark: the
                // bar says so itself, and the list keeps its place. Always mounted at fixed bounds so
                // toggling `busy` never changes `HostButton`'s view identity or `UIGlassEffect` bounds.
                .background { SyncRing(active: busy).padding(-3.5) }
                .overlay(alignment: .bottomTrailing) {
                    // The connection's state, ringed in the page's colour so it sits apart from the mark.
                    Circle()
                        .fill(offline ? Theme.Palette.error : isConnected ? Theme.Palette.success : Theme.Palette.subtle)
                        .frame(width: 9, height: 9)
                        .padding(2)
                        .background(Circle().fill(Theme.Palette.page))
                        .offset(x: 1, y: 1)
                }
            if !compact {
                // An outage shows in the dot alone; the name and chevron stay as they are.
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(displayName)
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                    Image(systemName: switchesComputers ? "chevron.up.chevron.down" : "chevron.right")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(Theme.Palette.muted)
                }
            }
        }
        // Glass like the bar's other buttons, so the name reads over rows that scroll under it.
        .padding(.leading, 5)
        .padding(.trailing, compact ? 5 : 14)
        .frame(height: Theme.Metrics.barButton)
        .riverPilotGlass(Capsule(), interactive: true)
        .contentShape(Capsule())

        let a11yLabel = busy
            ? (offline ? "Connecting. Connection settings" : "Syncing. Settings")
            : offline ? "Offline. Connection settings"
            : isSyncing ? "Syncing. Settings"
            : switchesComputers ? "Switch computer or open Settings" : "Settings"

        if switchesComputers {
            Menu {
                Section("Show threads from") {
                    Button {
                        Haptics.control()
                        model.chooseOrderingHost(ThreadGrouping.allHosts)
                    } label: {
                        if model.isUnifiedSidebar {
                            Label("All computers", systemImage: "checkmark")
                        } else {
                            Text("All computers")
                        }
                    }
                    .accessibilityIdentifier("host-switch-all")
                    ForEach(entries) { entry in
                        let name = ThreadHostAvailability.cleanHostDisplayName(entry.name) ?? "A computer"
                        let selected = !model.isUnifiedSidebar && model.orderingHost == entry.id
                        Button {
                            Haptics.control()
                            model.chooseOrderingHost(entry.id)
                        } label: {
                            if selected {
                                Label(name, systemImage: "checkmark")
                            } else {
                                Text(name)
                            }
                        }
                        .accessibilityIdentifier("host-switch-\(entry.id)")
                    }
                }
                Divider()
                Button {
                    model.showingSettings = true
                } label: {
                    Label("Settings…", systemImage: "gearshape")
                }
                .accessibilityIdentifier("host-open-settings")
            } label: {
                label
            }
            .menuOrder(.fixed)
            .buttonStyle(.plain)
            .accessibilityLabel(a11yLabel)
            .accessibilityValue(displayName)
            .accessibilityIdentifier("settings")
        } else {
            Button {
                if offline { model.showingOffline = true } else { model.showingSettings = true }
            } label: {
                label
            }
            .buttonStyle(.plain)
            .accessibilityLabel(a11yLabel)
            .accessibilityValue(displayName)
            .accessibilityIdentifier("settings")
        }
    }
}

/// A pairing attempt's progress or failure, over the screens of a River Pilot
/// that stays paired until the new one welcomes this phone.
private struct PairingBanner: View {
    let model: AppModel

    var body: some View {
        switch model.pairingState {
        case .idle:
            EmptyView()
        case .pairing(let name, let offline):
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    ProgressView()
                    Text("Pairing with \(name)…")
                    Spacer()
                    Button("Cancel") { model.cancelPairing() }
                }
                if let offline {
                    PairingOffline(reason: offline)
                }
            }
            .padding(10)
            .background(.regularMaterial)
            .accessibilityIdentifier("pairing-banner")
        case .awaitingApproval(let name, let digits):
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Confirm on \(name). It should show")
                    Text(PairingDigits.shown(digits))
                        .font(.system(.title2, design: .monospaced).weight(.semibold))
                        .accessibilityLabel(PairingDigits.spoken(digits))
                        .accessibilityIdentifier("pairing-digits")
                }
                Spacer()
                Button("Cancel") { model.cancelPairing() }
            }
            .padding(10)
            .background(.regularMaterial)
            .accessibilityIdentifier("pairing-banner")
        case .failed(let reason):
            HStack(alignment: .top) {
                Label(reason, systemImage: "xmark.octagon").foregroundStyle(.red)
                Spacer()
                Button("OK") { model.dismissPairingFailure() }
            }
            .padding(10)
            .background(.regularMaterial)
            .accessibilityIdentifier("pairing-banner")
        }
    }
}

/// One stretch of the header's bar and its line in the key.
struct BarPart: Identifiable {
    let id: String
    let count: Int
    let color: Color
    let phrase: String

    init(_ state: FleetState, _ count: Int) {
        id = "\(state)"
        self.count = count
        color = state.color
        phrase = state.phrase(count)
    }

    init(id: String, count: Int, color: Color, phrase: String) {
        self.id = id
        self.count = count
        self.color = color
        self.phrase = phrase
    }

    /// Every thread in `count`, in the bar's order; the key has the same lines.
    static func threads(_ count: FleetCount) -> [BarPart] {
        FleetState.allCases.map { BarPart($0, count[$0]) }.filter { $0.count > 0 }
    }
}

/// A root page's header under the bar: the page's name, a headline that
/// answers the page's question, one thin bar of everything the page holds,
/// and its key.
struct RootHeader: View {
    let label: String
    let headline: String
    var needsYou = false
    var bar: [BarPart] = []
    var key: [BarPart] = []
    var note: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(label)
                .font(Theme.Typeface.label)
                .textCase(.uppercase)
                .tracking(1.4)
                .foregroundStyle(Theme.Palette.muted)
                .padding(.bottom, 6)
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                if needsYou {
                    StatusMark(mark: ThreadMark(status: .waiting, unread: false))
                        .scaleEffect(1.3)
                        .alignmentGuide(.firstTextBaseline) { $0[VerticalAlignment.center] + 9 }
                }
                Text(headline)
                    .font(Theme.Typeface.headline)
                    .foregroundStyle(.primary)
                    .accessibilityAddTraits(.isHeader)
            }
            if !bar.isEmpty {
                FleetBar(parts: bar)
                    .padding(.top, 12)
                    .padding(.bottom, 10)
            }
            if !key.isEmpty {
                FlowLayout(spacing: 14, lineSpacing: 5) { keyItems }
                .font(.footnote)
                .foregroundStyle(Theme.Palette.muted)
            } else if let note {
                Text(note).font(.subheadline).foregroundStyle(Theme.Palette.muted).padding(.top, 4)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.top, 8)
        .padding(.bottom, 22)
        .accessibilityElement(children: .combine)
    }

    private var keyItems: some View {
        ForEach(key) { part in
            HStack(spacing: 6) {
                RoundedRectangle(cornerRadius: 2).fill(part.color).frame(width: 7, height: 7)
                Text(part.phrase).fixedSize()
            }
        }
    }
}

/// Everything a page holds on one thin bar, each part as wide as its count.
struct FleetBar: View {
    let parts: [BarPart]

    var body: some View {
        GeometryReader { proxy in
            let shown = parts.filter { $0.count > 0 }
            let total = CGFloat(shown.reduce(0) { $0 + $1.count })
            let gaps = CGFloat(max(shown.count - 1, 0)) * 3
            HStack(spacing: 3) {
                ForEach(shown) { part in
                    Capsule()
                        .fill(part.color)
                        .frame(width: max(4, (proxy.size.width - gaps) * CGFloat(part.count) / max(total, 1)))
                }
            }
        }
        .frame(height: 6)
        .accessibilityHidden(true)
    }
}

/// A section's name, small and spaced, with its count or a link.
struct SectionLabel: View {
    let title: String
    var detail: String?
    var action: (title: String, perform: () -> Void)?

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            Text(title)
                .font(Theme.Typeface.label)
                .textCase(.uppercase)
                .tracking(1.3)
                .foregroundStyle(Theme.Palette.muted)
                .accessibilityAddTraits(.isHeader)
            Spacer()
            if let action {
                Button {
                    action.perform()
                } label: {
                    HStack(spacing: 2) {
                        Text(action.title)
                        Image(systemName: "chevron.right").font(.caption2.weight(.semibold))
                    }
                    .font(.footnote)
                    .foregroundStyle(Theme.Palette.muted)
                }
                .buttonStyle(.plain)
            } else if let detail {
                Text(detail).font(.footnote).foregroundStyle(Theme.Palette.subtle).monospacedDigit()
            }
        }
        .padding(.horizontal, 2)
        .padding(.bottom, 10)
    }
}

/// What the app looks like, set in Settings.
extension RootView {
    /// The welcome and pairing pages are navy in either appearance.
    private var scheme: ColorScheme? { model.connects ? appearance.colorScheme : .dark }

    /// Puts the theme and light or dark on every window together, so sheets
    /// and UIKit's own views wear them as the screens under them do. SwiftUI's
    /// `preferredColorScheme` is not used: an open sheet keeps the one it was shown with.
    private func wear() { Theme.wear(palette, pureBlack: pureBlack, scheme: scheme) }
}

enum Appearance: String, CaseIterable, Identifiable {
    case automatic, light, dark

    static let key = "appearance"

    var id: Self { self }

    var title: String {
        switch self {
        case .automatic: "Automatic"
        case .light: "Light"
        case .dark: "Dark"
        }
    }

    /// Its name beside the others in a segmented control.
    var shortTitle: String { self == .automatic ? "System" : title }

    var colorScheme: ColorScheme? {
        switch self {
        case .automatic: nil
        case .light: .light
        case .dark: .dark
        }
    }
}

/// An arc turning on the Core Animation render server around the bar's mark while a computer syncs.
/// Keeps a constant UIView geometry (`opacity` `0 <-> 1` on `CALayer`) so `HostButton` and `ThreadListView`
/// never re-layout or flicker when syncing starts or finishes.
private struct SyncRing: UIViewRepresentable {
    let active: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase

    private static let spinKey = "sync-spin"
    private static let epoch = CACurrentMediaTime()

    func makeUIView(context: Context) -> RingView {
        let view = RingView()
        view.isUserInteractionEnabled = false
        return view
    }

    func updateUIView(_ view: RingView, context: Context) {
        view.configure(active: active, spinning: active && !reduceMotion && scenePhase == .active)
    }

    final class RingView: UIView {
        private let track = CAShapeLayer()
        private let arc = CAShapeLayer()

        override init(frame: CGRect) {
            super.init(frame: frame)
            track.fillColor = nil
            track.lineWidth = 2
            arc.fillColor = nil
            arc.lineWidth = 2
            arc.lineCap = .round
            arc.strokeStart = 0
            arc.strokeEnd = 0.3
            layer.addSublayer(track)
            layer.addSublayer(arc)
            layer.opacity = 0
            registerForTraitChanges([UITraitUserInterfaceStyle.self, PaletteTrait.self, PureBlackTrait.self]) { (self: Self, _) in
                self.updateColors()
            }
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError() }

        override func layoutSubviews() {
            super.layoutSubviews()
            let insetBounds = bounds.insetBy(dx: 1, dy: 1)
            guard insetBounds.width > 0, insetBounds.height > 0 else { return }
            let path = UIBezierPath(ovalIn: insetBounds).cgPath
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            track.frame = bounds
            track.path = path
            arc.frame = bounds
            arc.path = path
            updateColors()
            CATransaction.commit()
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            updateColors()
        }

        private func updateColors() {
            let accent = UIColor(Theme.Palette.accent).resolvedColor(with: traitCollection)
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            track.strokeColor = accent.withAlphaComponent(0.2).cgColor
            arc.strokeColor = accent.cgColor
            CATransaction.commit()
        }

        func configure(active: Bool, spinning: Bool) {
            updateColors()
            let targetOpacity: Float = active ? 1 : 0
            if layer.opacity != targetOpacity {
                layer.opacity = targetOpacity
            }
            let isSpinning = arc.animation(forKey: SyncRing.spinKey) != nil
            if spinning, !isSpinning {
                let spin = CABasicAnimation(keyPath: "transform.rotation.z")
                spin.fromValue = 0.0
                spin.toValue = Double.pi * 2
                spin.duration = 0.9
                spin.repeatCount = .infinity
                spin.beginTime = SyncRing.epoch
                spin.isRemovedOnCompletion = false
                spin.preferredFrameRateRange = CAFrameRateRange(minimum: 30, maximum: 60, preferred: 60)
                arc.add(spin, forKey: SyncRing.spinKey)
            } else if !spinning, isSpinning {
                arc.removeAnimation(forKey: SyncRing.spinKey)
            }
        }
    }
}
