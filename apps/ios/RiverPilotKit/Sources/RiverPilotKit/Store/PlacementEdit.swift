/// The facts a confirmation covers. Rebuild them at submission: a new child,
/// a different open question or a reconnect invalidates the old consent.
public struct PlacementEdit: Equatable, Sendable {
    public let key: ThreadKey
    let title: String
    public let from: Placement
    public let to: Placement
    let reversible: Bool
    let generation: Int
    let children: Set<ThreadKey>
    let questions: Set<String>
    let status: ThreadStatus
    let persistent: Bool
    let persistentChildren: Bool
    let unknownChildren: Bool

    public var label: String {
        switch to {
        case .active: "Move to Active"
        case .backlog: "Move to Backlog"
        case .retired: "Retire"
        }
    }

    public var confirmation: String? {
        guard to != .active, !reversible else { return nil }
        let retiring = to == .retired
        let title = self.title.isEmpty ? "Untitled" : self.title
        var lines = [retiring
            ? "“\(title)” will leave this list. Threads without saved content are permanently deleted. You can restore saved threads on your computer."
            : "“\(title)” will leave Active. You can move it back anytime."]
        if retiring && (status == .waiting || !questions.isEmpty) {
            lines.append("Retiring ends the current turn and skips the open question.")
        }
        if !retiring && status.isBusy { lines.append("Work will continue in Backlog.") }
        if persistent {
            lines.append(retiring ? "Persistence turns off. The thread will stop waking itself." : "This thread will keep waking itself in Backlog.")
        }
        if !children.isEmpty {
            lines.append(retiring ? "Child threads will retire too." : "Child threads will move with it.")
            if !retiring && (persistentChildren || unknownChildren) {
                lines.append("Any persistent child threads will keep waking themselves.")
            }
        }
        return lines.joined(separator: "\n\n")
    }
}

extension ThreadStore {
    /// Index the fleet once, not once per visible row. Only an owner's live
    /// snapshot can authorize an edit. Sidebar replicas can reveal children
    /// whose owner is unavailable, but cannot certify that they are settled.
    public var placementEdits: [ThreadKey: [PlacementEdit]] {
        var fp = Hasher()
        fp.combine(hosts.count)
        for host in hosts {
            fp.combine(host.id)
            fp.combine(host.online)
            fp.combine(host.syncGeneration)
            fp.combine(hasCurrentSnapshot(host.id))
            fp.combine(host.snapshot?.capabilities)
            fp.combine(host.snapshot?.retiredTitles?.count ?? 0)
            for s in host.snapshot?.sidebarThreads ?? [] {
                fp.combine(s.host)
                fp.combine(s.id)
                fp.combine(s.thread.placement)
                fp.combine(s.thread.parent)
                fp.combine(s.thread.status)
                fp.combine(s.thread.delegation)
                fp.combine(s.thread.delegate)
                fp.combine(s.thread.persistent != nil)
            }
            for t in host.snapshot?.threads ?? [] {
                fp.combine(t.id)
                fp.combine(t.title)
                fp.combine(t.placement)
                fp.combine(t.parent)
                fp.combine(t.status)
                fp.combine(t.delegation)
                fp.combine(t.delegate)
                fp.combine(t.persistent != nil)
                fp.combine(t.isRunning)
            }
            for item in host.snapshot?.items ?? [] where item.isPendingRequest {
                fp.combine(item.id)
                fp.combine(item.threadId)
                fp.combine(item.kind)
            }
        }
        fp.combine(moving)
        fp.combine(placementUndo.queuedKeys)
        for (k, sends) in pending where !sends.isEmpty {
            fp.combine(k)
        }
        for (k, session) in composers where session.hasUnsentWork {
            fp.combine(k)
        }
        let fingerprint = fp.finalize()
        if let cached = cachedPlacementEdits, cached.fingerprint == fingerprint {
            return cached.map
        }

        var rows: [ThreadKey: RiverPilotThread] = [:]
        var live: [ThreadKey: Int] = [:]
        var retiredTitles: [String: [String: String]] = [:]
        var questions: [ThreadKey: Set<String>] = [:]
        var approvals = Set<ThreadKey>()
        for host in hosts {
            guard let snapshot = host.snapshot else { continue }
            let current = hasCurrentSnapshot(host.id)
                && (snapshot.capabilities?.placementEdits == true || snapshot.capabilities?.placementUndo == true)
            func key(_ id: String) -> ThreadKey { ThreadKey(host: host.id, thread: id) }
            if current { retiredTitles[host.id] = snapshot.retiredTitles }
            for row in snapshot.sidebarThreads ?? [] {
                let owner = ThreadKey(host: row.host, thread: row.id)
                if rows[owner] == nil { rows[owner] = row.thread }
            }
            for thread in snapshot.threads {
                rows[key(thread.id)] = thread
                if current { live[key(thread.id)] = host.syncGeneration }
            }
            for item in snapshot.items where item.isPendingRequest {
                if item.kind == .approval { approvals.insert(key(item.threadId)) }
                else { questions[key(item.threadId), default: []].insert(item.id) }
            }
        }
        let lookup = ParentLookup(keys: rows.keys)
        var children: [ThreadKey: [ThreadKey]] = [:]
        for (key, row) in rows {
            if let id = row.parent, let parent = lookup.resolveParentKey(childHostId: key.host, parentId: id) {
                children[parent, default: []].append(key)
            }
        }
        var result: [ThreadKey: [PlacementEdit]] = [:]
        let busy = moving.union(placementUndo.queuedKeys)
        for (key, generation) in live {
            guard let row = rows[key], row.parent == nil, row.placement != .retired, !busy.contains(key) else { continue }
            var descendants = Set<ThreadKey>()
            var stack = children[key] ?? []
            while let child = stack.popLast() {
                stack += children[child] ?? []
                if live[child] == nil, retiredTitles[child.host]?[child.thread] != nil { continue }
                if rows[child]?.placement != .retired { descendants.insert(child) }
            }
            let unknown = descendants.contains { live[$0] == nil }
            let persistent = descendants.contains { rows[$0]?.persistent != nil }
            let capabilities = host(key.host)?.snapshot?.capabilities
            func edit(_ to: Placement) -> PlacementEdit {
                PlacementEdit(key: key, title: row.title, from: row.placement, to: to,
                              reversible: to != .active && capabilities?.placementUndo == true,
                              generation: generation, children: descendants, questions: questions[key] ?? [], status: row.status,
                              persistent: row.persistent != nil, persistentChildren: persistent, unknownChildren: unknown)
            }
            if row.placement == .backlog, capabilities?.placementEdits == true { result[key] = [edit(.active)] }
            guard row.delegate != true, !descendants.contains(where: { rows[$0]?.delegate == true }) else { continue }
            if row.placement == .active { result[key] = [edit(.backlog)] }
            // The owner settles peer requests on retirement. Only work still
            // on this phone counts as unsent, not the owner's queue or callers.
            guard !row.isRunning, !approvals.contains(key), !unknown, !descendants.contains(where: {
                rows[$0]?.delegation != "finished" || rows[$0]?.isRunning == true || rows[$0]?.status == .waiting
                    || questions[$0] != nil || approvals.contains($0)
            }), !descendants.union([key]).contains(where: {
                pending[$0]?.isEmpty == false || composers[$0]?.hasUnsentWork == true
            }) else { continue }
            result[key, default: []].append(edit(.retired))
        }
        cachedPlacementEdits = (fingerprint, result)
        return result
    }

    public func applyPlacement(_ edit: PlacementEdit) async throws {
        let key = edit.key
        guard placementEdits[key]?.contains(edit) == true else { throw PlacementChanged() }
        moving.insert(key)
        defer {
            moving.remove(key)
            // The reply can beat the change event. Don't offer the same move again on a stale row.
            if hasCurrentSnapshot(key.host), host(key.host)?.thread(key.thread)?.placement == edit.from {
                resync(host: key.host)
            }
            drainPlacementUndos()
        }
        if edit.reversible {
            try await placeWithUndo(edit)
        } else {
            try await performAction(host: key.host, .setPlacement(threadId: key.thread, placement: edit.to))
            placementUndo.remove { $0.key == key }
        }
    }
}

public struct PlacementChanged: Error {}
