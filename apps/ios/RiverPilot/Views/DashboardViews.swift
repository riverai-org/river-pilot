import RiverPilotKit
import SwiftUI

/// Every open pull request the hosts track, grouped by what happens next,
/// the desktop's groups. Only Ready to merge asks anything of the user.
struct PullRequestsView: View {
    let model: AppModel
    @State private var scrolled = false

    var body: some View {
        let rows = model.dashboard.pullRequests(store: model.store)
        let stages = Dictionary(grouping: rows, by: \.pr.stage)
        let ready = stages[.ready] ?? [], blocked = stages[.blocked] ?? [], inFlight = stages[.inFlight] ?? []
        let parts = [
            BarPart(id: "ready", count: ready.count, color: Theme.Palette.success, phrase: "\(ready.count) ready"),
            BarPart(id: "blocked", count: blocked.count, color: Theme.Palette.error, phrase: "\(blocked.count) blocked"),
            BarPart(id: "flight", count: inFlight.count, color: Theme.Palette.accent, phrase: "\(inFlight.count) in flight"),
        ].filter { $0.count > 0 }
        ScrollView {
            VStack(alignment: .leading, spacing: 0) {
                RootHeader(
                    label: "Pull requests",
                    headline: rows.isEmpty ? "No open pull requests" : ready.isEmpty ? "Nothing to merge" : "\(ready.count) ready to merge",
                    bar: parts, key: parts,
                    note: rows.isEmpty ? DashboardAvailability.note(model: model) : nil)
                DashboardAvailability(model: model)
                if !ready.isEmpty {
                    SectionLabel(title: "Ready to merge", detail: "\(ready.count)")
                    VStack(spacing: 0) {
                        ForEach(ready) { hosted in
                            RowDivider(first: hosted.id == ready.first?.id)
                            PullRequestRow(model: model, hosted: hosted)
                        }
                    }
                    .riverPilotCard()
                    .padding(.bottom, 30)
                }
                group("Blocked", blocked)
                group("In flight", inFlight)
                if model.dashboard.snapshots.values.contains(where: { $0.totalPRs > $0.prs.count || $0.truncated }) {
                    Text("Showing the most recent pull requests from each computer.")
                        .font(.footnote).foregroundStyle(Theme.Palette.muted)
                }
            }
            .padding(.horizontal, Theme.Metrics.margin)
        }
        .contentMargins(.bottom, Theme.Metrics.dockClearance, for: .scrollContent)
        .onScrolledPastHeader($scrolled)
        .refreshable { await model.dashboard.refresh(store: model.store) }
        .rootChrome(model: model, title: "Pull requests", scrolled: scrolled)
    }

    @ViewBuilder
    private func group(_ title: String, _ rows: [HostedPR]) -> some View {
        if !rows.isEmpty {
            SectionLabel(title: title, detail: "\(rows.count)")
            VStack(spacing: 0) {
                ForEach(rows) { hosted in
                    RowDivider(first: hosted.id == rows.first?.id)
                    PullRequestRow(model: model, hosted: hosted, plain: true)
                }
            }
            .padding(.bottom, 30)
        }
    }
}

/// A pull request: its title, number and project, then pills for checks,
/// review and queue. A tap opens it on GitHub; its thread is in the menu.
struct PullRequestRow: View {
    let model: AppModel
    let hosted: HostedPR
    var detail: String?
    var plain = false
    @Environment(\.openURL) private var openURL

    var body: some View {
        let pr = hosted.pr
        Button {
            if let url = pr.gitHubURL {
                openURL(url)
            } else {
                model.push(.thread(hosted.threadKey))
            }
        } label: {
            HStack(alignment: .top, spacing: 10) {
                Image(systemName: "arrow.triangle.pull")
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(pr.stage.tint)
                    .frame(width: 16)
                    .padding(.top, 3)
                VStack(alignment: .leading, spacing: 3) {
                    Text(pr.title.isEmpty ? "Pull request" : pr.title)
                        .font(Theme.Typeface.rowTitle)
                        .foregroundStyle(.primary)
                        .multilineTextAlignment(.leading)
                        .lineLimit(2)
                    Text([pr.number.map { "#\($0)" }, detail ?? pr.threadTitle].compactMap { $0 }.joined(separator: " · "))
                        .font(Theme.Typeface.detail)
                        .foregroundStyle(Theme.Palette.muted)
                        .lineLimit(1)
                    let badges = detail == nil ? pr.badges : pr.badges.filter { $0.tone == .good }
                    if !badges.isEmpty {
                        FlowLayout { ForEach(badges, id: \.self) { Pill(badge: $0) } }
                            .padding(.top, 4)
                    }
                }
                Spacer(minLength: 8)
                Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(Theme.Palette.subtle).padding(.top, 3)
            }
            .padding(.horizontal, plain ? 2 : 14)
            .padding(.vertical, 12)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .contextMenu {
            Button("Open thread", systemImage: "bubble.left") { model.push(.thread(hosted.threadKey)) }
            if let url = URL(string: pr.url) {
                Button("Copy link", systemImage: "link") { UIPasteboard.general.url = url }
            }
        }
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("pr-\(pr.id)")
    }
}

extension PullRequestStage {
    /// The colour of a pull request's icon: green ready, red blocked, grey in flight.
    var tint: Color {
        switch self {
        case .ready: Theme.Palette.success
        case .blocked: Theme.Palette.error
        case .inFlight: Theme.Palette.muted
        }
    }
}

extension DashboardPR {
    /// The pull request's page, when it is one on GitHub; nothing else is opened.
    var gitHubURL: URL? {
        guard let url = URL(string: url), url.scheme == "https", url.host == "github.com" else { return nil }
        return url
    }
}

/// What Search shows before anything is typed: every result the hosts
/// recorded, newest first, by day.
struct RecentResults: View {
    let model: AppModel

    private var rows: [HostedHistory] {
        HostedHistory.merged(model.store.hosts.flatMap { host in
            (model.dashboard.snapshot(for: host, store: model.store)?.history ?? []).map { HostedHistory(hostId: host.id, entry: $0) }
        })
    }

    var body: some View {
        let rows = rows
        let days = Dictionary(grouping: rows) { Calendar.current.startOfDay(for: $0.entry.date ?? .distantPast) }
        VStack(alignment: .leading, spacing: 0) {
            DashboardAvailability(model: model)
            if rows.isEmpty {
                ContentUnavailableView(
                    "No results yet", systemImage: "clock",
                    description: Text("What your threads finish is recorded here."))
            }
            ForEach(days.keys.sorted(by: >), id: \.self) { day in
                let entries = days[day] ?? []
                SectionLabel(title: Self.dayTitle(day), detail: day == .distantPast ? nil : day.formatted(.dateTime.weekday(.wide).day().month()))
                VStack(spacing: 0) {
                    ForEach(entries) { hosted in
                        RowDivider(first: hosted.id == entries.first?.id, inset: 26)
                        Button { model.push(.thread(hosted.key)) } label: { ResultRow(entry: hosted.entry) }
                            .buttonStyle(.plain)
                    }
                }
                .padding(.bottom, 26)
            }
            if model.dashboard.snapshots.values.contains(where: { $0.moreHistory || $0.truncated }) {
                Text("Recent results. Open a thread for its full history.")
                    .font(.footnote).foregroundStyle(Theme.Palette.muted)
            }
        }
        .accessibilityIdentifier("recent-results")
    }

    /// Today, Yesterday, then how many days ago: a day counted from midnight
    /// read as "17 hours ago" for today.
    private static func dayTitle(_ day: Date) -> String {
        let calendar = Calendar.current
        let today = calendar.startOfDay(for: .now)
        let days = calendar.dateComponents([.day], from: day, to: today).day ?? 0
        let relative = RelativeDateTimeFormatter()
        relative.dateTimeStyle = .named
        relative.unitsStyle = .full
        return relative.localizedString(from: DateComponents(day: -days)).capitalized(with: .current)
    }
}

/// Says which Macs need an update to list pull requests and results.
struct DashboardAvailability: View {
    let model: AppModel

    static func note(model: AppModel) -> String {
        let loaded = model.store.hosts.contains { model.dashboard.snapshots[$0.id] != nil }
        return loaded ? "Updates arrive while the app is open." : "Your computers keep a shared record of pull requests and results."
    }

    var body: some View {
        let unsupported = model.store.hosts.filter { $0.snapshot != nil && $0.snapshot?.capabilities?.dashboard != true }
        ForEach(unsupported) { host in
            Label("Update River Pilot on \(host.name) to see its pull requests and results.", systemImage: "arrow.down.circle")
                .font(.footnote).foregroundStyle(Theme.Palette.muted)
                .padding(.bottom, 16)
        }
    }
}
