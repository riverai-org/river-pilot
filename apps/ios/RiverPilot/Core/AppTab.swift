import RiverPilotKit

/// The three root pages, in the tab bar's order. Threads is the home, with
/// the Chief of Staff pinned at its top.
enum AppTab: String, CaseIterable, Identifiable {
    case threads, pullRequests, search

    var id: Self { self }

    var title: String {
        switch self {
        case .threads: "Threads"
        case .pullRequests: "Pull requests"
        case .search: "Search"
        }
    }

    func symbol(selected: Bool) -> String {
        switch self {
        case .threads: selected ? "bubble.left.and.bubble.right.fill" : "bubble.left.and.bubble.right"
        case .pullRequests: "arrow.triangle.pull"
        case .search: "magnifyingglass"
        }
    }
}

/// A page pushed on a tab's stack.
enum Route: Hashable {
    case thread(ThreadKey)
}
