import Foundation
import Observation
import RiverPilotKit
import SwiftUI
import os

/// What waits on the user across every paired computer, kept for one store:
/// each computer's last `needs` rows, and the requests answered here that
/// their computer has not yet said are settled. The questions and approvals
/// come from the store's snapshots, which are always current; this adds the
/// pull requests, the things to do by hand, and the decisions.
@Observable
final class NeedsCenter {
    private static let log = Logger(subsystem: "ai.river.pilot", category: "needs")
    /// How long an answered request stays hidden while its computer still lists it.
    private static let settledFor: TimeInterval = 60
    private static let centers = NSMapTable<ThreadStore, NeedsCenter>.weakToStrongObjects()

    /// The one center of `store`, made on first use.
    static func of(_ store: ThreadStore) -> NeedsCenter {
        if let center = centers.object(forKey: store) { return center }
        let center = NeedsCenter()
        centers.setObject(center, forKey: store)
        return center
    }

    private(set) var needs: [String: [NeedRow]] = [:]
    /// Cached rows stay readable after a failed refresh, but cannot authorize a merge.
    private var replyGenerations: [String: Int] = [:]
    private var replyRevision = 0
    private(set) var settled: [String: Date] = [:]
    /// The first `needs` replies are still on their way.
    private(set) var loading = false
    private var asked = false
    private var refreshes = 0

    /// Every open request, most pressing first.
    func rows(store: ThreadStore) -> [InboxNeed] {
        NeedsInbox.rows(hosts: store.hosts, needs: needs, settled: Set(settled.keys))
    }

    /// How many requests are open, for a badge. It reads the snapshots'
    /// open items and the rows kept here: no transcript, no call.
    func count(store: ThreadStore) -> Int {
        NeedsInbox.count(hosts: store.hosts, needs: needs, settled: Set(settled.keys))
    }

    /// What a refresh depends on: a computer coming within reach, a new
    /// snapshot of one, a change in what its threads wait on, or its own word
    /// that its needs changed, which one request taking another's place moves alone.
    static func sources(_ store: ThreadStore) -> [String] {
        let hosts = store.hosts.map { host in
            let open = host.snapshot?.items.count(where: \.isPendingRequest) ?? 0
            let waiting = host.snapshot?.threads.count { $0.status == .waiting } ?? 0
            return "\(host.id)/\(store.hasCurrentSnapshot(host.id))/\(host.syncGeneration)/\(open)/\(waiting)"
        }
        return ["needs/\(store.needsRevision)"] + hosts
    }

    /// Asks every computer within reach what waits on the user. A computer
    /// that does not answer keeps the rows it gave before.
    func refresh(store: ThreadStore) async {
        let hosts = store.hosts.filter { store.hasCurrentSnapshot($0.id) }
        let revision = store.needsRevision
        refreshes += 1
        let refresh = refreshes
        if !asked { loading = true }
        replyGenerations.removeAll()
        replyRevision = revision
        let known = Set(store.hosts.map(\.id))
        needs = needs.filter { known.contains($0.key) }
        // Restore each computer's approvals as it replies, even if another never answers.
        let calls = hosts.map { source in
            let host = source.id
            return Task {
                do {
                    let raw = try await store.call(host: host, "needs")
                    let rows = try await Task.detached(priority: .userInitiated) {
                        try raw.decode(NeedsReply.self).needs
                    }.value
                    guard refresh == refreshes, store.host(host)?.syncGeneration == source.syncGeneration else { return }
                    needs[host] = rows
                    replyGenerations[host] = source.syncGeneration
                    prune(store: store)
                } catch {
                    Self.log.debug("needs of \(host, privacy: .public): \(String(describing: error), privacy: .public)")
                }
            }
        }
        for call in calls { await call.value }
        guard refresh == refreshes else { return }
        asked = true
        loading = false
        prune(store: store)
    }

    /// Drops the answered requests their computers no longer list, and the
    /// ones still listed a minute on, which show again.
    private func prune(store: ThreadStore) {
        guard !settled.isEmpty else { return }
        let listed = Set(NeedsInbox.rows(hosts: store.hosts, needs: needs).map(\.id))
        let now = Date()
        settled = settled.filter { listed.contains($0.key) && now.timeIntervalSince($0.value) < Self.settledFor }
    }

    private func settle(_ need: InboxNeed, store: ThreadStore) {
        settled[need.id] = Date()
        Task { await refresh(store: store) }
    }

    // MARK: - Answers

    /// Marks something the user did by hand as done (`complete_need`).
    func complete(_ need: InboxNeed, store: ThreadStore) async throws {
        try await act("complete_need", need, store: store)
    }

    /// Puts a need aside without answering it (`dismiss_need`).
    func dismiss(_ need: InboxNeed, store: ThreadStore) async throws {
        try await act("dismiss_need", need, store: store)
    }

    private func act(_ action: String, _ need: InboxNeed, store: ThreadStore) async throws {
        guard let row = need.row else { return }
        var fields: [String: JSONValue] = ["action": .string(action), "id": .string(need.threadId), "need": .string(row.id)]
        if let version = row.version, !version.isEmpty { fields["version"] = .string(version) }
        _ = try await store.call(host: need.hostId, "act", args: ["action": .object(fields)])
        settle(need, store: store)
    }

    struct MergeOffer {
        let need: InboxNeed
        let pull: HostedPR
    }

    func offer(_ need: InboxNeed, store: ThreadStore) throws(DashboardError) -> MergeOffer {
        guard let row = need.row, settled[need.id] == nil, replyRevision == store.needsRevision,
              let generation = replyGenerations[need.hostId], store.host(need.hostId)?.syncGeneration == generation,
              needs[need.hostId]?.contains(row) == true else { throw .mergeBlocked("Status unavailable") }
        let pull = try store.dashboard.mergeCandidate(for: need, store: store)
        return MergeOffer(need: need, pull: pull)
    }

    /// The dialog can outlive either the request or the dashboard copy it showed.
    @discardableResult
    func merge(_ confirmation: MergeOffer, method: MergeMethod, store: ThreadStore) async throws -> Bool {
        let need = confirmation.need
        let current = try offer(need, store: store)
        guard current.pull == confirmation.pull,
              let task = store.dashboard.merge(confirmation.pull, method: method, store: store)
        else { throw DashboardError.mergeBlocked("Status unavailable") }
        let reply = try await task.value
        settle(need, store: store)
        return reply.outcome == .merged
    }
}

private struct NeedsTrackerLeaf: View {
    let store: ThreadStore

    var body: some View {
        Color.clear
            .frame(width: 0, height: 0)
            .allowsHitTesting(false)
            .accessibilityHidden(true)
            .task(id: NeedsCenter.sources(store)) {
                await NeedsCenter.of(store).refresh(store: store)
            }
    }
}

extension View {
    /// Keeps `store`'s open requests current inside an isolated leaf view so the
    /// parent shell (`RootView`) never subscribes to `store.hosts`.
    func tracksNeeds(_ store: ThreadStore) -> some View {
        background { NeedsTrackerLeaf(store: store) }
    }
}
