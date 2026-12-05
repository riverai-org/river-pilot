import RiverPilotKit
import SwiftUI

/// The River Pilot this phone is paired with first, then the computers, then how the
/// app looks. Its address, the cache and diagnostics are under Advanced.
struct SettingsView: View {
    let model: AppModel
    @Environment(\.dismiss) private var dismiss
    @AppStorage(Appearance.key) private var appearance = Appearance.automatic
    @AppStorage("sidebarOrderingHost") private var orderingHost = ""
    @State private var confirmForget = false

    var body: some View {
        NavigationStack {
            Form {
                if let pairing = model.pairing {
                    Section("River Pilot") {
                        LabeledContent("Paired with", value: pairing.hostName)
                        NavigationLink("Pair with another River Pilot") {
                            PairingView(model: model, replacing: true)
                        }
                        Button("Forget this River Pilot", role: .destructive) { confirmForget = true }
                            .accessibilityIdentifier("forget-river-pilot")
                    }
                    .confirmationDialog(
                        "Forget \(pairing.hostName)?", isPresented: $confirmForget, titleVisibility: .visible
                    ) {
                        Button("Forget", role: .destructive) {
                            Task {
                                await model.forget()
                                dismiss()
                            }
                        }
                    } message: {
                        Text("This phone unpairs from \(pairing.hostName) and must pair again to connect.")
                    }
                }
                Section {
                    if model.store.hosts.isEmpty {
                        Text("Open River Pilot on the computer this iPhone is paired with.").foregroundStyle(.secondary)
                    }
                    ForEach(model.store.hosts.sorted { $0.id < $1.id }) { host in
                        Button {
                            orderingHost = host.id
                        } label: {
                            HStack(spacing: 10) {
                                Circle().fill(host.online ? Theme.Palette.success : Theme.Palette.subtle).frame(width: 8, height: 8)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(host.name).foregroundStyle(.primary)
                                    Text(hostDetail(host)).font(.footnote).foregroundStyle(.secondary)
                                }
                                Spacer()
                                if host.id == shownHost?.id, model.store.hosts.count > 1 {
                                    Image(systemName: "checkmark").font(.footnote.weight(.semibold)).foregroundStyle(.primary)
                                }
                            }
                        }
                        .accessibilityAddTraits(host.id == shownHost?.id ? .isSelected : [])
                    }
                } header: {
                    Text("Computers")
                } footer: {
                    if model.store.hosts.count > 1 { Text("Threads shows the list of the computer with the tick.") }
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

    private var shownHost: HostState? {
        let hosts = model.store.hosts.sorted { $0.id < $1.id }
        return hosts.first { $0.id == orderingHost } ?? hosts.first
    }

    private func hostDetail(_ host: HostState) -> String {
        let threads = host.snapshot?.threads.filter { $0.placement == .active }.count
        if host.online {
            return ["Online", threads.map { $0 == 1 ? "1 thread" : "\($0) threads" }].compactMap { $0 }.joined(separator: " · ")
        }
        return "Last seen \(host.lastSeen.formatted(.relative(presentation: .named)))"
    }
}

/// The developer's details: the paired River Pilot's address and pin, the cache,
/// and what went wrong, in full.
struct AdvancedSettingsView: View {
    let model: AppModel
    @State private var cacheBytes: Int64?
    @State private var clearing = false
    @State private var clearFailed = false

    var body: some View {
        Form {
            if let pairing = model.pairing {
                Section("River Pilot") {
                    if let iroh = pairing.iroh, pairing.movedToIroh {
                        LabeledContent("Computer id", value: String(iroh.endpointId.prefix(16)))
                        LabeledContent("Path", value: pathLabel)
                            .accessibilityIdentifier("connection-path")
                        LabeledContent("Relay", value: model.endpointDiagnostics?.homeRelay ?? "none")
                        if let error = model.endpointDiagnostics?.lastError {
                            LabeledContent("Last error", value: error)
                        }
                    } else if let url = pairing.url {
                        LabeledContent("Address", value: address(url))
                    }
                    LabeledContent("Connection", value: connectionLabel)
                    LabeledContent(
                        "Encryption",
                        value: pairing.movedToIroh
                            ? "QUIC with TLS 1.3, to this River Pilot’s endpoint key" : "TLS, pinned to this River Pilot’s certificate")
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
                    Text("The cache could not be cleared. The reason is under Diagnostics.").font(.footnote).foregroundStyle(Theme.Palette.error)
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
                    model.store.reconnectNow()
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

    private var pathLabel: String {
        guard let path = model.connectionPath else { return "—" }
        switch path.kind {
        case .direct: return "Iroh, direct · \(path.remote)"
        case .relayed: return "Iroh, relayed via \(URL(string: path.remote)?.host() ?? path.remote)"
        case .none: return "Iroh, no path yet"
        }
    }

    private var connectionLabel: String {
        switch model.store.connection {
        case .connecting: "connecting"
        case .open: "connected"
        case .offline(let reason): "offline — \(reason)"
        }
    }
}

/// What a computer being out of reach means, and what to check.
struct OfflineSheet: View {
    let model: AppModel
    @Environment(\.dismiss) private var dismiss
    @AppStorage("sidebarOrderingHost") private var orderingHost = ""

    var body: some View {
        let hosts = model.store.hosts.sorted { $0.id < $1.id }
        let host = hosts.first { $0.id == orderingHost } ?? hosts.first
        let keeps = host?.snapshot?.capabilities?.commands == true
        NavigationStack {
            VStack(alignment: .leading, spacing: 16) {
                Text(
                    [
                        host.map { "Last seen \($0.lastSeen.formatted(.relative(presentation: .named)))." },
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
                    model.store.reconnectNow()
                    model.store.resync()
                    dismiss()
                } label: {
                    Text("Try again").frame(maxWidth: .infinity)
                }
                .buttonStyle(InkButtonStyle())
                .accessibilityIdentifier("try-again")
            }
            .padding(Theme.Metrics.margin)
            .background(Theme.Palette.card)
            .navigationTitle(host.map { "\($0.name) is not reachable" } ?? "Not connected")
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
