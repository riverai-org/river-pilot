import RiverPilotKit
import SwiftUI
import UIKit

/// The colours of code. Read on the main actor once, then carried to where the colouring is done.
nonisolated struct SyntaxPalette: Sendable {
    let keyword: Color
    let string: Color
    let number: Color
    let comment: Color
    let type: Color
    let property: Color
    let inserted: Color
    let deleted: Color

    @MainActor static let current = SyntaxPalette(
        keyword: Theme.Palette.unread,
        string: Theme.Palette.success,
        number: Theme.Palette.warning,
        comment: Theme.Palette.muted,
        type: Theme.Palette.unread.mix(with: Theme.Palette.success, by: 0.55),
        property: Theme.Palette.warning.mix(with: Theme.Palette.error, by: 0.45),
        inserted: Theme.Palette.success,
        deleted: Theme.Palette.error)

    func color(_ kind: CodeTokenKind) -> Color? {
        switch kind {
        case .plain: nil
        case .keyword: keyword
        case .string: string
        case .number: number
        case .comment: comment
        case .type: type
        case .property: property
        case .inserted: inserted
        case .deleted: deleted
        }
    }

    func text(_ runs: [CodeRun]) -> AttributedString {
        var text = AttributedString()
        for run in runs {
            var part = AttributedString(run.text)
            if let color = color(run.kind) { part.foregroundColor = color }
            text.append(part)
        }
        return text
    }
}

/// One line of a code screen: what stands in its margin, its text, and its ground.
nonisolated struct CodeLine: Identifiable, Sendable {
    enum Ground: Sendable {
        case none, added, removed, marked, gap
    }

    let id: Int
    let gutter: String
    let text: AttributedString
    let ground: Ground
    /// How wide the text is, in the font's columns.
    let columns: Int

    static func columns(_ text: some StringProtocol) -> Int {
        var count = 0
        for scalar in text.unicodeScalars {
            count += scalar == "\t" ? 4 : scalar.value >= 0x2E80 ? 2 : scalar.properties.generalCategory == .nonspacingMark ? 0 : 1
        }
        return count
    }

    /// Code, numbered from `first`, with `marked` set apart.
    static func code(_ code: String, language: String?, palette: SyntaxPalette, first: Int = 1, marked: Int? = nil) -> [CodeLine] {
        CodeTokenizer.lines(CodeTokenizer.runs(code, language: language)).enumerated().map { index, runs in
            let number = first + index
            return CodeLine(
                id: index, gutter: String(number), text: palette.text(runs), ground: number == marked ? .marked : .none,
                columns: runs.reduce(0) { $0 + columns($1.text) })
        }
    }

    /// A diff's lines, each under its sign.
    static func diff(_ diff: FileDiff, palette: SyntaxPalette, limit: Int? = nil) -> [CodeLine] {
        let language = CodeTokenizer.language(forPath: diff.path)
        return diff.lines.prefix(limit ?? diff.lines.count).enumerated().map { index, line in
            switch line.kind {
            case .gap:
                return CodeLine(id: index, gutter: "", text: AttributedString("⋯"), ground: .gap, columns: 1)
            case .context, .added, .removed:
                return CodeLine(
                    id: index, gutter: line.kind == .added ? "+" : line.kind == .removed ? "−" : "",
                    text: palette.text(CodeTokenizer.runs(line.text, language: language)),
                    ground: line.kind == .added ? .added : line.kind == .removed ? .removed : .none, columns: columns(line.text))
            }
        }
    }
}

nonisolated struct PrebuiltDiff: Sendable {
    let diff: FileDiff
    let lines: [CodeLine]
}

/// Colouring done once for each text, off the main actor, and kept while there is room.
@MainActor
enum CodeHighlight {
    private final class Box<Value>: NSObject {
        let value: Value
        init(_ value: Value) { self.value = value }
    }

    private static let texts: NSCache<NSString, Box<AttributedString>> = {
        let cache = NSCache<NSString, Box<AttributedString>>()
        cache.totalCostLimit = 4_000_000
        return cache
    }()
    private static let diffs: NSCache<NSString, Box<[FileDiff]>> = {
        let cache = NSCache<NSString, Box<[FileDiff]>>()
        cache.countLimit = 120
        return cache
    }()
    private static let prebuilt: NSCache<NSString, Box<[PrebuiltDiff]>> = {
        let cache = NSCache<NSString, Box<[PrebuiltDiff]>>()
        cache.countLimit = 120
        return cache
    }()

    private static func key(_ code: String, _ language: String?) -> NSString { "\(language ?? "")\u{0}\(code)" as NSString }

    static func cached(_ code: String, language: String?) -> AttributedString? {
        texts.object(forKey: key(code, language))?.value
    }

    /// `code` in its colours.
    static func text(_ code: String, language: String?) async -> AttributedString {
        let key = key(code, language)
        if let hit = texts.object(forKey: key) { return hit.value }
        let palette = SyntaxPalette.current
        let made = await Task.detached(priority: .userInitiated) {
            palette.text(CodeTokenizer.runs(code, language: language))
        }.value
        texts.setObject(Box(made), forKey: key, cost: code.utf8.count)
        return made
    }

    static func cachedDiffs(_ item: Item) -> [FileDiff]? {
        diffs.object(forKey: diffKey(item))?.value
    }

    /// The diffs of a file-edit call.
    static func diffs(_ item: Item) async -> [FileDiff] {
        guard let tool = item.tool else { return [] }
        let key = diffKey(item)
        if let hit = diffs.object(forKey: key) { return hit.value }
        let id = item.id
        let made = await Task.detached(priority: .userInitiated) { FileDiff.diffs(id: id, tool) }.value
        diffs.setObject(Box(made), forKey: key)
        return made
    }

    static func cachedPrebuiltDiffs(_ item: Item, limit: Int) -> [PrebuiltDiff]? {
        prebuilt.object(forKey: "\(diffKey(item))\u{0}\(limit)" as NSString)?.value
    }

    static func prebuiltDiffs(_ item: Item, limit: Int) async -> [PrebuiltDiff] {
        guard item.tool != nil else { return [] }
        let pKey = "\(diffKey(item))\u{0}\(limit)" as NSString
        if let hit = prebuilt.object(forKey: pKey) { return hit.value }
        let fileDiffs = await diffs(item)
        let palette = SyntaxPalette.current
        let made = await Task.detached(priority: .userInitiated) {
            fileDiffs.map { PrebuiltDiff(diff: $0, lines: CodeLine.diff($0, palette: palette, limit: limit)) }
        }.value
        prebuilt.setObject(Box(made), forKey: pKey)
        return made
    }

    private static func diffKey(_ item: Item) -> NSString {
        "\(item.id)\u{0}\(item.state.rawValue)\u{0}\(item.tool?.arguments.hashValue ?? 0)" as NSString
    }
}

nonisolated enum CodeMetrics {
    /// The size code is set at, following the user's text size.
    @MainActor static var size: CGFloat { UIFontMetrics(forTextStyle: .footnote).scaledValue(for: 12) }

    /// How wide one column of the monospaced font is at `size`.
    @MainActor static func advance(_ size: CGFloat) -> CGFloat {
        ("0" as NSString).size(withAttributes: [.font: UIFont.monospacedSystemFont(ofSize: size, weight: .regular)]).width
    }
}

/// Lines of code, one row each. Wrapped, each row is as tall as its text
/// needs; unwrapped, the rows are as wide as the longest and scroll sideways
/// together. Not lazy: the caller bounds how many lines it hands over.
struct CodeLines: View {
    let lines: [CodeLine]
    let wrap: Bool
    var size: CGFloat = CodeMetrics.size
    var lazy = false

    var body: some View {
        let width = Self.width(lines, size: size)
        if wrap {
            rows(width: nil)
        } else if lazy {
            rows(width: width)
        } else {
            ScrollView(.horizontal, showsIndicators: false) {
                rows(width: nil)
                    .containerRelativeFrame(.horizontal, alignment: .leading) { length, _ in max(length, width) }
            }
        }
    }

    /// How wide the longest line is, margin and all.
    static func width(_ lines: [CodeLine], size: CGFloat) -> CGFloat {
        let advance = CodeMetrics.advance(size)
        let gutter = lines.reduce(0) { max($0, $1.gutter.count) }
        let columns = lines.reduce(0) { max($0, $1.columns) }
        return CGFloat(gutter + columns + 2) * advance + 24 + (gutter > 0 ? 10 : 0)
    }

    private struct LineBand: Identifiable {
        let id: Int
        let ground: CodeLine.Ground
        let gutterText: String
        let codeText: AttributedString
    }

    private static func coalesceBands(_ lines: [CodeLine]) -> [LineBand] {
        var bands: [LineBand] = []
        var idx = 0
        while idx < lines.count {
            let start = idx
            let currentGround = lines[idx].ground
            var gutters: [String] = []
            var combined = AttributedString()
            while idx < lines.count, lines[idx].ground == currentGround {
                if idx > start {
                    combined.append(AttributedString("\n"))
                }
                gutters.append(lines[idx].gutter)
                combined.append(lines[idx].text)
                idx += 1
            }
            bands.append(LineBand(
                id: lines[start].id,
                ground: currentGround,
                gutterText: gutters.joined(separator: "\n"),
                codeText: combined))
        }
        return bands
    }

    @ViewBuilder
    private func rows(width: CGFloat?) -> some View {
        let gutter = lines.reduce(0) { max($0, $1.gutter.count) }
        let gutterWidth = CGFloat(gutter) * CodeMetrics.advance(size)
        Group {
            if !wrap && !lazy {
                let bands = Self.coalesceBands(lines)
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(bands) { band in
                        HStack(alignment: .firstTextBaseline, spacing: 10) {
                            if gutter > 0 {
                                Text(band.gutterText)
                                    .lineSpacing(3)
                                    .multilineTextAlignment(.trailing)
                                    .foregroundStyle(Self.gutterColor(band.ground))
                                    .frame(width: gutterWidth, alignment: .trailing)
                                    .accessibilityHidden(band.ground == .none || band.ground == .marked)
                            }
                            Text(band.codeText)
                                .lineSpacing(3)
                                .fixedSize(horizontal: true, vertical: true)
                                .foregroundStyle(band.ground == .gap ? Theme.Palette.subtle : Color.primary)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 1.5)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Self.ground(band.ground), in: Rectangle())
                    }
                }
            } else {
                let content = ForEach(lines) { line in
                    HStack(alignment: .firstTextBaseline, spacing: 10) {
                        if gutter > 0 {
                            Text(line.gutter)
                                .foregroundStyle(Self.gutterColor(line.ground))
                                .frame(width: gutterWidth, alignment: .trailing)
                                .accessibilityHidden(line.ground == .none || line.ground == .marked)
                        }
                        Text(line.text)
                            .lineLimit(wrap ? nil : 1)
                            .fixedSize(horizontal: !wrap, vertical: true)
                            .foregroundStyle(line.ground == .gap ? Theme.Palette.subtle : Color.primary)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 1.5)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Self.ground(line.ground), in: Rectangle())
                }
                if lazy {
                    LazyVStack(alignment: .leading, spacing: 0) { content }
                } else {
                    VStack(alignment: .leading, spacing: 0) { content }
                }
            }
        }
        .font(.system(size: size, design: .monospaced))
        .frame(width: width, alignment: .leading)
    }

    private static func ground(_ ground: CodeLine.Ground) -> Color {
        switch ground {
        case .none, .gap: .clear
        case .added: Theme.Palette.success.opacity(0.14)
        case .removed: Theme.Palette.error.opacity(0.13)
        case .marked: Theme.Palette.warning.opacity(0.28)
        }
    }

    private static func gutterColor(_ ground: CodeLine.Ground) -> Color {
        switch ground {
        case .added: Theme.Palette.success
        case .removed: Theme.Palette.error
        case .none, .gap, .marked: Theme.Palette.subtle
        }
    }
}

/// What a code screen shows.
nonisolated enum CodeScreenContent: Sendable {
    case code(String, language: String?, first: Int, marked: Int?)
    case diff(FileDiff)

    var copied: String {
        switch self {
        case .code(let code, _, _, _): code
        case .diff(let diff):
            diff.lines.map { line in
                switch line.kind {
                case .added: "+" + line.text
                case .removed: "-" + line.text
                case .context: " " + line.text
                case .gap: "…"
                }
            }.joined(separator: "\n")
        }
    }
}

/// Code, a diff or output on the whole screen: every line, in rows made as
/// they are reached, with Wrap, Copy, and two fingers to make the text
/// larger or smaller.
struct CodeScreen: View {
    let title: String
    var subtitle: String?
    let content: CodeScreenContent
    /// Said under the lines: what the screen does not hold.
    var note: String?

    @Environment(\.dismiss) private var dismiss
    @State private var lines: [CodeLine]?
    @State private var wrap = false
    @State private var copied = false
    @State private var zoom: CGFloat = 1
    @GestureState private var pinch: CGFloat = 1

    var body: some View {
        NavigationStack {
            GeometryReader { geometry in
                let size = min(40, max(7, CodeMetrics.size * zoom * pinch))
                Group {
                    if let lines {
                        if wrap {
                            ScrollView(.vertical) { page(lines, size: size, width: nil) }
                        } else {
                            ScrollView(.horizontal) {
                                ScrollView(.vertical) {
                                    page(lines, size: size, width: max(geometry.size.width, CodeLines.width(lines, size: size)))
                                }
                                .scrollIndicators(.hidden)
                            }
                        }
                    } else {
                        ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
                    }
                }
                .simultaneousGesture(
                    MagnifyGesture()
                        .updating($pinch) { value, state, _ in state = value.magnification }
                        .onEnded { zoom = min(40 / CodeMetrics.size, max(7 / CodeMetrics.size, zoom * $0.magnification)) })
            }
            .background(Theme.Palette.panel)
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("Close", systemImage: "xmark") { dismiss() }
                        .labelStyle(.iconOnly)
                        .accessibilityIdentifier("code-screen-close")
                }
                ToolbarItemGroup(placement: .topBarTrailing) {
                    Button(wrap ? "Do not wrap lines" : "Wrap lines", systemImage: wrap ? "text.word.spacing" : "arrow.turn.down.left") {
                        wrap.toggle()
                    }
                    .labelStyle(.iconOnly)
                    .accessibilityValue(wrap ? "On" : "Off")
                    .accessibilityIdentifier("code-screen-wrap")
                    Button(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "square.on.square") {
                        UIPasteboard.general.string = content.copied
                        copied = true
                    }
                    .labelStyle(.iconOnly)
                    .accessibilityIdentifier("code-screen-copy")
                }
            }
            .tint(.primary)
        }
        .task {
            let content = content
            let palette = SyntaxPalette.current
            lines = await Task.detached(priority: .userInitiated) {
                switch content {
                case .code(let code, let language, let first, let marked):
                    CodeLine.code(code, language: language, palette: palette, first: first, marked: marked)
                case .diff(let diff): CodeLine.diff(diff, palette: palette)
                }
            }.value
        }
        .task(id: copied) {
            guard copied, (try? await Task.sleep(for: .seconds(2))) != nil else { return }
            copied = false
        }
        .accessibilityIdentifier("code-screen")
    }

    private func page(_ lines: [CodeLine], size: CGFloat, width: CGFloat?) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            if let subtitle, !subtitle.isEmpty {
                Text(subtitle).font(Theme.Typeface.codeSmall).foregroundStyle(Theme.Palette.muted).padding(.horizontal, 12).lineLimit(2)
            }
            CodeLines(lines: lines, wrap: wrap, size: size, lazy: true)
                .textSelection(.enabled)
            if let note {
                Text(note).font(.footnote).foregroundStyle(Theme.Palette.muted).padding(.horizontal, 12)
            }
        }
        .padding(.vertical, 10)
        .frame(width: width, alignment: .leading)
    }
}

extension View {
    /// The one ground for what an agent sets apart from its text: code, tables, diffs and commands.
    func outputCard() -> some View {
        background(Theme.Palette.panel)
            .clipShape(Theme.shape(Theme.Radius.block))
            .overlay(Theme.shape(Theme.Radius.block).stroke(Theme.Palette.border, lineWidth: 0.5))
    }

    /// Recessed code/diff/shell card used inside `WorkEntryRow` (whose surface is already `panel`),
    /// giving diffs and command outputs a crisp `canvas` well with a `0.5 pt` hairline and tight `8 pt`
    /// corners so square-cornered red/green diff stripes never blend into `panel` or clip into rounded blobs.
    func insetOutputCard() -> some View {
        let shape = Theme.shape(8)
        return background(Theme.Palette.canvas, in: shape)
            .clipShape(shape)
            .overlay(shape.strokeBorder(Theme.Palette.border, lineWidth: 0.5))
    }
}

/// A small control in a card's header: a glyph in a target a finger can hit.
struct CardGlyphButton: View {
    let title: String
    let symbol: String
    let identifier: String
    var on = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.footnote)
                .foregroundStyle(on ? Color.primary : Theme.Palette.muted)
                .frame(width: 38, height: 36)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(title)
        .accessibilityIdentifier(identifier)
    }
}
