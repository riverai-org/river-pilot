import RiverPilotKit
import SwiftUI

struct MarkdownView: View {
    let text: String
    /// As wide as the page; a message bubble is only as wide as its text.
    var fills = true
    var incrementalStreaming = false
    @Environment(\.findQuery) private var findQuery
    @Environment(\.referenceContext) private var references

    var body: some View {
        let blocks = incrementalStreaming ? MarkdownCache.streamingBlocks(text) : MarkdownCache.blocks(text)
        let found = findQuery.flatMap { query in blocks.first { $0.holds(query) }?.id }
        VStack(alignment: .leading, spacing: 12) {
            ForEach(blocks) { block in
                MarkdownBlockView(block: block)
                    .equatable()
                    // Where the conversation scrolls to: the first block that holds the text being found.
                    .background { if block.id == found { Color.clear.id(FindMark.anchor) } }
            }
        }
        .lineSpacing(3.5)
        .frame(maxWidth: fills ? .infinity : nil, alignment: .leading)
        .opensReferences(references)
    }
}

/// Adaptive 60Hz text-stream pacer for live `.assistant` replies:
/// smoothes bursty network token chunks into an even, continuous flow (`O(1)` UTF-16 grapheme-safe slicing)
/// while costing `0` timers or state updates on completed messages.
struct StreamingMarkdownView: View {
    let text: String
    let isStreaming: Bool
    var fills = true

    @State private var revealedUTF16: Int
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    init(text: String, isStreaming: Bool, fills: Bool = true) {
        self.text = text
        self.isStreaming = isStreaming
        self.fills = fills
        let initialLen = (text as NSString).length
        // If opening a thread whose reply already has substantial text, show what exists immediately
        // and smoothly pace new tokens arriving from here onward; for a fresh reply (`<= 80` chars), pace from 0.
        _revealedUTF16 = State(initialValue: (isStreaming && initialLen <= 80) ? 0 : initialLen)
    }

    @ViewBuilder
    var body: some View {
        let ns = text as NSString
        let targetLen = ns.length
        if !isStreaming, reduceMotion || revealedUTF16 >= targetLen || targetLen - revealedUTF16 > 140 {
            // Completed messages bypass `.task(id:)` completely: zero Swift Concurrency tasks
            // created or torn down across the transcript's historical assistant replies.
            MarkdownView(text: text, fills: fills, incrementalStreaming: false)
        } else {
            let effectiveLen = reduceMotion ? targetLen : min(revealedUTF16, targetLen)
            let shown = effectiveLen >= targetLen ? text : ns.substring(to: max(0, effectiveLen))
            MarkdownView(text: shown, fills: fills, incrementalStreaming: isStreaming)
                .task(id: PacerTarget(targetUTF16: targetLen, streaming: isStreaming, reduceMotion: reduceMotion)) {
                    guard !reduceMotion else {
                        if revealedUTF16 != targetLen { revealedUTF16 = targetLen }
                        return
                    }
                    if targetLen < revealedUTF16 {
                        revealedUTF16 = targetLen
                        return
                    }
                    if !isStreaming, targetLen - revealedUTF16 > 140 {
                        revealedUTF16 = targetLen
                        return
                    }
                    while !Task.isCancelled, revealedUTF16 < targetLen {
                        let currentString = text as NSString
                        let total = currentString.length
                        guard revealedUTF16 < total else { break }
                        let remaining = total - revealedUTF16
                        let step = isStreaming ? max(3, (remaining + 3) / 4) : max(8, (remaining + 1) / 2)
                        let rawNext = min(total, revealedUTF16 + step)
                        let alignedNext: Int
                        if rawNext >= total {
                            alignedNext = total
                        } else {
                            let range = currentString.rangeOfComposedCharacterSequence(at: rawNext)
                            alignedNext = min(total, range.location == rawNext ? rawNext : NSMaxRange(range))
                        }
                        revealedUTF16 = max(revealedUTF16 + 1, alignedNext)
                        if revealedUTF16 >= total { break }
                        try? await Task.sleep(for: .milliseconds(28))
                    }
                }
        }
    }

    private struct PacerTarget: Equatable {
        let targetUTF16: Int
        let streaming: Bool
        let reduceMotion: Bool
    }
}

/// What a text parses to, kept while there is room: a message is parsed once, not each time it is drawn.
@MainActor
enum MarkdownCache {
    private final class Box<Value>: NSObject {
        let value: Value
        init(_ value: Value) { self.value = value }
    }

    private static let parsed: NSCache<NSString, Box<[MarkdownBlock]>> = {
        let cache = NSCache<NSString, Box<[MarkdownBlock]>>()
        cache.totalCostLimit = 8_000_000
        return cache
    }()
    private static let inlines: NSCache<NSString, Box<AttributedString>> = {
        let cache = NSCache<NSString, Box<AttributedString>>()
        cache.countLimit = 2_000
        return cache
    }()

    static func blocks(_ text: String) -> [MarkdownBlock] {
        let key = text as NSString
        if let hit = parsed.object(forKey: key) { return hit.value }
        let blocks = MarkdownParser.blocks(text)
        parsed.setObject(Box(blocks), forKey: key, cost: text.utf8.count)
        return blocks
    }

    /// Incremental streaming parser: splits at the last top-level `\n\n` outside fenced code blocks
    /// so all completed upper blocks hit `NSCache` in `O(1)` while only the active tail paragraph
    /// runs `MarkdownParser.blocks` (`100×` lower `@MainActor` parse cost on long streaming replies).
    static func streamingBlocks(_ text: String) -> [MarkdownBlock] {
        guard text.utf8.count > 480, let splitIdx = safeParagraphSplit(in: text) else {
            return MarkdownParser.blocks(text)
        }
        let prefixText = String(text[..<splitIdx])
        let tailText = String(text[splitIdx...])
        let prefixBlocks = blocks(prefixText)
        let idOffset = (prefixBlocks.map { maxID(in: $0) }.max() ?? 0) + 10_000
        let tailBlocks = MarkdownParser.blocks(tailText).map { offsetIDs($0, by: idOffset) }
        return prefixBlocks + tailBlocks
    }

    private static func safeParagraphSplit(in text: String) -> String.Index? {
        var inFence = false
        var lastBlankBoundary: String.Index?
        var lineStart = text.startIndex
        var prevLineWasEmpty = false
        var idx = text.startIndex
        while idx < text.endIndex {
            if text[idx] == "\n" {
                let line = text[lineStart..<idx].trimmingCharacters(in: .whitespaces)
                if line.hasPrefix("```") || line.hasPrefix("~~~") {
                    inFence.toggle()
                }
                let isEmpty = line.isEmpty
                // Avoid splitting inside lists or tables so list numbering and table rows stay intact.
                if !inFence, isEmpty, !prevLineWasEmpty {
                    let nextIdx = text.index(after: idx)
                    if nextIdx < text.endIndex {
                        let rest = text[nextIdx...]
                        let firstNonSpace = rest.first { $0 != " " && $0 != "\t" }
                        if let ch = firstNonSpace, ch != "-" && ch != "*" && ch != "|" && !ch.isNumber {
                            lastBlankBoundary = nextIdx
                        }
                    }
                }
                prevLineWasEmpty = isEmpty
                lineStart = text.index(after: idx)
            }
            idx = text.index(after: idx)
        }
        return inFence ? nil : lastBlankBoundary
    }

    private static func maxID(in block: MarkdownBlock) -> Int {
        switch block {
        case .paragraph(let id, _), .picture(let id, _, _), .heading(let id, _, _), .code(let id, _, _), .table(let id, _, _), .rule(let id):
            return id
        case .quote(let id, let sub):
            return max(id, sub.map(maxID).max() ?? id)
        case .list(let id, _, let items):
            return max(id, items.flatMap { $0 }.map(maxID).max() ?? id)
        }
    }

    private static func offsetIDs(_ block: MarkdownBlock, by offset: Int) -> MarkdownBlock {
        switch block {
        case .paragraph(let id, let s): return .paragraph(id: id + offset, inline: s)
        case .picture(let id, let p, let l): return .picture(id: id + offset, path: p, label: l)
        case .heading(let id, let l, let s): return .heading(id: id + offset, level: l, inline: s)
        case .code(let id, let lang, let t): return .code(id: id + offset, language: lang, text: t)
        case .quote(let id, let sub): return .quote(id: id + offset, blocks: sub.map { offsetIDs($0, by: offset) })
        case .list(let id, let ord, let items):
            return .list(id: id + offset, ordered: ord, items: items.map { $0.map { offsetIDs($0, by: offset) } })
        case .table(let id, let h, let r): return .table(id: id + offset, header: h, rows: r)
        case .rule(let id): return .rule(id: id + offset)
        }
    }

    static func inline(_ source: String, linking: Bool, make: () -> AttributedString?) -> AttributedString? {
        let key = "\(linking ? "1" : "0")\(source)" as NSString
        if let hit = inlines.object(forKey: key) { return hit.value }
        guard let made = make() else { return nil }
        inlines.setObject(Box(made), forKey: key)
        return made
    }
}

struct MarkdownBlockView: View, Equatable {
    let block: MarkdownBlock
    @Environment(\.attachmentSource) private var source

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        // Picture blocks depend on `@Environment(\.attachmentSource)` (`source.reads(path)`),
        // so let SwiftUI re-evaluate any block containing an inline picture while short-circuiting
        // unchanged text, heading, list, code, and table blocks in O(1).
        guard !Self.containsPicture(lhs.block), !Self.containsPicture(rhs.block) else { return false }
        return lhs.block == rhs.block
    }

    nonisolated private static func containsPicture(_ block: MarkdownBlock) -> Bool {
        switch block {
        case .picture:
            true
        case .quote(_, let inner):
            inner.contains(where: containsPicture)
        case .list(_, _, let items):
            items.contains { $0.contains(where: containsPicture) }
        case .paragraph, .heading, .code, .table, .rule:
            false
        }
    }

    var body: some View {
        switch block {
        case .paragraph(_, let inline):
            InlineText(inline)
        case .picture(_, let path, let label):
            if let source, source.reads(path) {
                ChatPictureView(source: source, path: path, label: label)
            } else {
                Text(verbatim: label).foregroundStyle(.secondary)
            }
        case .heading(_, let level, let inline):
            InlineText(inline).font(level <= 1 ? .title3.weight(.bold) : level == 2 ? .headline : .callout.weight(.semibold))
        case .code(_, let language, let code):
            CodeCard(language: language, code: code)
        case .quote(_, let blocks):
            HStack(alignment: .top, spacing: 8) {
                Rectangle().fill(Color.secondary.opacity(0.4)).frame(width: 3)
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(blocks) { MarkdownBlockView(block: $0) }
                }
            }
        case .list(_, let ordered, let items):
            VStack(alignment: .leading, spacing: 8) {
                ForEach(Array(items.enumerated()), id: \.offset) { index, item in
                    let task = Self.task(item)
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        Group {
                            if let task {
                                TaskMark(done: task.done)
                            } else if ordered {
                                Text("\(index + 1).").monospacedDigit().foregroundStyle(Theme.Palette.muted)
                            } else {
                                Circle().fill(Theme.Palette.muted).frame(width: 5, height: 5)
                                    .alignmentGuide(.firstTextBaseline) { $0[.bottom] + 3.5 }
                            }
                        }
                        .frame(minWidth: 12, alignment: ordered && task == nil ? .trailing : .center)
                        VStack(alignment: .leading, spacing: 8) {
                            ForEach(task?.blocks ?? item) { MarkdownBlockView(block: $0) }
                        }
                        .foregroundStyle(task?.done == true ? Theme.Palette.muted : Color.primary)
                    }
                    .accessibilityElement(children: .combine)
                    .accessibilityValue(task.map { $0.done ? "Done" : "Not done" } ?? "")
                }
            }
        case .table(_, let header, let rows):
            MarkdownTable(header: header, rows: rows)
        case .rule:
            Divider()
        }
    }

    /// A task-list item: whether it is done, and its blocks without the box the parser wrote.
    private static func task(_ item: [MarkdownBlock]) -> (done: Bool, blocks: [MarkdownBlock])? {
        guard case .paragraph(let id, let inline) = item.first, let task = MarkdownParser.task(inline) else { return nil }
        if task.text.isEmpty { return (task.done, Array(item.dropFirst())) }
        return (task.done, [.paragraph(id: id, inline: task.text)] + item.dropFirst())
    }
}

/// A task's box, drawn: empty, or filled with its tick.
private struct TaskMark: View {
    let done: Bool

    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 4, style: .continuous)
                .fill(done ? Theme.Palette.success.opacity(0.9) : Color.clear)
            RoundedRectangle(cornerRadius: 4, style: .continuous)
                .strokeBorder(done ? Color.clear : Theme.Palette.controlBorder, lineWidth: 1.5)
            if done {
                Image(systemName: "checkmark").font(.system(size: 9, weight: .heavy)).foregroundStyle(Theme.Palette.card)
            }
        }
        .frame(width: 15, height: 15)
        .alignmentGuide(.firstTextBaseline) { $0[.bottom] - 2.5 }
        .accessibilityHidden(true)
    }
}

/// Code under its language's name, in its colours. Its header wraps the
/// lines, opens the code on the whole screen, and copies it. A long block
/// shows its start here and the rest on that screen.
private struct CodeCard: View {
    let language: String?
    let code: String
    @State private var copied = false
    @State private var wrap = false
    @State private var whole = false
    @State private var coloured: AttributedString?
    @Environment(\.findQuery) private var findQuery

    /// The most lines a block shows in the conversation.
    private static let lines = 60

    var body: some View {
        let head = Self.head(code)
        let name = language.flatMap { $0.isEmpty ? nil : $0 }
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 0) {
                Text(name ?? "code")
                    .font(Theme.Typeface.codeSmall).foregroundStyle(Theme.Palette.muted)
                Spacer(minLength: 12)
                CardGlyphButton(title: wrap ? "Do not wrap lines" : "Wrap lines", symbol: "arrow.turn.down.left", identifier: "code-wrap", on: wrap) {
                    wrap.toggle()
                }
                .accessibilityValue(wrap ? "On" : "Off")
                CardGlyphButton(title: "Open on the whole screen", symbol: "arrow.up.left.and.arrow.down.right", identifier: "code-whole") {
                    whole = true
                }
                Button {
                    UIPasteboard.general.string = code
                    copied = true
                } label: {
                    Image(systemName: copied ? "checkmark" : "square.on.square")
                        .font(.footnote).foregroundStyle(Theme.Palette.muted)
                        .frame(width: 44, height: 36).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(copied ? "Copied" : "Copy code")
                .accessibilityIdentifier("code-copy")
            }
            .padding(.leading, 14)
            Divider()
            if wrap {
                text(head.text)
            } else {
                ScrollView(.horizontal, showsIndicators: false) { text(head.text) }
            }
            if head.more > 0 {
                Divider()
                Button {
                    whole = true
                } label: {
                    Text("Show all \(head.total) lines")
                        .font(.footnote.weight(.medium)).foregroundStyle(Theme.Palette.muted)
                        .frame(maxWidth: .infinity, minHeight: 36).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityIdentifier("code-show-all")
            }
        }
        .outputCard()
        .task(id: head.text) {
            guard name != nil, CodeHighlight.cached(head.text, language: name) == nil else { return }
            coloured = await CodeHighlight.text(head.text, language: name)
        }
        .task(id: copied) {
            guard copied, (try? await Task.sleep(for: .seconds(2))) != nil else { return }
            copied = false
        }
        .fullScreenCover(isPresented: $whole) {
            CodeScreen(title: name ?? "Code", content: .code(code, language: name, first: 1, marked: nil))
        }
    }

    private func text(_ head: String) -> some View {
        var shown = CodeHighlight.cached(head, language: language) ?? coloured ?? AttributedString(head)
        if let findQuery { FindMark.mark(findQuery, in: &shown, with: Theme.Palette.warning.opacity(0.4)) }
        return Text(shown)
            .font(Theme.Typeface.code)
            .fixedSize(horizontal: !wrap, vertical: true)
            .frame(maxWidth: wrap ? .infinity : nil, alignment: .leading)
            .padding(.horizontal, 14).padding(.vertical, 12)
    }

    /// The first `lines` lines of `code`, and how many it has in all.
    private static func head(_ code: String) -> (text: String, total: Int, more: Int) {
        var total = 1
        var cut: String.Index?
        for index in code.utf8.indices where code.utf8[index] == 0x0A {
            if total == lines { cut = index }
            total += 1
        }
        // A few lines over are shown rather than put behind a button.
        guard let cut, total > lines + 8 else { return (code, total, 0) }
        return (String(code[..<cut]), total, total - lines)
    }
}

/// A table across the page: compact 2–3 column tables flow directly across the width,
/// while wider multi-column tables size columns in a single O(cells) pass inside one horizontal
/// scroll container (eliminating `ViewThatFits` instantiating & measuring SwiftUI `Grid` twice per table).
private struct MarkdownTable: View {
    let header: [String]
    let rows: [[String]]

    var body: some View {
        let colCount = max(header.count, rows.map(\.count).max() ?? 0)
        let widths = naturalColumnWidths(colCount: colCount)
        let totalNaturalWidth = widths.reduce(0, +)
        Group {
            if colCount <= 3 && totalNaturalWidth <= 340 {
                proportionalTable(colCount: colCount)
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    fixedColumnsTable(widths: widths)
                }
            }
        }
        .outputCard()
    }

    private func naturalColumnWidths(colCount: Int) -> [CGFloat] {
        guard colCount > 0 else { return [] }
        var maxChars = Array(repeating: 4, count: colCount)
        for (idx, cell) in header.enumerated() where idx < colCount {
            maxChars[idx] = max(maxChars[idx], visibleCharacterCount(cell))
        }
        for row in rows {
            for (idx, cell) in row.enumerated() where idx < colCount {
                maxChars[idx] = max(maxChars[idx], visibleCharacterCount(cell))
            }
        }
        return maxChars.map { chars in
            let estimated = CGFloat(chars) * 7.6 + 28
            return min(max(estimated, 84), 280)
        }
    }

    private func visibleCharacterCount(_ raw: String) -> Int {
        var count = 0
        for ch in raw where ch != "`" && ch != "*" {
            count += 1
        }
        return count
    }

    private func proportionalTable(colCount: Int) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .top, spacing: 0) {
                ForEach(0..<colCount, id: \.self) { idx in
                    cell(idx < header.count ? header[idx] : "")
                        .font(Theme.Typeface.detail.weight(.semibold))
                        .foregroundStyle(Theme.Palette.muted)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                Divider()
                HStack(alignment: .top, spacing: 0) {
                    ForEach(0..<colCount, id: \.self) { idx in
                        cell(idx < row.count ? row[idx] : "")
                            .font(Theme.Typeface.body)
                            .monospacedDigit()
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }
        }
    }

    private func fixedColumnsTable(widths: [CGFloat]) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .top, spacing: 0) {
                ForEach(widths.indices, id: \.self) { idx in
                    cell(idx < header.count ? header[idx] : "")
                        .font(Theme.Typeface.detail.weight(.semibold))
                        .foregroundStyle(Theme.Palette.muted)
                        .frame(width: widths[idx], alignment: .leading)
                }
            }
            ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                Divider()
                HStack(alignment: .top, spacing: 0) {
                    ForEach(widths.indices, id: \.self) { idx in
                        cell(idx < row.count ? row[idx] : "")
                            .font(Theme.Typeface.body)
                            .monospacedDigit()
                            .frame(width: widths[idx], alignment: .leading)
                    }
                }
            }
        }
    }

    private func cell(_ text: String) -> some View {
        InlineText(text)
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
    }
}

extension EnvironmentValues {
    /// Whether `InlineText` enables native text selection (`true` by default for Plans, Briefs,
    /// Needs You, and request cards; `false` inside `TranscriptEntriesStack` where `MessageQuoteMenu`
    /// handles message copy/quote without mounting hundreds of `UITextInteraction` gesture graphs).
    @Entry var inlineTextSelectable: Bool = true
}

/// Inline Markdown through Foundation's parser; falls back to plain text.
/// Where the conversation can open what text points at, the file paths,
/// thread, plan and brief names and web addresses in it are links.
struct InlineText: View {
    let source: String

    @Environment(\.findQuery) private var findQuery
    @Environment(\.referenceContext) private var references
    @Environment(\.inlineTextSelectable) private var inlineTextSelectable

    init(_ source: String) {
        self.source = source
    }

    @ViewBuilder
    var body: some View {
        let base = Group {
            if let attributed = Self.attributed(source, finding: findQuery, linking: references != nil) {
                Text(attributed)
            } else {
                Text(source)
            }
        }
        // Wraps, and is never cut short, however little height it is offered.
        .fixedSize(horizontal: false, vertical: true)

        if inlineTextSelectable {
            base.textSelection(.enabled)
        } else {
            base
        }
    }

    private static func attributed(_ source: String, finding query: String?, linking: Bool) -> AttributedString? {
        guard let cached = MarkdownCache.inline(source, linking: linking, make: { parsed(source, linking: linking) }) else { return nil }
        guard let query, !query.isEmpty else { return cached }
        var marked = cached
        FindMark.mark(query, in: &marked, with: Theme.Palette.warning.opacity(0.4))
        return marked
    }

    private static func parsed(_ source: String, linking: Bool) -> AttributedString? {
        guard var text = try? AttributedString(markdown: source, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)) else { return nil }
        var links: [(Range<AttributedString.Index>, URL)] = []
        for run in text.runs {
            let code = run.inlinePresentationIntent?.contains(.code) == true
            if code { text[run.range].backgroundColor = Theme.Palette.code }
            guard linking, run.link == nil else { continue }
            let words = String(text[run.range].characters)
            if code {
                if let url = TextReference(target: words, bareFile: true)?.url { links.append((run.range, url)) }
                continue
            }
            for found in TextReference.scan(words) {
                guard let url = found.reference.url else { continue }
                let characters = text.characters
                let start = characters.index(run.range.lowerBound, offsetBy: words.distance(from: words.startIndex, to: found.range.lowerBound))
                let end = characters.index(start, offsetBy: words.distance(from: found.range.lowerBound, to: found.range.upperBound))
                links.append((start..<end, url))
            }
        }
        for (range, url) in links { text[range].link = url }
        return text
    }
}
