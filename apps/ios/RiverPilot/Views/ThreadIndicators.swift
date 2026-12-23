import RiverPilotKit
import SwiftUI

/// Rebuild the open thread's family off the main actor when sidebar rows
/// change, not when the transcript scrolls or a tool streams more text.
nonisolated struct ThreadFamilyQuery: Equatable, Sendable {
    let key: ThreadKey
    let hosts: [HostState]
    let orderingHost, preferredOrderingHost: String?
    let liveHosts: Set<String>

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.key == rhs.key && lhs.orderingHost == rhs.orderingHost && lhs.preferredOrderingHost == rhs.preferredOrderingHost
            && lhs.liveHosts == rhs.liveHosts && lhs.hosts.elementsEqual(rhs.hosts) { a, b in
                a.id == b.id && a.online == b.online && a.snapshot?.threads == b.snapshot?.threads
                    && a.snapshot?.sidebarThreads == b.snapshot?.sidebarThreads && a.snapshot?.retiredTitles == b.snapshot?.retiredTitles
            }
    }

    func resolve() -> ChildWork? {
        ThreadGrouping.familyRow(
            for: key, hosts: hosts, orderingHost: orderingHost, preferredOrderingHost: preferredOrderingHost, liveHosts: liveHosts)?.childWork
    }
}

/// Both the sidebar and the open thread describe the mark they actually draw.
struct ThreadIndicators {
    let thread: RiverPilotThread
    let mark: ThreadMark
    let requests: Int
    let label: String

    static func liveHosts(_ store: ThreadStore) -> Set<String> {
        Set(store.hosts.compactMap { connectionLabel(store: store, host: $0.id) == nil ? $0.id : nil })
    }

    static func liveHostsNonReactive(_ store: ThreadStore) -> Set<String> {
        Set(store.nonReactiveHosts.compactMap { connectionLabelNonReactive(store: store, host: $0.id) == nil ? $0.id : nil })
    }

    static func connectionLabel(store: ThreadStore, host: String) -> String? {
        guard let owner = store.host(host), owner.online, !owner.hubCopy, store.connectionState(for: host) == .open else {
            return "Computer offline"
        }
        if owner.error != nil { return "Sync error" }
        return store.hasCurrentSnapshot(host) && !store.isSyncing(host: host) ? nil : "Syncing…"
    }

    static func connectionLabelNonReactive(store: ThreadStore, host: String) -> String? {
        guard let owner = store.nonReactiveHost(host), owner.online, !owner.hubCopy, store.connectionState(for: host) == .open else {
            return "Computer offline"
        }
        if owner.error != nil { return "Sync error" }
        return store.hasCurrentSnapshotNonReactive(host) && !store.isSyncingNonReactive(host: host) ? nil : "Syncing…"
    }

    init(
        thread: RiverPilotThread, row: ThreadRow?, snapshot: Snapshot?, silent: Bool,
        connection: String? = nil, children: ChildWork? = nil
    ) {
        self.thread = thread
        let alerts = row?.alerts ?? snapshot?.alerts[thread.id] ?? 0
        requests = row?.requestCount ?? snapshot?.requestCounts[thread.id] ?? 0
        mark = ThreadMark(thread, alerts: alerts, children: row?.childWork ?? children, silent: silent, live: connection == nil)
        let flag = thread.indicator
        let wake = flag?.sleepUntil.map(Self.time)
        let status: String = switch mark.state {
        case .running:
            if thread.waitingOnTools == true, let count = thread.runningTools?.count, count > 0 {
                count == 1 ? "Waiting on 1 tool" : "Waiting on \(count) tools"
            } else { "Working" }
        case .waiting: thread.status == .idle ? (alerts == 1 ? "1 undismissed alert" : "\(alerts) undismissed alerts") : "Needs you"
        case .delegating: thread.status == .idle ? "Waiting on delegated work" : Self.waitingOn(thread, snapshot)
        case .unread: "Unread"
        case .idle: thread.delegation == "finished" ? "Finished" : "Idle"
        case .cached: connection ?? "Offline"
        case .stopped: "Stopped"
        case .failed: "Failed"
        case .disconnected: "Disconnected"
        case .armed: "Persistent · armed"
        case .cooldown: "Persistent · quota cooldown"
        case .paused: "Persistent · paused"
        case .silent: "Computer not responding"
        case .sleeping: wake.map { "Sleeping until \($0)" } ?? "Sleeping"
        case .openTask: "Idle with an open task"
        case .blocked: "Delegated work needs attention"
        case .ready: "Subagents awaiting review"
        case .review: "Awaiting parent review"
        case .draft: "Unsent draft"
        case .workLeft: Self.waitingFor(flag?.waitingFor, snapshot)
        }
        var parts = [status]
        if let wake, mark.state == .armed || mark.state == .cooldown { parts.append("Next tick \(wake)") }
        if thread.unread && mark.state != .unread { parts.append("Unread") }
        if thread.isPersistent && ![.armed, .cooldown, .paused].contains(mark.state) { parts.append("Persistent") }
        if let wake, flag?.pending == true { parts.append("Sleep after reply · \(wake)") }
        if let reminder = flag?.reminderAt { parts.append("Reminder \(Self.time(reminder))") }
        if let hold = flag?.hold { parts.append("Hold: \(hold)") }
        label = parts.joined(separator: " · ")
    }

    private static func time(_ value: String) -> String {
        ISODate.parse(value)?.formatted(date: .numeric, time: .shortened) ?? value
    }

    private static func waitingFor(_ waiting: WaitingFor?, _ snapshot: Snapshot?) -> String {
        if let id = waiting?.thread {
            let name = snapshot?.threads.first { $0.id == id }?.title ?? snapshot?.sidebarThreads?.first { $0.id == id }?.title
            guard let title = name, !title.isEmpty else { return "Waiting" }
            return "Waiting on \(title)"
        }
        if let text = waiting?.text { return "Waiting for \(text)" }
        guard let prs = waiting?.prs, !prs.isEmpty else { return "Waiting" }
        return "Waiting to merge PR " + prs.map { "#\($0)" }.joined(separator: ", ")
    }

    private static func waitingOn(_ thread: RiverPilotThread, _ snapshot: Snapshot?) -> String {
        let targets = snapshot?.outstandingRequests?.filter { $0.callerId == thread.id }.map(\.threadId) ?? []
        guard let id = targets.first else { return "Waiting on threads" }
        let name = snapshot?.threads.first { $0.id == id }?.title ?? snapshot?.sidebarThreads?.first { $0.id == id }?.title
        let count = Set(targets).count
        guard let title = name, !title.isEmpty else { return "Waiting on threads" }
        return count == 1 ? "Waiting on \(title)" : "Waiting on \(title) and \(count - 1) more"
    }

    var accessibilityLabel: String {
        let state = label.prefix(1).lowercased() + label.dropFirst()
        var parts = [thread.title.isEmpty ? "Untitled" : thread.title, state]
        if thread.delegate == true { parts.append("Chief of Staff") }
        if thread.indicator?.privateThread == true { parts.append("Private thread") }
        if thread.indicator?.published == true { parts.append("Published to team") }
        if thread.role?.kind == "reviewer" { parts.append("Reviewer") }
        if thread.placement == .backlog { parts.append("Backlog") }
        if thread.placement == .retired { parts.append("Retired") }
        if requests > 0 { parts.append(requests == 1 ? "1 request needs you" : "\(requests) requests need you") }
        return parts.joined(separator: ", ")
    }
}

/// No clock for the usual case. A quiet link or a fresh PR check needs
/// just one redraw when it crosses the desktop's threshold.
struct AtDeadline<Content: View>: View {
    let date: Date?
    @ViewBuilder let content: (Bool) -> Content

    var body: some View {
        if let date, date > .now {
            TimelineView(.explicit([Date.now, date])) { context in content(context.date >= date) }
        } else {
            content(date != nil)
        }
    }
}

struct ThreadFlags: View {
    let thread: RiverPilotThread

    var body: some View {
        if thread.delegate == true { DelegateMark() }
        if thread.indicator?.privateThread == true { Image(.threadPrivate) }
        if thread.indicator?.published == true { Image(.threadPublished) }
    }
}
