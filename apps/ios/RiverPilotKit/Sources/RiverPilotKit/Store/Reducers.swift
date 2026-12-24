import Foundation

/// Applies `river-pilot-event` payloads to a `Snapshot`, as `src/state.ts` does on
/// the desktop. The snapshot keeps only control items and in-flight tools;
/// transcript items live in `TranscriptReducer`.
public enum SnapshotReducer {
    public static func apply(_ state: Snapshot, metadataEvent event: RuntimeEvent) -> Snapshot {
        if (event.kind == "item" || event.kind == "notification"), let item = event.item, !item.isMetadata {
            guard item.kind == .tool else { return noting(event, item, in: state) }
            var next = state
            next.items.removeAll { $0.threadId == event.threadId && $0.id == item.id }
            return next.items.count == state.items.count ? state : next
        }
        var filtered = event
        if let items = event.items {
            filtered.items = items.filter(\.isMetadata)
        }
        return apply(state, event: filtered)
    }

    /// Keeps what a `notification` event says, for the phone's own notification of it: the
    /// agent's message and the priority it asked for, which no later snapshot or row repeats.
    private static func noting(_ event: RuntimeEvent, _ item: Item, in state: Snapshot) -> Snapshot {
        guard event.kind == "notification", item.kind == .assistant, item.state == .complete else { return state }
        var next = state
        next.notices = (state.notices ?? [:]).merging(
            [event.threadId: ThreadNotice(item: item.id, text: item.text, priority: event.priority)]
        ) { _, new in new }
        return next
    }

    public static func apply(_ initial: Snapshot, event: RuntimeEvent) -> Snapshot {
        if event.kind == "sidebar" { return SidebarReducer.apply(initial, event: event) }
        var state = initial
        if let outstanding = event.outstandingRequests {
            state.outstandingRequests = outstanding
        }
        if event.kind == "call" { return state }
        if event.kind == "retry" {
            let discarded = Set(event.discarded ?? [])
            if let idx = state.threads.firstIndex(where: { $0.id == event.threadId }),
               state.threads[idx].retry != event.retry
            {
                state.threads[idx].retry = event.retry
            }
            if !discarded.isEmpty {
                state.items.removeAll { $0.threadId == event.threadId && discarded.contains($0.id) }
            }
            return state
        }
        if event.kind == "threadDeleted" {
            state.alerts[event.threadId] = nil
            state.outstandingRequests = state.outstandingRequests?.filter {
                $0.callerId != event.threadId && $0.threadId != event.threadId
            }
            state.threads.removeAll { $0.id == event.threadId }
            state.retiredTitles?[event.threadId] = nil
            state.notices?[event.threadId] = nil
            if event.deleted == true { state.sidebarThreads?.removeAll { $0.id == event.threadId } }
            state.items.removeAll { $0.threadId == event.threadId }
            state.queued.removeAll { $0.threadId == event.threadId }
            return state
        }
        if let queued = event.queued {
            state.queued = state.queued.filter { $0.threadId != event.threadId } + queued
            return state
        }
        if let thread = event.thread {
            // A restored row supersedes the title-only retirement in the last snapshot.
            if thread.placement != .retired { state.retiredTitles?[thread.id] = nil }
            if let items = event.items {
                state.items = state.items.filter { $0.threadId != event.threadId } + items
            }
            if let existingIndex = state.threads.firstIndex(where: { $0.id == event.threadId }),
               state.threads[existingIndex].position == thread.position
            {
                if state.threads[existingIndex] != thread {
                    state.threads[existingIndex] = thread
                }
            } else {
                state.threads = (state.threads.filter { $0.id != event.threadId } + [thread]).sorted {
                    ($0.position ?? .max, $0.id) < ($1.position ?? .max, $1.id)
                }
            }
            return state
        }
        if let existingIndex = state.threads.firstIndex(where: { $0.id == event.threadId }) {
            var updated = state.threads[existingIndex]
            if event.kind == "compacting" { updated.compacting = event.compacting }
            if event.kind == "tools" {
                updated.runningTools = event.running
                updated.waitingOnTools = event.waiting
            }
            if let status = event.status {
                updated.status = status
                if !(status == .running || status == .waiting || status == .delegating) {
                    updated.compacting = false
                    updated.runningTools = []
                    updated.waitingOnTools = false
                }
            }
            if updated != state.threads[existingIndex] {
                state.threads[existingIndex] = updated
            }
        }
        if let item = event.item {
            let index = state.items.firstIndex { $0.id == item.id && $0.threadId == event.threadId }
            let previous = index.map { state.items[$0] }
            if let previous, previous.isControl, previous.state == .resolved { return initial }
            if item.kind == .system {
                let delta = (item.state != .resolved ? 1 : 0) - (previous?.kind == .system && previous?.state != .resolved ? 1 : 0)
                if delta != 0 {
                    let count = (state.alerts[event.threadId] ?? 0) + delta
                    state.alerts[event.threadId] = count == 0 ? nil : count
                }
            }
            if let index {
                var merged = item
                merged.at = state.items[index].at ?? item.at
                state.items[index] = merged
            } else {
                state.items.append(item)
            }
        }
        if let status = event.status, status.endsTurn {
            state.items = state.items.map { item in
                guard item.threadId == event.threadId else { return item }
                var updated = item
                if item.kind == .approval, item.state == .pending { updated.state = .resolved }
                if (item.kind == .reasoning || item.kind == .assistant), item.state == .running { updated.state = .complete }
                return updated
            }
        }
        return state
    }
}

/// Keeps one thread's transcript in `seq` order and applies live events to
/// it, as `src/transcripts.ts` does on the desktop.
public enum TranscriptReducer {
    public static func merge(_ current: [Item], _ incoming: [Item]) -> [Item] {
        var byId: [String: Item] = [:]
        var order: [String] = []
        for item in current {
            if byId[item.id] == nil { order.append(item.id) }
            byId[item.id] = item
        }
        for item in incoming {
            if byId[item.id] == nil { order.append(item.id) }
            byId[item.id] = mergeItem(byId[item.id], item)
        }
        return order.compactMap { byId[$0] }.sorted { ($0.seq ?? .max) < ($1.seq ?? .max) }
    }

    static func mergeItem(_ previous: Item?, _ item: Item) -> Item {
        if let previous, previous.state == .resolved || (previous.state == .complete && item.state == .running) {
            return previous
        }
        var merged = item
        merged.notification = item.notification ?? previous?.notification
        merged.to = item.to ?? previous?.to
        merged.display = item.display ?? previous?.display
        merged.seq = previous?.seq ?? item.seq
        merged.at = previous?.at ?? item.at
        return merged
    }

    public static func apply(_ items: [Item], event: RuntimeEvent) -> [Item] {
        if event.kind == "threadDeleted" { return [] }
        if event.kind == "retry", let discarded = event.discarded, !discarded.isEmpty {
            let gone = Set(discarded)
            return items.filter { !gone.contains($0.id) }
        }
        if (event.kind == "item" || event.kind == "notification"), let incoming = event.item {
            guard let index = items.lastIndex(where: { $0.id == incoming.id }) else {
                guard (items.last.map { $0.seq ?? .max } ?? .min) <= (incoming.seq ?? .max) else { return merge(items, [incoming]) }
                return items + [incoming]
            }
            let merged = mergeItem(items[index], incoming)
            if merged == items[index] { return items }
            guard merged.seq == items[index].seq else { return merge(items, [incoming]) }
            var updated = items
            updated[index] = merged
            return updated
        }
        if event.kind == "reply", let index = items.firstIndex(where: { $0.id == event.itemId }) {
            var reply = items[index]
            if event.human == true { reply.display = "reply" }
            if let to = event.to { reply.to = to }
            guard reply != items[index] else { return items }
            var updated = items
            updated[index] = reply
            return updated
        }
        if event.kind == "thread", let fresh = event.items {
            let loaded = Set(items.map(\.id))
            return merge(items, fresh.filter { loaded.contains($0.id) })
        }
        if let status = event.status, status.endsTurn {
            return items.map { item in
                var updated = item
                if item.kind == .approval, item.state == .pending { updated.state = .resolved }
                if (item.kind == .reasoning || item.kind == .assistant), item.state == .running { updated.state = .complete }
                return updated
            }
        }
        return items
    }
}
