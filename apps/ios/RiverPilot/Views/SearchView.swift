import RiverPilotKit
import SwiftUI

/// One search over what the phone holds: thread titles, pull requests and
/// recorded results, grouped by kind. Before anything is typed it lists the
/// recent results, newest first, so looking back is one tab.
struct SearchView: View {
    let model: AppModel
    @State private var query = ""
    @State private var scrolled = false
    @FocusState private var focused: Bool

    var body: some View {
        let store = model.store
        let history = store.hosts.flatMap { host in
            (model.dashboard.snapshot(for: host, store: store)?.history ?? []).map { HostedHistory(hostId: host.id, entry: $0) }
        }
        let results = SearchResults(
            query, threads: Fleet.threads(hosts: store.hosts, backlog: true),
            pullRequests: model.dashboard.pullRequests(store: store), history: history)
        let searching = !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                RootHeader(
                    label: "Search",
                    headline: !searching ? "Search" : results.count == 1 ? "1 result" : "\(results.count) results",
                    note: searching ? nil : "Thread titles, pull requests and results.")
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass").foregroundStyle(Theme.Palette.muted)
                    TextField("Search", text: $query)
                        .focused($focused)
                        .submitLabel(.search)
                        .autocorrectionDisabled()
                        .textInputAutocapitalization(.never)
                        .accessibilityIdentifier("search-field")
                    if !query.isEmpty {
                        Button { query = "" } label: {
                            Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.Palette.subtle)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("Clear")
                    }
                }
                .padding(.horizontal, 14)
                .frame(height: 44)
                .background(Color.primary.opacity(0.06), in: Capsule())
                .padding(.bottom, 26)
                if !searching {
                    RecentResults(model: model)
                } else if results.isEmpty {
                    ContentUnavailableView.search(text: query)
                }
                if !results.threads.isEmpty {
                    SectionLabel(title: "Threads", detail: "\(results.threads.count)")
                    VStack(spacing: 0) {
                        ForEach(results.threads) { thread in
                            RowDivider(first: thread.id == results.threads.first?.id, inset: 26)
                            Button { model.push(.thread(thread.key)) } label: {
                                FleetRow(thread: thread, detail: detail(thread), chevron: true, plain: true)
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .padding(.bottom, 28)
                }
                if !results.pullRequests.isEmpty {
                    SectionLabel(title: "Pull requests", detail: "\(results.pullRequests.count)")
                    VStack(spacing: 0) {
                        ForEach(results.pullRequests) { hosted in
                            RowDivider(first: hosted.id == results.pullRequests.first?.id)
                            PullRequestRow(model: model, hosted: hosted, plain: true)
                        }
                    }
                    .padding(.bottom, 28)
                }
                if !results.history.isEmpty {
                    SectionLabel(title: "Results", detail: "\(results.history.count)")
                    VStack(spacing: 0) {
                        ForEach(results.history) { hosted in
                            RowDivider(first: hosted.id == results.history.first?.id, inset: 26)
                            Button { model.push(.thread(hosted.key)) } label: { ResultRow(entry: hosted.entry) }
                                .buttonStyle(.plain)
                        }
                    }
                    .padding(.bottom, 28)
                }
            }
            .padding(.horizontal, Theme.Metrics.margin)
        }
        .scrollDismissesKeyboard(.interactively)
        .contentMargins(.bottom, Theme.Metrics.dockClearance, for: .scrollContent)
        .onScrolledPastHeader($scrolled)
        .rootChrome(model: model, title: "Search", scrolled: scrolled)
        .refreshable { await model.dashboard.refresh(store: model.store) }
    }

    private func detail(_ thread: FleetThread) -> String {
        [thread.warpName, thread.activity.label ?? (thread.thread.placement == .backlog ? "In the backlog" : nil)]
            .compactMap { $0 }.joined(separator: " · ")
    }
}
