import Foundation

public struct InboxQuestion: Identifiable, Hashable, Sendable {
    public let hostId: String
    public let hostName: String
    public let threadTitle: String
    public let item: Item

    public var id: String { "\(hostId)/\(item.threadId)/\(item.id)" }
    public var threadKey: ThreadKey { ThreadKey(host: hostId, thread: item.threadId) }
}

public enum QuestionInbox {
    public static func rows(hosts: [HostState]) -> [InboxQuestion] {
        hosts.flatMap { host -> [InboxQuestion] in
            guard let snapshot = host.snapshot else { return [] }
            let titles = Dictionary(snapshot.threads.map { ($0.id, $0.title) }, uniquingKeysWith: { first, _ in first })
            return snapshot.items.filter { $0.isPendingRequest && titles[$0.threadId] != nil }.map {
                InboxQuestion(hostId: host.id, hostName: host.name, threadTitle: titles[$0.threadId] ?? "Thread", item: $0)
            }
        }.sorted {
            if $0.item.at != $1.item.at { return ($0.item.at ?? "") < ($1.item.at ?? "") }
            return $0.id < $1.id
        }
    }
}
