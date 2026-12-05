import SwiftUI

/// The licenses and notices of the third-party software this build ships:
/// the THIRD-PARTY-NOTICES.txt a TestFlight build bundles
/// (`scripts/third-party-notices.py --app ios`, from the testflight lane).
/// A build from a checkout carries none, and says so.
struct ThirdPartyLicensesView: View {
    @State private var notices = ThirdPartyNotices.loaded

    var body: some View {
        content
            .navigationTitle("Third-party licenses")
            .navigationBarTitleDisplayMode(.inline)
            .task {
                if notices == nil { notices = await ThirdPartyNotices.load() }
            }
    }

    @ViewBuilder private var content: some View {
        switch notices {
        case nil:
            ProgressView("Reading the licenses…")
        case .missing?:
            ContentUnavailableView(
                "No licenses in this build",
                systemImage: "doc.text",
                description: Text("A build from a checkout carries no THIRD-PARTY-NOTICES.txt; TestFlight builds bundle it.")
            )
        case .failed(let message)?:
            ContentUnavailableView(
                "The licenses could not be read",
                systemImage: "exclamationmark.triangle",
                description: Text(message)
            )
        case .text(let blocks)?:
            ScrollView {
                ThirdPartyNoticesText(blocks: blocks).padding()
            }
            .accessibilityIdentifier("third-party-notices")
        }
    }
}

/// The file's text, one `Text` per paragraph, laid out only near what
/// shows: the file runs to thousands of lines. Each paragraph is its own
/// element for VoiceOver, too.
struct ThirdPartyNoticesText: View {
    let blocks: [String]

    var body: some View {
        LazyVStack(alignment: .leading, spacing: 12) {
            ForEach(blocks.indices, id: \.self) { index in
                Text(blocks[index])
                    .font(.system(.caption2, design: .monospaced))
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .textSelection(.enabled)
    }
}

/// Read off the main actor, which only keeps what was read.
nonisolated enum ThirdPartyNotices: Equatable, Sendable {
    case text([String])
    case missing
    case failed(String)

    static let fileName = "THIRD-PARTY-NOTICES"
    /// The most lines a block holds; a longer paragraph is cut.
    static let blockLines = 40

    /// What the bundle's file held, once read: it does not change while the
    /// app runs, so Settings shows it again at once.
    @MainActor static var loaded: ThirdPartyNotices?
    /// The read under way, which a second view waits on rather than reading again.
    @MainActor private static var reading: Task<ThirdPartyNotices, Never>?

    /// Reads the bundle's file off the main thread, once, and keeps what it found.
    @MainActor static func load(
        bundle: Bundle = .main,
        read: @escaping @Sendable (URL?) async -> ThirdPartyNotices = { await ThirdPartyNotices.read($0) }
    ) async -> ThirdPartyNotices {
        if let loaded { return loaded }
        let url = bundle.url(forResource: fileName, withExtension: "txt")
        let task = reading ?? Task { await read(url) }
        reading = task
        let notices = await task.value
        loaded = notices
        reading = nil
        return notices
    }

    static func read(_ url: URL?) async -> ThirdPartyNotices {
        guard let url else { return .missing }
        return await Task.detached(priority: .userInitiated) {
            do {
                return .text(blocks(try String(contentsOf: url, encoding: .utf8)))
            } catch {
                return .failed(error.localizedDescription)
            }
        }.value
    }

    /// `text`'s paragraphs, those between blank lines, each cut into blocks
    /// of at most `lines` lines; every other line is kept, in order.
    static func blocks(_ text: String, lines: Int = blockLines) -> [String] {
        var blocks: [String] = []
        var paragraph: [Substring] = []
        func close() {
            for start in stride(from: 0, to: paragraph.count, by: lines) {
                blocks.append(paragraph[start..<min(start + lines, paragraph.count)].joined(separator: "\n"))
            }
            paragraph = []
        }
        for line in text.split(separator: "\n", omittingEmptySubsequences: false) {
            if line.allSatisfy(\.isWhitespace) { close() } else { paragraph.append(line) }
        }
        close()
        return blocks
    }
}
