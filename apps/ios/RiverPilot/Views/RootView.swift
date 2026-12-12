import RiverPilotKit
import SwiftUI

/// The shell: four tabs, each its own navigation stack, under one tab bar
/// the app draws itself, with New message beside it.
/// The system's tab bar is hidden, so a pushed thread has the whole screen.
struct RootView: View {
    @Bindable var model: AppModel
    @AppStorage(Appearance.key) private var appearance = Appearance.automatic
    @State private var keyboardUp = false

    var body: some View {
        Group {
            if model.connects {
                shell
                    // While another River Pilot is still paired, a link's progress and failure show here.
                    .safeAreaInset(edge: .top) { PairingBanner(model: model) }
            } else {
                NavigationStack { PairingView(model: model) }
            }
        }
        .font(Theme.Typeface.body)
        .preferredColorScheme(appearance.colorScheme)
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

    private var shell: some View {
        TabView(selection: $model.selectedTab) {
            ForEach(AppTab.allCases) { tab in
                Tab(value: tab) {
                    NavigationStack(path: path(tab)) {
                        root(tab)
                            .toolbar(.hidden, for: .tabBar)
                            .navigationDestination(for: Route.self) { route in
                                destination(route).toolbar(.hidden, for: .tabBar)
                            }
                    }
                }
            }
        }
        .overlay(alignment: .bottom) {
            // The keyboard takes the dock's place.
            if model.path(model.selectedTab).isEmpty, !keyboardUp {
                TabDock(model: model)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .animation(.snappy(duration: 0.25), value: model.path(model.selectedTab).isEmpty)
        .sheet(isPresented: $model.composing) { NewMessageView(model: model) }
        .sheet(isPresented: $model.showingSettings) { SettingsView(model: model) }
        .sheet(isPresented: $model.showingAddComputer, onDismiss: { model.closeAddComputer() }) {
            NavigationStack {
                PairingView(model: model, adding: true, targetHostName: model.pairingTarget?.hostName)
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
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)) { _ in keyboardUp = true }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in keyboardUp = false }
    }

    private func path(_ tab: AppTab) -> Binding<[Route]> {
        Binding(get: { model.path(tab) }, set: { model.paths[tab] = $0 })
    }

    @ViewBuilder
    private func root(_ tab: AppTab) -> some View {
        switch tab {
        case .threads: ThreadListView(model: model)
        case .docs: DocsView(model: model)
        case .pullRequests: PullRequestsView(model: model)
        case .search: SearchView(model: model)
        }
    }

    @ViewBuilder
    private func destination(_ route: Route) -> some View {
        switch route {
        case .thread(let key): ThreadView(model: model, key: key)
        case .docs(let hostId): DocsView(model: model, hostId: hostId)
        case .plan(let hostId, let id): PlanDetailView(model: model, hostId: hostId, planId: id)
        case .brief(let hostId, let id): BriefDetailView(model: model, hostId: hostId, briefId: id)
        }
    }
}

/// The tab bar: a glass capsule of icons, 64 by 44 pt a tab, and New
/// message as a round button in the same glass beside it.
struct TabDock: View {
    @Bindable var model: AppModel

    var body: some View {
        let waiting = NeedsYou.count(model: model)
        HStack(spacing: 10) {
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
                model.composing = true
            } label: {
                Image(systemName: "square.and.pencil")
                    .font(.system(size: 19, weight: .semibold))
                    .foregroundStyle(.primary)
                    .frame(width: 54, height: 54)
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .riverPilotGlass(Circle(), interactive: true)
            .accessibilityLabel("New message")
            .accessibilityIdentifier("new-message")
        }
        .padding(.bottom, 4)
    }
}

/// The Threads tab's badge, as the desktop counts it on its Chief of Staff:
/// the threads that wait on the user, the Chief of Staff's alerts among them.
enum NeedsYou {
    @MainActor
    static func count(model: AppModel) -> Int {
        Fleet.threads(hosts: model.store.hosts).filter { $0.state == .needsYou }.count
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

    func body(content: Content) -> some View {
        content
            // The page runs under the tab bar and fades toward the screen's foot, as the transcript does under the message box.
            .fadesTowardFoot()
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
                        trailing
                    }
                }
                .padding(.horizontal, Theme.Metrics.margin)
                .frame(height: 52)
                .frame(maxWidth: .infinity)
                .background(Theme.Palette.page.opacity(scrolled ? 1 : 0))
            }
            .animation(.easeOut(duration: 0.15), value: scrolled)
    }
}

/// A round button at a root page's top, the size of the Mac's mark.
struct BarButtonLabel: View {
    let systemImage: String

    var body: some View {
        Image(systemName: systemImage)
            .font(.footnote.weight(.semibold))
            .foregroundStyle(.primary)
            .frame(width: Theme.Metrics.barButton, height: Theme.Metrics.barButton)
            .background(Circle().fill(Theme.Palette.card))
            .overlay(Circle().stroke(Theme.Palette.border, lineWidth: 0.5))
            .contentShape(Circle())
    }
}

extension View {
    func rootChrome(model: AppModel, title: String, scrolled: Bool) -> some View {
        modifier(RootChrome(model: model, title: title, scrolled: scrolled, trailing: EmptyView()))
    }

    func rootChrome(model: AppModel, title: String, scrolled: Bool, @ViewBuilder trailing: () -> some View) -> some View {
        modifier(RootChrome(model: model, title: title, scrolled: scrolled, trailing: trailing()))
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

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            let offline = notice.isVisible(at: context.date)
            Button {
                if offline { model.showingOffline = true } else { model.showingSettings = true }
            } label: {
                HStack(spacing: 8) {
                    BrandMark()
                        .foregroundStyle(Theme.Palette.page)
                        .padding(8)
                        // The size of the round button at the bar's other end.
                        .frame(width: Theme.Metrics.barButton, height: Theme.Metrics.barButton)
                        .background(Circle().fill(Theme.Palette.accent))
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
                            // Says the name opens something, as an account name does in Mail.
                            Image(systemName: "chevron.right")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(Theme.Palette.muted)
                        }
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(offline ? "Offline. Connection settings" : isSyncing ? "Syncing. Settings" : "Settings")
            .accessibilityValue(displayName)
            .accessibilityIdentifier("settings")
        }
        .onChange(of: selectedId) { _, _ in
            notice = ConnectionNotice()
            notice.update(available: available, at: Date())
        }
        .onChange(of: available, initial: true) { _, value in
            notice.update(available: value, at: Date())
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

    var colorScheme: ColorScheme? {
        switch self {
        case .automatic: nil
        case .light: .light
        case .dark: .dark
        }
    }
}
