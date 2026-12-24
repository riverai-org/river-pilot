import Foundation

/// A visible row and the host history item it represents.
public struct TranscriptAnchor: Hashable, Sendable {
    public let entryID: String
    public let itemID: String
    public let seq: Int

    public static func capture(entryID: String, itemID: String? = nil, items: [Item], entries: [TranscriptEntry]) -> TranscriptAnchor? {
        guard let entry = entries.first(where: { $0.id == entryID }) else { return nil }
        let capturedID: String
        switch entry {
        case .item(let item):
            guard itemID == nil || itemID == item.id else { return nil }
            capturedID = item.id
        case .work(_, let ids, _):
            guard let selected = itemID ?? ids.first, ids.contains(selected) else { return nil }
            capturedID = selected
        }
        guard let seq = items.first(where: { $0.id == capturedID })?.seq else { return nil }
        return TranscriptAnchor(entryID: entryID, itemID: capturedID, seq: seq)
    }

    public func restored(items: [Item], entries: [TranscriptEntry]) -> TranscriptAnchor? {
        if let seq = items.first(where: { $0.id == itemID })?.seq,
           let entry = entries.first(where: { entry in
               switch entry {
               case .item(let value): return value.id == itemID
               case .work(_, let ids, _): return ids.contains(itemID)
               }
           }) {
            return TranscriptAnchor(entryID: entry.id, itemID: itemID, seq: seq)
        }

        // Only a lost anchor needs this index. Hidden replies and answers folded
        // into a question have no row to scroll to, even if their seq is closest.
        var entryIDs: [String: String] = [:]
        for entry in entries {
            switch entry {
            case .item(let item): entryIDs[item.id] = item.id
            case .work(_, let ids, _):
                let id = entry.id
                for itemID in ids { entryIDs[itemID] = id }
            }
        }
        var closest: TranscriptAnchor?
        var distance = Double.infinity
        for item in items {
            guard let candidate = item.seq, let entryID = entryIDs[item.id] else { continue }
            let delta = abs(Double(candidate) - Double(seq))
            if delta < distance {
                closest = TranscriptAnchor(entryID: entryID, itemID: item.id, seq: candidate)
                distance = delta
            }
        }
        return closest
    }
}

/// The phone's conversation surface; work is opened on a separate screen.
public enum TranscriptEntry: Identifiable, Hashable, Sendable {
    case item(Item)
    case work(id: String, itemIDs: [String], running: Bool)

    public var id: String {
        switch self {
        case .item(let item): item.id
        case .work(let id, _, _): "work-\(id)"
        }
    }

    public static func blocks(_ items: [Item]) -> [TranscriptEntry] {
        grouped(items).entries
    }

    /// `blocks`, with the seq of each entry's last item (`Int.max` for none).
    static func grouped(_ items: [Item]) -> (entries: [TranscriptEntry], seqs: [Int]) {
        var entries: [TranscriptEntry] = []
        var seqs: [Int] = []
        var work: [String] = []
        var workSeq = Int.max
        var running = false
        func closeWork() {
            guard let first = work.first else { return }
            entries.append(.work(id: first, itemIDs: work, running: running))
            seqs.append(workSeq)
            work = []
            running = false
        }
        // Index just the answer IDs without copying whole items on each regroup.
        var questions = Set<String>()
        for index in items.indices where items[index].showsAnswers {
            let id = items[index].id
            questions.insert(id)
            questions.insert("answer-\(id)")
        }
        for item in items {
            if item.kind == .user || item.kind == .peer, questions.contains(item.answerTo ?? item.id) {
                continue
            }
            switch item.transcriptRole {
            case .hidden: continue
            case .update:
                closeWork()
                entries.append(.item(item))
                seqs.append(item.seq ?? .max)
            case .work:
                workSeq = item.seq ?? .max
                work.append(item.id)
                running = running || item.state == .running || item.state == .pending
            }
        }
        closeWork()
        return (entries, seqs)
    }
}

/// One question an answer message answers: what the user chose, then what was asked.
public struct AnsweredQuestion: Hashable, Sendable, Identifiable {
    public let id: String
    public let answer: String
    public let question: String
}

extension Item {
    /// A question card that shows its answers, so an answer message to it is not shown.
    var showsAnswers: Bool {
        kind == .question && request?.questions?.contains { $0.answer != nil } == true
    }

    /// What an answer message shows, from its typed `message`, or for an
    /// item from a host that predates it, the questions it carries; `nil`
    /// for any other item. An answer an earlier host stored without its
    /// questions shows none, as on desktop: its `text` is the prompt the
    /// model read, never shown. An answer whose question card is loaded and
    /// shows the answers is not shown at all.
    public var answers: [AnsweredQuestion]? {
        let questions: [Question]
        switch message {
        case .answer(let answer) where !answer.questions.isEmpty: questions = answer.questions
        case .answer: questions = request?.questions ?? []
        case .other: return nil
        case nil:
            guard answerTo != nil else { return nil }
            questions = request?.questions ?? []
        }
        return questions.compactMap { question in
            guard let answer = question.answer else { return nil }
            let parts = answer.skipped == true ? ["Skipped"] : answer.selected + [answer.text]
            return AnsweredQuestion(
                id: question.id,
                answer: parts.filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }.joined(separator: " · "),
                question: question.question)
        }
    }
}
