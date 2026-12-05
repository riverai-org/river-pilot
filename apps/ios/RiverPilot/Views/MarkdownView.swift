import RiverPilotKit
import SwiftUI

struct MarkdownView: View {
    let text: String

    var body: some View {
        let blocks = MarkdownParser.blocks(text)
        VStack(alignment: .leading, spacing: 8) {
            ForEach(blocks) { block in
                MarkdownBlockView(block: block)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

struct MarkdownBlockView: View {
    let block: MarkdownBlock

    var body: some View {
        switch block {
        case .paragraph(_, let inline):
            InlineText(inline)
        case .heading(_, let level, let inline):
            InlineText(inline).font(level <= 1 ? .title3.weight(.semibold) : level == 2 ? .headline : .callout.weight(.semibold))
        case .code(_, _, let code):
            ScrollView(.horizontal, showsIndicators: false) {
                Text(code).font(Theme.Typeface.code).textSelection(.enabled).padding(10)
            }
            .background(Theme.Palette.inset)
            .clipShape(Theme.shape(Theme.Radius.block))
        case .quote(_, let blocks):
            HStack(alignment: .top, spacing: 8) {
                Rectangle().fill(Color.secondary.opacity(0.4)).frame(width: 3)
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(blocks) { MarkdownBlockView(block: $0) }
                }
            }
        case .list(_, let ordered, let items):
            VStack(alignment: .leading, spacing: 4) {
                ForEach(Array(items.enumerated()), id: \.offset) { index, item in
                    HStack(alignment: .top, spacing: 6) {
                        Text(ordered ? "\(index + 1)." : "•").foregroundStyle(.secondary).frame(minWidth: 16, alignment: .trailing)
                        VStack(alignment: .leading, spacing: 4) {
                            ForEach(item) { MarkdownBlockView(block: $0) }
                        }
                    }
                }
            }
        case .table(_, let header, let rows):
            ScrollView(.horizontal, showsIndicators: false) {
                Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 4) {
                    GridRow {
                        ForEach(Array(header.enumerated()), id: \.offset) { _, cell in InlineText(cell).bold() }
                    }
                    Divider()
                    ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                        GridRow {
                            ForEach(Array(row.enumerated()), id: \.offset) { _, cell in InlineText(cell) }
                        }
                    }
                }
                .font(.footnote)
            }
        case .rule:
            Divider()
        }
    }
}

/// Inline Markdown through Foundation's parser; falls back to plain text.
struct InlineText: View {
    let source: String

    init(_ source: String) {
        self.source = source
    }

    var body: some View {
        if let attributed = try? AttributedString(markdown: source, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)) {
            Text(attributed).textSelection(.enabled)
        } else {
            Text(source).textSelection(.enabled)
        }
    }
}
