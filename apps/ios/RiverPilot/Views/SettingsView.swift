import RiverPilotKit
import SwiftUI

/// Paired computers, appearance, and Advanced diagnostics.
struct SettingsView: View {
    let model: AppModel
    @Environment(\.dismiss) private var dismiss
    @AppStorage(Appearance.key) private var appearance = Appearance.automatic
    @State private var forgetting: (id: String, name: String)?

    private var entries: [HostState] {
        let live = model.store.hosts
        let byId = Set(live.map(\.id))
        let extra = model.pairings
            .filter { !byId.contains($0.hostId) }
            .map { paired in
                HostState(
                    id: paired.hostId, name: paired.hostName, online: false, lastSeen: .distantPast,
                    snapshot: nil, warps: [], questionBatches: false, error: nil, syncGeneration: 0)
            }
        return (live + extra).sorted { $0.id < $1.id }
    }

    private var shownHostId: String? {
        model.selectedHost?.id
            ?? (!model.orderingHost.isEmpty && entries.contains(where: { $0.id == model.orderingHost })
                ? model.orderingHost : entries.first?.id)
    }

    var body: some View {
        NavigationStack {
            Form {
                if let notice = model.notice {
                    Section {
                        Label(notice, systemImage: "exclamationmark.triangle")
                            .foregroundStyle(.orange)
                            .accessibilityIdentifier("settings-notice")
                    }
                }
                Section {
                    if entries.isEmpty {
                        Text("Open River Pilot on a paired computer to connect.").foregroundStyle(.secondary)
                    }
                    ForEach(entries) { host in
                        let direct = model.isDirectlyPaired(host.id)
                        let status = model.pairingStatuses[host.id]
                        HStack(spacing: 10) {
                            Button {
                                model.chooseOrderingHost(host.id)
                            } label: {
                                HStack(spacing: 10) {
                                    Circle()
                                        .fill(dotColor(host: host, direct: direct, status: status))
                                        .frame(width: 8, height: 8)
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(host.name).foregroundStyle(.primary)
                                        Text(hostDetail(host: host, direct: direct, status: status))
                                            .font(.footnote)
                                            .foregroundStyle(.secondary)
                                    }
                                    Spacer()
                                    if host.id == shownHostId, entries.count > 1 {
                                        Image(systemName: "checkmark")
                                            .font(.footnote.weight(.semibold))
                                            .foregroundStyle(.primary)
                                    }
                                }
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .accessibilityAddTraits(host.id == shownHostId ? .isSelected : [])
                            if direct {
                                Button("Forget", role: .destructive) {
                                    forgetting = (id: host.id, name: host.name)
                                }
                                .buttonStyle(.borderless)
                                .font(.footnote.weight(.medium))
                                .accessibilityIdentifier("forget-computer-\(host.id)")
                            }
                        }
                    }
                    NavigationLink("Add a computer") {
                        PairingView(model: model, adding: true)
                    }
                    .accessibilityIdentifier("add-computer")
                } header: {
                    Text("Computers")
                } footer: {
                    if entries.count > 1 { Text("Threads shows the list of the computer with the tick.") }
                }
                Section("Appearance") {
                    Picker("Appearance", selection: $appearance) {
                        ForEach(Appearance.allCases) { Text($0.title).tag($0) }
                    }
                }
                Section {
                    NavigationLink("Advanced") { AdvancedSettingsView(model: model) }
                        .accessibilityIdentifier("advanced")
                    LabeledContent("Version", value: BuildInfo(bundle: .main).label)
                    NavigationLink("Third-party licenses") { ThirdPartyLicensesView() }
                        .accessibilityIdentifier("third-party-licenses")
                }
            }
            .confirmationDialog(
                forgetting.map { "Forget \($0.name)?" } ?? "",
                isPresented: Binding(get: { forgetting != nil }, set: { if !$0 { forgetting = nil } }),
                titleVisibility: .visible
            ) {
                if let target = forgetting {
                    Button("Forget", role: .destructive) {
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
                    Text("This phone unpairs from \(target.name) and must pair again to connect.")
                }
            }
            .scrollContentBackground(.hidden)
            .background(Theme.Palette.page)
            .listRowBackground(Theme.Palette.card)
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
            }
        }
    }

    private func dotColor(host: HostState, direct: Bool, status: PairingConnectionStatus?) -> Color {
        if host.online { return Theme.Palette.success }
        if direct, status?.state == .connecting { return Theme.Palette.subtle }
        return Theme.Palette.subtle
    }

    private func hostDetail(host: HostState, direct: Bool, status: PairingConnectionStatus?) -> String {
        let threads = host.snapshot?.threads.filter { $0.placement == .active }.count
        if host.online {
            return ["Online", threads.map { $0 == 1 ? "1 thread" : "\($0) threads" }].compactMap { $0 }.joined(separator: " · ")
        }
        if direct, status?.state == .connecting {
            return "Connecting…"
        }
        if host.lastSeen > .distantPast {
            return "Last seen \(host.lastSeen.formatted(.relative(presentation: .named)))"
        }
        return "Offline"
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
        let host = model.selectedHost
        let paired =
            host.flatMap { model.pairing(for: $0.id) }
            ?? (!model.orderingHost.isEmpty ? model.pairing(for: model.orderingHost) : nil)
            ?? model.pairings.first
        let targetId = host?.id ?? paired?.hostId
        let displayName = host?.name ?? paired?.hostName
        let keeps = host?.snapshot?.capabilities?.commands == true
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
