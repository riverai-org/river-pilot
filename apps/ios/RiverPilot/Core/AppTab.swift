import Foundation
import RiverPilotKit

/// The root pages, in the tab bar's order. Threads is the home, with
/// the Chief of Staff pinned at its top.
enum AppTab: String, CaseIterable, Identifiable {
    case threads, docs, pullRequests, search

    var id: Self { self }

    var title: String {
        switch self {
        case .threads: "Threads"
        case .docs: "Docs"
        case .pullRequests: "Pull requests"
        case .search: "Search"
        }
    }

    func symbol(selected: Bool) -> String {
        switch self {
        case .threads: selected ? "bubble.left.and.bubble.right.fill" : "bubble.left.and.bubble.right"
        case .docs: selected ? "doc.text.fill" : "doc.text"
        case .pullRequests: "arrow.triangle.pull"
        case .search: "magnifyingglass"
        }
    }
}

/// An unsent new-thread chat window opened immediately by the global `+` or a warp's `+`.
struct DraftThreadRoute: Hashable {
    let draftID: UUID
    var warp: Warp?
    var host: String?
}

/// A page pushed on a tab's stack.
enum Route: Hashable {
    case thread(ThreadKey)
    case newThread(DraftThreadRoute)
    case docs(String)
    case plan(hostId: String, id: String)
    case brief(hostId: String, id: String)
}
