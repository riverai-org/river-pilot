import RiverPilotKit
import SwiftUI
import UserNotifications

/// The PR's grouped Settings: paired computers with how each is reached,
/// appearance and reading, and storage and diagnostics. Adding a computer
/// opens the pairing scanner.
struct SettingsView: View {
    let model: AppModel
    @Environment(\.dismiss) private var dismiss
    @Environment(SampleMode.self) private var sample: SampleMode?
    @AppStorage(Appearance.key) private var appearance = Appearance.automatic
    @AppStorage(PaletteID.key) private var palette = PaletteID.standard
    @State private var forgetting: (id: String, name: String)?

    private var entries: [HostState] { model.knownComputerEntries }

    private var shownHostId: String? {
        if model.isShowingAllComputers { return nil }
        return model.selectedHost?.id
            ?? (!ThreadGrouping.isAllHosts(model.orderingHost) && entries.contains(where: { $0.id == model.orderingHost })
                ? model.orderingHost : entries.first?.id)
    }

    var body: some View {
        NavigationStack {
            List {
                if let notice = model.notice {
                    Section {
                        Label(notice, systemImage: "exclamationmark.triangle")
                            .foregroundStyle(.orange)
                            .accessibilityIdentifier("settings-notice")
                    }
                    .listRowBackground(Theme.Palette.card)
                }
                computers
                Section {
                    NavigationLink { AppearanceSettingsView(model: model).reportsScreen(.appearance, to: model) } label: {
                        HStack {
                            Label("Appearance", systemImage: "paintpalette")
                            Spacer()
                            Text(palette.name).foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityIdentifier("settings-appearance")
                    NavigationLink { NotificationSettingsView(model: model).reportsScreen(.notifications, to: model) } label: {
                        Label("Notifications", systemImage: "bell.badge")
                    }
                    .accessibilityIdentifier("settings-notifications")
                    NavigationLink { StorageSettingsView(model: model).reportsScreen(.storage, to: model) } label: {
                        Label("Storage & diagnostics", systemImage: "internaldrive")
                    }
                    .accessibilityIdentifier("settings-storage")
                }
                .listRowBackground(Theme.Palette.card)
                .labelStyle(SettingsLabelStyle())
                about
            }
            .listStyle(.insetGrouped)
        .themedList()
            .themedList()
            // Rows that act read in ink; a destructive one stays red.
            .tint(.primary)
            .confirmationDialog(
                forgetting.map { "Disconnect \($0.name)?" } ?? "",
                isPresented: Binding(get: { forgetting != nil }, set: { if !$0 { forgetting = nil } }),
                titleVisibility: .visible
            ) {
                if let target = forgetting {
                    Button("Disconnect", role: .destructive) {
                        forgetting = nil
                        Task {
                            await model.forget(hostId: target.id)
                            if model.pairings.isEmpty { dismiss() }
                        }
                    }
                    .accessibilityIdentifier("forget-computer-confirm")
                }
            } message: {
                if let target = forgetting {
                    Text("This iPhone forgets \(target.name) and must pair again to connect.")
                }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                        .tint(Color.primary)
                        .accessibilityIdentifier("settings-done")
                }
            }
        }
    }

    // MARK: Paired computers

    @ViewBuilder
    private var computers: some View {
        Section {
            if entries.isEmpty {
                Text("Open River Pilot on a paired computer to connect.").foregroundStyle(.secondary)
            }
            if entries.count > 1 {
                allComputersRow
            }
            ForEach(entries) { host in
                computerRow(host)
            }
            if model.isSample {
                // The sample's model pairs with nothing: a computer is added once out of it.
                Button { sample?.leaveToPair() } label: {
                    Label("Pair a computer", systemImage: "plus.circle")
                }
                .accessibilityIdentifier("add-computer")
                Button(role: .destructive) { sample?.leave() } label: {
                    Label("Leave sample computer", systemImage: "rectangle.portrait.and.arrow.right")
                }
                .accessibilityIdentifier("settings-leave-sample")
            } else {
                NavigationLink {
                    PairingView(model: model, adding: true).reportsScreen(.pairing, to: model)
                } label: {
                    Label("Pair another computer", systemImage: "plus.circle")
                }
                .accessibilityIdentifier("add-computer")
                if !entries.isEmpty {
                    Button {
                        model.reconnect()
                        model.store.resync()
                    } label: {
                        Label("Reconnect all", systemImage: "arrow.clockwise")
                    }
                    .accessibilityIdentifier("reconnect-all")
                }
            }
        } header: {
            Text("Paired computers & VMs")
        } footer: {
            if model.isSample {
                Text("These threads are invented. Nothing you do here leaves this iPhone. Pairing a computer leaves the sample.")
            } else if entries.count > 1 {
                Text(model.isUnifiedSidebar ? "Threads shows all computers together. Tap a computer to filter to only its threads." : "Threads shows the computer marked Shown. Tap All computers to combine every computer again.")
            }
        }
        .listRowBackground(Theme.Palette.card)
        .labelStyle(SettingsLabelStyle())
    }

    private var allComputersRow: some View {
        let shown = model.isUnifiedSidebar
        return Button {
            Haptics.control()
            model.chooseOrderingHost(ThreadGrouping.allHosts)
        } label: {
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 8) {
                    Image(systemName: "square.stack.3d.up")
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(Theme.Palette.muted)
                        .frame(width: 14)
                    Text("All computers").font(.body.weight(.semibold)).foregroundStyle(.primary).lineLimit(1)
                    Spacer(minLength: 6)
                    if shown {
                        Image(systemName: "checkmark")
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(.primary)
                    }
                }
                HStack {
                    Text("Combine threads across \(entries.count) computers")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                    Spacer(minLength: 6)
                    if shown { Text("Shown").font(.caption.weight(.medium)).foregroundStyle(.primary) }
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(shown ? .isSelected : [])
        .accessibilityIdentifier("computer-all")
    }

    private func computerRow(_ host: HostState) -> some View {
        let direct = model.isDirectlyPaired(host.id)
        let canDirect = model.canDirectPair(host)
        let connecting = model.directPairingHostId == host.id && !model.directPairIsAutomatic
        let directError = direct ? nil : model.directPairErrors[host.id]
        let route = route(host, direct: direct)
        let shown = host.id == shownHostId && entries.count > 1
        return VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 10) {
                Button {
                    Haptics.control()
                    model.chooseOrderingHost(shown ? ThreadGrouping.allHosts : host.id)
                } label: {
                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 8) {
                            HostGlyph(name: host.name, online: host.online)
                            Text(host.name).font(.body.weight(.semibold)).foregroundStyle(.primary).lineLimit(1)
                            Spacer(minLength: 6)
                            RoutePill(route: route)
                        }
                        HStack {
                            Text(detail(host, direct: direct)).font(.footnote).foregroundStyle(.secondary).monospacedDigit()
                            Spacer(minLength: 6)
                            if shown { Text("Shown").font(.caption.weight(.medium)).foregroundStyle(.primary) }
                        }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(shown ? .isSelected : [])
                .accessibilityIdentifier("computer-\(host.id)")
                if !model.isSample {
                    Menu {
                        if entries.count > 1 {
                            Button {
                                model.chooseOrderingHost(shown ? ThreadGrouping.allHosts : host.id)
                            } label: {
                                Label(shown ? "Show all computers" : "Show in Threads", systemImage: shown ? "square.stack.3d.up" : "list.bullet")
                            }
                        }
                        if canDirect {
                            Button { model.connectDirectly(hostId: host.id) } label: {
                                Label("Connect directly", systemImage: "point.3.connected.trianglepath.dotted")
                            }
                            .disabled((model.directPairingHostId != nil && !model.directPairIsAutomatic) || model.pairingState.isPairing)
                        }
                        if direct {
                            Button(role: .destructive) { forgetting = (id: host.id, name: host.name) } label: {
                                Label("Disconnect…", systemImage: "trash")
                            }
                            .accessibilityIdentifier("forget-computer-\(host.id)")
                        }
                    } label: {
                        Image(systemName: "ellipsis")
                            .font(.footnote.weight(.semibold))
                            .foregroundStyle(.primary)
                            .frame(width: 30, height: 30)
                            .overlay(Circle().stroke(Theme.Palette.controlBorder, lineWidth: 1))
                            .contentShape(Circle())
                    }
                    .accessibilityLabel("\(host.name) actions")
                    .accessibilityIdentifier("computer-menu-\(host.id)")
                }
            }
            if host.id == shownHostId, direct, !model.isSample, !host.hubCopy,
                model.directHostIds?.contains(host.id) == true, model.store.hasCurrentSnapshot(host.id),
                host.snapshot?.capabilities?.accountLimits == true
            {
                AccountLimitsRow(store: model.store, host: host.id, name: host.name)
                    .id([host.syncGeneration, host.limitsRevision])
                    .id(ObjectIdentifier(model.store))
            }
            if direct, !model.isSample, !host.hubCopy, model.pairingStatuses[host.id]?.isDirectRoute == true,
                model.store.hasCurrentSnapshot(host.id), host.snapshot?.capabilities?.githubCliStatus == true {
                GitHubStatusRow(store: model.store, host: host)
                    .id(host.syncGeneration)
            }
            if connecting {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.small)
                    Text("Connecting directly…").font(.footnote).foregroundStyle(.secondary)
                }
                .accessibilityIdentifier("connect-directly-progress-\(host.id)")
            } else if canDirect {
                Button("Connect directly") { model.connectDirectly(hostId: host.id) }
                    .buttonStyle(.borderless)
                    .font(.footnote.weight(.medium))
                    .tint(.primary)
                    .disabled((model.directPairingHostId != nil && !model.directPairIsAutomatic) || model.pairingState.isPairing)
                    .accessibilityIdentifier("connect-directly-\(host.id)")
                Text("Pairs this iPhone with this computer itself, so it works even when your desktop is off.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            if let directError {
                Text(directError).font(.caption).foregroundStyle(Theme.Palette.error)
                    .accessibilityIdentifier("connect-directly-error-\(host.id)")
            }
        }
        .swipeActions(edge: .trailing) {
            if direct, !model.isSample {
                Button("Disconnect…", role: .destructive) { forgetting = (id: host.id, name: host.name) }
            }
        }
    }

    /// How the phone reaches a computer now.
    private func route(_ host: HostState, direct: Bool) -> RoutePill.Route {
        guard host.online else { return .offline }
        guard direct else { return .proxied }
        guard let pairing = model.pairing(for: host.id), pairing.movedToIroh else { return .direct }
        switch model.connectionPaths[host.id]?.kind {
        case .relayed: return .relayed
        case .direct: return .direct
        default: return model.isSample ? .direct : .connecting
        }
    }

    private func detail(_ host: HostState, direct: Bool) -> String {
        let threads = host.snapshot?.threads.filter { $0.placement == .active }.count
        let via = direct || model.pairings.count != 1 ? nil : model.pairings.first.map { "via \($0.hostName)" }
        let seen = !host.online && host.lastSeen > .distantPast ? "seen \(host.lastSeen.formatted(.relative(presentation: .named)))" : nil
        return [threads.map { $0 == 1 ? "1 thread" : "\($0) threads" }, via, seen].compactMap { $0 }.joined(separator: " · ")
    }

    private var about: some View {
        Section {
            HStack {
                Label("Version", systemImage: "info.circle")
                Spacer()
                Text(BuildInfo(bundle: .main).label).foregroundStyle(.secondary)
            }
            NavigationLink { ThirdPartyLicensesView().reportsScreen(.licenses, to: model) } label: {
                Label("Third-party licenses", systemImage: "doc.text")
            }
            .accessibilityIdentifier("third-party-licenses")
            if let privacy = BuildInfo.link(key: "RiverPilotPrivacyURL") {
                Link(destination: privacy) { Label("Privacy policy", systemImage: "hand.raised") }
                    .accessibilityIdentifier("privacy-policy")
            }
            if let support = BuildInfo.link(key: "RiverPilotSupportURL") {
                Link(destination: support) { Label("Support", systemImage: "questionmark.circle") }
                    .accessibilityIdentifier("support")
            }
        }
        .listRowBackground(Theme.Palette.card)
        .labelStyle(SettingsLabelStyle())
    }
}

private struct AccountLimitsRow: View {
    let store: ThreadStore
    let host: String
    let name: String
    @State private var showing = false

    var body: some View {
        Button { showing = true } label: {
            HStack {
                Text("Usage").font(.subheadline.weight(.medium))
                Spacer()
                Image(systemName: "chevron.forward").font(.caption.weight(.semibold)).foregroundStyle(.secondary)
            }
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Usage for \(name)")
        .accessibilityIdentifier("account-limits-\(host)")
        .sheet(isPresented: $showing) {
            AccountLimitsSheet(store: store, host: host, name: name)
        }
    }
}

private struct AccountLimitsSheet: View {
    let store: ThreadStore
    let host: String
    let name: String
    @Environment(\.dismiss) private var dismiss
    @State private var request: UUID? = UUID()
    @State private var providers: [ProviderLimits]?

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 16) {
                    Text(verbatim: name).font(.subheadline).foregroundStyle(.secondary).multilineTextAlignment(.center)
                    if request != nil {
                        ProgressView("Loading usage")
                    } else if let providers {
                        if providers.isEmpty { Text("No accounts reporting usage").foregroundStyle(.secondary) }
                        ForEach(providers.indices, id: \.self) { index in
                            ProviderUsage(reading: providers[index])
                        }
                    } else {
                        Text("Usage unavailable").foregroundStyle(.secondary)
                    }
                }
                .frame(maxWidth: .infinity)
                .padding(.horizontal, Theme.Metrics.margin)
                .padding(.bottom, 16)
            }
            .background(Theme.Palette.page)
            .navigationTitle("Usage")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                        .labelStyle(.iconOnly)
                        .accessibilityIdentifier("account-limits-close")
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Refresh usage", systemImage: "arrow.clockwise") {
                        providers = nil
                        request = UUID()
                    }
                    .labelStyle(.iconOnly)
                    .disabled(request != nil)
                    .accessibilityIdentifier("account-limits-refresh")
                }
            }
        }
        .tint(.primary)
        .presentationDetents([.fraction(0.72), .large])
        .presentationDragIndicator(.visible)
        .task(id: request) {
            guard let pending = request else { return }
            let result = await store.accountLimits(host: host)
            guard !Task.isCancelled, pending == request else { return }
            providers = result
            request = nil
        }
    }
}

struct ProviderUsage: View {
    let reading: ProviderLimits
    @State private var lastReset = Date.distantPast

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(verbatim: reading.provider).font(.headline).accessibilityAddTraits(.isHeader)
            if let windows = reading.windows, !windows.isEmpty {
                ForEach(windows.indices, id: \.self) { index in
                    meter(windows[index])
                }
            } else if reading.credits == nil {
                Text(reading.windows == nil ? "Usage unavailable" : "No usage limits").foregroundStyle(.secondary)
            }
            if let credits = reading.credits {
                let value: Text = if credits.unlimited { Text("Unlimited") }
                    else if let balance = credits.balance { Text(verbatim: balance) }
                    else { Text(credits.hasCredits ? "Available" : "None") }
                line(Text("Credits remaining"), value: value)
                    .accessibilityElement(children: .combine)
            }
        }
        .font(.subheadline)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(16)
        .background(Theme.Palette.card, in: Theme.shape(Theme.Radius.card))
    }

    private func meter(_ window: ProviderLimits.Window) -> some View {
        let remaining = window.remaining(at: max(lastReset, .now))
        let title = Text(verbatim: [window.pool, window.label].compactMap { $0 }.joined(separator: " · "))
        return VStack(alignment: .leading, spacing: 5) {
            if let remaining {
                line(title, value: Text("\(remaining)% left"))
                ProgressView(value: Double(remaining), total: 100)
                    .progressViewStyle(.linear)
                    .tint(Theme.Palette.accent)
                    .accessibilityHidden(true)
                if let reset = window.reset {
                    Text("Resets \(reset.formatted(date: .abbreviated, time: .shortened))")
                        .font(.caption).foregroundStyle(.secondary)
                }
            } else {
                line(title, value: Text("Refresh to update").foregroundStyle(.secondary))
            }
        }
        .accessibilityElement(children: .combine)
        .task(id: window.reset) {
            guard let reset = window.reset, remaining != nil else { return }
            // Invalidate just this reading at its deadline, without polling the host.
            do {
                while reset > .now {
                    try await Task.sleep(for: .seconds(max(0, reset.timeIntervalSinceNow)))
                }
                lastReset = .now
            } catch { return }
        }
    }

    private func line(_ title: Text, value: Text) -> some View {
        let amount = value.fontWeight(.semibold).monospacedDigit()
        return ViewThatFits(in: .horizontal) {
            HStack(alignment: .firstTextBaseline) {
                title
                Spacer()
                amount
            }
            VStack(alignment: .leading, spacing: 2) {
                title
                amount
            }
        }
    }
}

private struct GitHubStatusRow: View {
    let store: ThreadStore
    let host: HostState
    @State private var attempt = 0
    @State private var checking = true
    @State private var status: GitHubCLIStatus?

    var body: some View {
        DisclosureGroup {
            VStack(alignment: .leading, spacing: 6) {
                if !checking {
                    if let guidance { Text(guidance).fixedSize(horizontal: false, vertical: true) }
                    if let version = status?.version { LabeledContent("Version", value: version) }
                    if let path = status?.path { LabeledContent("Path", value: path).textSelection(.enabled) }
                    if let checked = ISODate.parse(status?.checkedAt) {
                        LabeledContent("Checked", value: checked.formatted())
                    }
                    LabeledContent("Last successful PR sync", value: ISODate.parse(status?.lastSyncAt)?.formatted() ?? "Unknown")
                }
                Button("Check again") {
                    checking = true
                    attempt += 1
                }
                .buttonStyle(.borderless)
                .disabled(checking)
                .accessibilityIdentifier("github-check-\(host.id)")
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        } label: {
            HStack(spacing: 6) {
                Image(.threadGitHub).resizable().frame(width: 14, height: 14)
                Text("GitHub CLI")
                Spacer(minLength: 4)
                Text(verbatim: checking ? "Checking…" : summary).foregroundStyle(.secondary)
            }
        }
        .font(.footnote)
        .accessibilityIdentifier("github-status-\(host.id)")
        .task(id: attempt) {
            checking = true
            let result = try? await store.gitHubCLIStatus(host: host.id)
            guard !Task.isCancelled, store.host(host.id)?.syncGeneration == host.syncGeneration else { return }
            status = result
            checking = false
        }
    }

    private var summary: String {
        switch status?.state ?? .unavailable {
        case .connected: status?.login.map { "Connected · @\($0)" } ?? "Connected"
        case .notFound: "Not found"
        case .signedOut: "Signed out"
        case .unavailable: "Status unavailable"
        }
    }

    private var guidance: String? {
        switch status?.state ?? .unavailable {
        case .connected: nil
        case .notFound: "Install GitHub CLI on \(host.name) or add gh to its PATH."
        case .signedOut: "Run gh auth login in a terminal on \(host.name), then check again."
        case .unavailable: "Check that \(host.name) can reach GitHub, then try again."
        }
    }
}

/// The theme, light or dark, the reading text size and folding.
struct AppearanceSettingsView: View {
    let model: AppModel
    @AppStorage(Appearance.key) private var appearance = Appearance.automatic
    @AppStorage(PaletteID.key) private var palette = PaletteID.standard
    @AppStorage(ReadingSize.key) private var readingSize = ReadingSize.standard
    @AppStorage(Theme.pureBlackKey) private var pureBlack = false
    @AppStorage(Theme.showNeedsYouKey) private var showNeedsYou = true

    var body: some View {
        List {
            Section {
                HStack(alignment: .top, spacing: 12) {
                    ForEach(Appearance.allCases) { mode in
                        ModeCard(mode: mode, chosen: mode == appearance) { appearance = mode }
                    }
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 12)
                .accessibilityElement(children: .contain)
                .accessibilityIdentifier("settings-theme")
                Toggle(isOn: $pureBlack) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Pure black")
                        Text("In dark, true black behind threads and conversations, for an OLED screen.")
                            .font(.footnote).foregroundStyle(.secondary)
                    }
                }
                .tint(Theme.Palette.success)
                .accessibilityIdentifier("pure-black")
            } header: {
                Text("Mode")
            }
            .listRowBackground(Theme.Palette.card)
            .listRowBackground(Theme.Palette.card)
            Section {
                ScrollViewReader { reader in
                    ScrollView(.horizontal) {
                        HStack(spacing: 12) {
                            ForEach(PaletteID.allCases) { choice in
                                PaletteCard(palette: choice, chosen: choice == palette) { palette = choice }
                                    .id(choice)
                            }
                        }
                        .padding(.horizontal, 16)
                        .padding(.vertical, 12)
                    }
                    .scrollIndicators(.hidden)
                    .onAppear { reader.scrollTo(palette, anchor: .center) }
                }
                .listRowInsets(EdgeInsets())
            } header: {
                Text("Theme")
            }
            .listRowBackground(Theme.Palette.card)
            Section("Reading") {
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Text("Text size")
                        Spacer()
                        Text("\(Int(readingSize)) pt").font(.subheadline.weight(.semibold)).foregroundStyle(.secondary).monospacedDigit()
                    }
                    Slider(value: Binding(get: { readingSize }, set: { readingSize = $0.rounded() }), in: ReadingSize.range) {
                        Text("Reading text size")
                    } minimumValueLabel: {
                        Image(systemName: "textformat.size.smaller").foregroundStyle(.secondary)
                    } maximumValueLabel: {
                        Image(systemName: "textformat.size.larger").foregroundStyle(.secondary)
                    }
                    .tint(.primary)
                    .accessibilityValue("\(Int(readingSize)) points")
                    .accessibilityIdentifier("reading-size")
                    Text("All checks pass. Ready to open the pull request?")
                        .font(ReadingSize.font(readingSize))
                        .padding(.horizontal, 12)
                        .padding(.vertical, 9)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Theme.Palette.canvas, in: Theme.shape(Theme.Radius.bubble))
                        .overlay(Theme.shape(Theme.Radius.bubble).stroke(Theme.Palette.border, lineWidth: 1))
                        .accessibilityHidden(true)
                }
                .padding(.vertical, 4)
            }
            .listRowBackground(Theme.Palette.card)
            Section {
                Toggle(isOn: Binding(get: { model.foldIdleThreads }, set: { model.chooseFoldIdleThreads($0) })) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Fold quiet threads")
                        Text("Hides threads unused for an hour once a warp has more than four.")
                            .font(.footnote).foregroundStyle(.secondary)
                    }
                }
                .tint(Theme.Palette.success)
                .accessibilityIdentifier("fold-idle-threads")
                Toggle(isOn: $showNeedsYou) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Show Needs you")
                        Text("A count above the tabs of the threads waiting on you, which opens them in one list.")
                            .font(.footnote).foregroundStyle(.secondary)
                    }
                }
                .tint(Theme.Palette.success)
                .accessibilityIdentifier("show-needs-you")
            } header: {
                Text("Threads")
            }
            .listRowBackground(Theme.Palette.card)
        }
        .listStyle(.insetGrouped)
        .themedList()
        .navigationTitle("Appearance")
        .navigationBarTitleDisplayMode(.inline)
        // Which look was changed, never what to.
        .onChange(of: appearance) { model.usage.track(.themeChanged(.mode)) }
        .onChange(of: palette) { model.usage.track(.themeChanged(.palette)) }
        .onChange(of: pureBlack) { model.usage.track(.themeChanged(.pureBlack)) }
    }
}

/// Light, dark or the system's, shown as the app in the chosen theme; the
/// system's is half of each.
private struct ModeCard: View {
    let mode: Appearance
    let chosen: Bool
    let choose: () -> Void

    var body: some View {
        Button(action: choose) {
            VStack(spacing: 8) {
                preview
                    .overlay {
                        RoundedRectangle(cornerRadius: 14, style: .continuous)
                            .inset(by: -3)
                            .stroke(Color.primary, lineWidth: chosen ? 2 : 0)
                    }
                Text(mode.shortTitle)
                    .font(.footnote.weight(chosen ? .semibold : .regular))
                    .foregroundStyle(chosen ? .primary : .secondary)
            }
            .padding(.top, 3)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(mode.shortTitle)
        .accessibilityAddTraits(chosen ? .isSelected : [])
        .accessibilityIdentifier("mode-\(mode.rawValue)")
    }

    @ViewBuilder private var preview: some View {
        switch mode.colorScheme {
        case .some(let scheme):
            PaletteSwatch().environment(\.colorScheme, scheme)
        case .none:
            PaletteSwatch()
                .environment(\.colorScheme, .light)
                .overlay {
                    PaletteSwatch()
                        .environment(\.colorScheme, .dark)
                        .mask { Diagonal() }
                }
        }
    }
}

/// The lower right half of a rectangle, cut corner to corner.
nonisolated private struct Diagonal: Shape {
    func path(in rect: CGRect) -> Path {
        Path { path in
            path.move(to: CGPoint(x: rect.maxX, y: rect.minY))
            path.addLine(to: CGPoint(x: rect.maxX, y: rect.maxY))
            path.addLine(to: CGPoint(x: rect.minX, y: rect.maxY))
            path.closeSubpath()
        }
    }
}

/// One theme in the row: the app in miniature, in that theme, over its name.
private struct PaletteCard: View {
    let palette: PaletteID
    let chosen: Bool
    let choose: () -> Void

    var body: some View {
        Button(action: choose) {
            VStack(spacing: 8) {
                PaletteSwatch()
                    .environment(\.palette, palette)
                    .overlay {
                        RoundedRectangle(cornerRadius: 14, style: .continuous)
                            .inset(by: -3)
                            .stroke(Color.primary, lineWidth: chosen ? 2 : 0)
                    }
                Text(palette.name)
                    .font(.footnote.weight(chosen ? .semibold : .regular))
                    .foregroundStyle(chosen ? .primary : .secondary)
            }
            .padding(.top, 3)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(palette.name)
        .accessibilityAddTraits(chosen ? .isSelected : [])
        .accessibilityIdentifier("palette-\(palette.rawValue)")
    }
}

/// A theme in miniature: the list's ground, two cards of threads on it, and the accent.
private struct PaletteSwatch: View {
    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 14, style: .continuous)
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 4) {
                Circle().fill(Theme.Palette.accent).frame(width: 9, height: 9)
                Capsule().fill(Theme.Palette.muted).frame(width: 28, height: 4)
            }
            card(lines: [44, 32], dot: Theme.Palette.unread)
            card(lines: [38], dot: Theme.Palette.success)
        }
        .padding(8)
        .frame(width: 96, height: 84, alignment: .topLeading)
        .background(Theme.Palette.page, in: shape)
        .overlay(shape.stroke(Theme.Palette.border, lineWidth: 1))
        .accessibilityHidden(true)
    }

    private func card(lines: [CGFloat], dot: Color) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            ForEach(Array(lines.enumerated()), id: \.offset) { index, width in
                HStack(spacing: 4) {
                    Circle().fill(index == 0 ? dot : Theme.Palette.subtle).frame(width: 5, height: 5)
                    Capsule().fill(index == 0 ? Color.primary : Theme.Palette.muted).frame(width: width, height: 3)
                }
            }
        }
        .padding(6)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.Palette.card, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).stroke(Theme.Palette.border, lineWidth: 0.5))
    }
}

/// What River Pilot tells the user of while it runs, and whether iOS lets it.
struct NotificationSettingsView: View {
    let model: AppModel
    @AppStorage(NotifyPreference.needsYou.rawValue) private var needsYou = true
    @AppStorage(NotifyPreference.unread.rawValue) private var unread = true
    @AppStorage(NotifyPreference.badge.rawValue) private var badge = true
    @State private var status: UNAuthorizationStatus?
    @Environment(\.scenePhase) private var phase
    @Environment(\.openURL) private var openURL

    var body: some View {
        List {
            Section {
                toggle("Needs you", "A thread asks a question or for an approval.", $needsYou, "notify-needs-you")
                toggle("Finished replies", "A thread you are not looking at finishes a reply.", $unread, "notify-unread")
                toggle("Badge the app icon", "The number of threads that need you.", $badge, "notify-badge")
            } footer: {
                Text("River Pilot tells you while it is open and for a short while after you leave it. While it is closed, alerts arrive when iOS lets it refresh, so they can be late. Nothing is sent through a notification service.")
            }
            .listRowBackground(Theme.Palette.card)
            Section {
                Button {
                    Task {
                        if status == .notDetermined {
                            _ = await Notifier.allowed(asking: true)
                            await read()
                        } else if let settings = URL(string: UIApplication.openNotificationSettingsURLString) {
                            openURL(settings)
                        }
                    }
                } label: {
                    HStack {
                        Label(status == .notDetermined ? "Allow notifications" : "Notification settings", systemImage: "bell")
                        Spacer()
                        Text(statusLabel).foregroundStyle(.secondary)
                    }
                }
                .accessibilityIdentifier("notify-permission")
            } footer: {
                if status == .denied {
                    Text("Notifications are off for River Pilot in iOS Settings.")
                }
            }
            .listRowBackground(Theme.Palette.card)
            .labelStyle(SettingsLabelStyle())
        }
        .listStyle(.insetGrouped)
        .themedList()
        .tint(.primary)
        .navigationTitle("Notifications")
        .navigationBarTitleDisplayMode(.inline)
        .task(id: phase) { await read() }
        .onChange(of: badge) { (UIApplication.shared.delegate as? AppDelegate)?.notifier.preferencesChanged() }
    }

    private var statusLabel: String {
        switch status {
        case .authorized, .provisional, .ephemeral: "Allowed"
        case .denied: "Off"
        case .notDetermined: "Not asked"
        default: ""
        }
    }

    private func read() async {
        status = await UNUserNotificationCenter.current().notificationSettings().authorizationStatus
    }

    private func toggle(_ title: String, _ detail: String, _ value: Binding<Bool>, _ id: String) -> some View {
        Toggle(isOn: value) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                Text(detail).font(.footnote).foregroundStyle(.secondary)
            }
        }
        .tint(Theme.Palette.success)
        .accessibilityIdentifier(id)
    }
}

/// What this iPhone keeps, and how its connections are doing.
struct StorageSettingsView: View {
    let model: AppModel
    @State private var clearingCache = false
    @State private var cacheBytes: Int64?
    @State private var copied = false

    var body: some View {
        List {
            Section {
                LabeledContent("Cache", value: cacheLabel)
                    .accessibilityIdentifier("cache-usage")
                LabeledContent("Waiting to send", value: "\(model.store.pending.values.reduce(0) { $0 + $1.count })")
                    .accessibilityIdentifier("outbox-count")
                Button(role: .destructive) { clearingCache = true } label: {
                    Label("Clear local cache…", systemImage: "trash")
                }
                .accessibilityIdentifier("clear-cache")
            } header: {
                Text("Storage")
            }
            .listRowBackground(Theme.Palette.card)
            Section {
                if !model.pairings.isEmpty {
                    Button {
                        UIPasteboard.general.string = model.diagnosticsReport()
                        copied = true
                        Task {
                            try? await Task.sleep(for: .seconds(1.5))
                            copied = false
                        }
                    } label: {
                        HStack {
                            Label("Copy connection diagnostics", systemImage: "doc.on.doc")
                            Spacer()
                            if copied { Text("Copied").foregroundStyle(.secondary) }
                        }
                    }
                    .accessibilityIdentifier("copy-diagnostics")
                }
                NavigationLink { AdvancedSettingsView(model: model) } label: {
                    Label("Connection details", systemImage: "network")
                }
                .accessibilityIdentifier("advanced")
            } header: {
                Text("Diagnostics")
            }
            .listRowBackground(Theme.Palette.card)
        }
        .listStyle(.insetGrouped)
        .themedList()
        .tint(.primary)
        .labelStyle(SettingsLabelStyle())
        .confirmationDialog("Clear the local cache?", isPresented: $clearingCache, titleVisibility: .visible) {
            Button("Clear cache", role: .destructive) { clearCache() }
                .accessibilityIdentifier("clear-cache-confirm")
        } message: {
            Text("Clears transcripts kept on this iPhone. Paired computers and messages waiting to send are kept.")
        }
        .task { cacheBytes = await model.store.cacheUsage() }
        .navigationTitle("Storage & diagnostics")
        .navigationBarTitleDisplayMode(.inline)
    }

    private var cacheLabel: String {
        let budget = ByteCountFormatter.string(fromByteCount: ThreadStore.cacheBudget, countStyle: .memory)
        guard let cacheBytes else { return "… of \(budget)" }
        return "\(ByteCountFormatter.string(fromByteCount: cacheBytes, countStyle: .memory)) of \(budget)"
    }

    private func clearCache() {
        Task {
            do {
                try await model.store.clearCache()
            } catch {
                model.store.error = "Clearing the cache failed: \(error.localizedDescription)"
            }
            cacheBytes = await model.store.cacheUsage()
        }
    }
}

extension View {
    /// A Settings list in the theme: its ground the page's. Each section sets its rows' card.
    func themedList() -> some View {
        scrollContentBackground(.hidden)
            .background(Theme.Palette.page)
    }
}

/// A Settings row's icon and words, the icon in a column of its own.
private struct SettingsLabelStyle: LabelStyle {
    func makeBody(configuration: Configuration) -> some View {
        HStack(spacing: 12) {
            configuration.icon.frame(width: 22)
            configuration.title
        }
    }
}

/// How the phone reaches a computer, as a small coloured tag.
private struct RoutePill: View {
    enum Route { case direct, relayed, proxied, connecting, offline }
    let route: Route

    var body: some View {
        let (words, color): (String, Color) = switch route {
        case .direct: ("Direct", Theme.Palette.success)
        case .relayed: ("Relayed", Theme.Palette.warning)
        case .proxied: ("Via computer", Theme.Palette.muted)
        case .connecting: ("Connecting", Theme.Palette.muted)
        case .offline: ("Offline", Theme.Palette.error)
        }
        Text(words)
            .font(.caption.weight(.semibold))
            .foregroundStyle(color)
            .padding(.horizontal, 7)
            .padding(.vertical, 2)
            .background(color.opacity(0.12), in: Capsule())
            .fixedSize()
    }
}

/// The transcript's text size, set in Settings. It follows the system's text
/// size from there, as the text it replaces did.
enum ReadingSize {
    static let key = "readingSize"
    /// The size `subheadline` has at the default text size.
    static let standard: Double = 15
    static let range: ClosedRange<Double> = 13...19

    static func font(_ size: Double) -> Font {
        .system(size: UIFontMetrics(forTextStyle: .subheadline).scaledValue(for: size))
    }
}

/// The developer's details: each paired River Pilot's address/endpoint, live path, cache,
/// and what went wrong, in full.
struct AdvancedSettingsView: View {
    let model: AppModel
    @State private var cacheBytes: Int64?
    @State private var clearing = false
    @State private var clearFailed = false

    var body: some View {
        Form {
            if model.pairings.isEmpty {
                Section("River Pilot") {
                    LabeledContent("Connection", value: connectionLabel(model.store.connection))
                }
            } else {
                ForEach(model.pairings, id: \.hostId) { pairing in
                    let status = model.pairingStatuses[pairing.hostId]
                    let state = status?.state ?? model.store.connectionState(for: pairing.hostId)
                    let diagnostics = model.endpointDiagnostics(for: pairing.hostId)
                    Section(pairing.hostName) {
                        if let iroh = pairing.iroh, pairing.movedToIroh {
                            LabeledContent("Computer id", value: String(iroh.endpointId.prefix(16)))
                            LabeledContent("Path", value: pathLabel(for: pairing.hostId))
                                .accessibilityIdentifier("connection-path-\(pairing.hostId)")
                            LabeledContent("Relay", value: diagnostics?.homeRelay ?? "none")
                            if let error = diagnostics?.lastError {
                                LabeledContent("Last error", value: error)
                            }
                        } else if let url = pairing.url {
                            LabeledContent("Address", value: address(url))
                        }
                        LabeledContent("Connection", value: connectionLabel(state))
                        if let failure = status?.lastFailure {
                            LabeledContent(
                                "Last failure",
                                value: "\(failure.at.formatted(.relative(presentation: .named))): \(failure.reason)")
                        }
                        LabeledContent(
                            "Encryption",
                            value: pairing.movedToIroh
                                ? "QUIC with TLS 1.3, to this River Pilot’s endpoint key"
                                : "TLS, pinned to this River Pilot’s certificate")
                    }
                }
                Section {
                    Button("Copy diagnostics") { UIPasteboard.general.string = model.diagnosticsReport() }
                        .accessibilityIdentifier("copy-diagnostics")
                }
            }
            Section("Cache") {
                LabeledContent("Cache", value: cacheLabel)
                    .accessibilityIdentifier("cache-usage")
                Button("Clear cache", role: .destructive) {
                    clearing = true
                    Task {
                        do {
                            try await model.store.clearCache()
                            clearFailed = false
                        } catch {
                            model.store.error = "Clearing the cache failed: \(error.localizedDescription)"
                            clearFailed = true
                        }
                        cacheBytes = await model.store.cacheUsage()
                        clearing = false
                    }
                }
                .disabled(clearing)
                .accessibilityIdentifier("clear-cache")
                if clearFailed {
                    Text("The cache could not be cleared. The reason is under Diagnostics.")
                        .font(.footnote)
                        .foregroundStyle(Theme.Palette.error)
                }
            }
            .task { cacheBytes = await model.store.cacheUsage() }
            Section("Diagnostics") {
                if diagnostics.isEmpty {
                    Text("Nothing has gone wrong.").foregroundStyle(.secondary)
                }
                ForEach(Array(diagnostics.enumerated()), id: \.offset) { entry in
                    Text(entry.element).font(.caption).textSelection(.enabled)
                }
                Button("Reconnect") {
                    model.reconnect()
                    model.store.resync()
                }
            }
        }
        .scrollContentBackground(.hidden)
        .background(Theme.Palette.page)
        .navigationTitle("Advanced")
        .navigationBarTitleDisplayMode(.inline)
    }

    private var diagnostics: [String] {
        [model.startupError, model.store.error].compactMap { $0 }
            + model.store.hosts.compactMap(\.error)
            + model.dashboard.errors.keys.sorted().compactMap { model.dashboard.errors[$0] }
    }

    private var cacheLabel: String {
        let budget = ByteCountFormatter.string(fromByteCount: ThreadStore.cacheBudget, countStyle: .memory)
        guard let cacheBytes else { return "… of \(budget)" }
        return "\(ByteCountFormatter.string(fromByteCount: cacheBytes, countStyle: .memory)) of \(budget)"
    }

    private func address(_ url: URL) -> String {
        guard let host = url.host() else { return url.absoluteString }
        let shown = host.contains(":") ? "[\(host)]" : host
        return url.port.map { "\(shown):\($0)" } ?? shown
    }

    private func pathLabel(for hostId: String) -> String {
        guard let path = model.connectionPaths[hostId] else { return "—" }
        switch path.kind {
        case .direct: return "Iroh, direct · \(path.remote)"
        case .relayed: return "Iroh, relayed via \(URL(string: path.remote)?.host() ?? path.remote)"
        case .none: return "Iroh, no path yet"
        }
    }

    private func connectionLabel(_ state: ConnectionState) -> String {
        switch state {
        case .connecting: "connecting"
        case .open: "connected"
        case .offline(let reason): "offline — \(reason)"
        }
    }
}

/// What a selected computer being out of reach means, and what to check.
struct OfflineSheet: View {
    let model: AppModel
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let allMode = model.isShowingAllComputers
        let host = allMode ? nil : model.selectedHost
        let paired =
            allMode ? nil
            : host.flatMap { model.pairing(for: $0.id) }
            ?? (!ThreadGrouping.isAllHosts(model.orderingHost) ? model.pairing(for: model.orderingHost) : nil)
            ?? model.pairings.first
        let targetId = host?.id ?? paired?.hostId
        let displayName = host?.name ?? paired?.hostName
        let keeps = allMode ? model.store.hosts.contains { $0.snapshot?.capabilities?.commands == true } : host?.snapshot?.capabilities?.commands == true
        NavigationStack {
            VStack(alignment: .leading, spacing: 16) {
                Text(
                    [
                        host.flatMap {
                            $0.lastSeen > .distantPast
                                ? "Last seen \($0.lastSeen.formatted(.relative(presentation: .named)))." : nil
                        },
                        keeps ? "What you send is kept on this iPhone and goes out when the computer is back." : nil,
                    ].compactMap { $0 }.joined(separator: " ")
                )
                .font(.subheadline)
                .foregroundStyle(Theme.Palette.muted)
                VStack(spacing: 0) {
                    check("laptopcomputer", "Is the computer awake, with River Pilot open?")
                    Rectangle().fill(Theme.Palette.border).frame(height: 0.5).padding(.leading, 44)
                    check("network", "Is this iPhone on a network that reaches it: the same Wi-Fi, Tailscale or WireGuard?")
                }
                .background(Theme.Palette.surface, in: Theme.shape(16))
                Spacer(minLength: 0)
                Button {
                    model.reconnect(hostId: targetId)
                    model.store.resync(host: targetId)
                    dismiss()
                } label: {
                    Text("Try again").frame(maxWidth: .infinity)
                }
                .buttonStyle(InkButtonStyle())
                .accessibilityIdentifier("try-again")
            }
            .padding(Theme.Metrics.margin)
            .background(Theme.Palette.card)
            .navigationTitle(displayName.map { "\($0) is not reachable" } ?? "Not connected")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Settings") {
                        dismiss()
                        model.showingSettings = true
                    }
                }
            }
        }
    }

    private func check(_ symbol: String, _ text: String) -> some View {
        HStack(spacing: 12) {
            Image(systemName: symbol).foregroundStyle(Theme.Palette.muted).frame(width: 20)
            Text(text).font(.subheadline)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 13)
    }
}
