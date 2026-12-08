import Foundation
import Observation

@MainActor
@Observable
public final class DashboardStore {
    public private(set) var snapshots: [String: MobileDashboard] = [:]
    public private(set) var loading: Set<String> = []
    public private(set) var errors: [String: String] = [:]

    static let settledLimit = 1000

    public init() {}

    public func snapshot(for host: HostState, store: ThreadStore) -> MobileDashboard? {
        snapshots[host.id]?.visible(in: store, sourceHost: host.id)
    }

    /// The newest copy of each open PR across hosts, unless a host saw it
    /// merged or closed after that copy was checked: the rule the desktop
    /// status board applies to its linked hosts.
    public func pullRequests(store: ThreadStore) -> [HostedPR] {
        var byURL: [String: HostedPR] = [:]
        for host in store.hosts.sorted(by: { $0.id < $1.id }) {
            for pr in snapshot(for: host, store: store)?.prs ?? [] {
                if let previous = byURL[pr.url], (previous.pr.lastCheckedAt ?? "") >= (pr.lastCheckedAt ?? "") { continue }
                byURL[pr.url] = HostedPR(hostId: host.id, pr: pr)
            }
        }
        let settled = Dictionary(snapshots.values.flatMap { $0.settled ?? [] }.map { ($0.url, $0) }, uniquingKeysWith: {
            ($0.lastCheckedAt ?? "") >= ($1.lastCheckedAt ?? "") ? $0 : $1
        })
        return byURL.values
            .filter { settled[$0.pr.url]?.settles($0.pr) != true }
            .sorted { $0.pr.url < $1.pr.url }
    }

    private var openURLs: Set<String> {
        Set(snapshots.values.flatMap { $0.prs.map(\.url) })
    }

    public func follow(store: ThreadStore) async {
        var previous: RefreshKey?
        var refreshedAt = Date.distantPast
        while !Task.isCancelled {
            let key = RefreshKey(
                connection: store.connection,
                hostConnections: store.hostConnections,
                revision: store.dashboardRevision,
                loading: loading,
                hosts: store.hosts.map { HostRevision(id: $0.id, online: $0.online, generation: $0.syncGeneration) })
            if key != previous || Date().timeIntervalSince(refreshedAt) >= 30 {
                previous = key
                refreshedAt = Date()
                await refresh(store: store)
            }
            do { try await Task.sleep(for: .seconds(1)) } catch { return }
        }
    }

    private struct RefreshKey: Equatable {
        let connection: ConnectionState
        let hostConnections: [String: ConnectionState]
        let revision: Int
        let loading: Set<String>
        let hosts: [HostRevision]
    }

    private struct HostRevision: Equatable {
        let id: String
        let online: Bool
        let generation: Int
    }

    /// Asks every online host for its dashboard and to settle the open PR
    /// URLs held from all hosts. When an answer lists a URL no host was
    /// asked about, every host is asked once more, so a merge one host saw
    /// retires an open copy another host listed in the same refresh.
    public func refresh(store: ThreadStore) async {
        var asked: Set<String>?
        for _ in 0..<2 {
            let open = openURLs
            if let asked, open.isSubset(of: asked) { return }
            asked = open
            let hosts = store.hosts.filter {
                store.connectionState(for: $0.id) == .open && $0.online && $0.snapshot?.capabilities?.dashboard == true
            }
            guard !hosts.isEmpty else { return }
            let urls = open.sorted()
            let batches = stride(from: 0, to: max(urls.count, 1), by: 1000).map { start in
                Array(urls[start..<min(start + 1000, urls.count)])
            }
            await withTaskGroup(of: Void.self) { group in
                for host in hosts {
                    group.addTask {
                        for batch in batches {
                            guard !Task.isCancelled else { return }
                            await self.refresh(host: host, open: batch, store: store)
                        }
                    }
                }
            }
        }
    }

    private func refresh(host: HostState, open: [String], store: ThreadStore) async {
        guard loading.insert(host.id).inserted else { return }
        defer { loading.remove(host.id) }
        do {
            var result = try await store.dashboard(host: host.id, open: open)
            guard !Task.isCancelled, let current = store.host(host.id), current.syncGeneration == host.syncGeneration else { return }
            let observations = (snapshots[host.id]?.settled ?? []) + (result.settled ?? [])
            var settled = Dictionary(observations.map { ($0.url, $0) }, uniquingKeysWith: {
                ($0.lastCheckedAt ?? "") >= ($1.lastCheckedAt ?? "") ? $0 : $1
            }).values.sorted { $0.url < $1.url }
            if settled.count > Self.settledLimit {
                let listed = openURLs.union(result.prs.map(\.url))
                settled.removeAll { !listed.contains($0.url) }
            }
            result.settled = settled
            snapshots[host.id] = result.visible(in: store, sourceHost: current.id)
            errors[host.id] = nil
        } catch {
            guard !Task.isCancelled else { return }
            errors[host.id] = error.localizedDescription
        }
    }
}

public enum DashboardError: Error {
    case unsupported
}
