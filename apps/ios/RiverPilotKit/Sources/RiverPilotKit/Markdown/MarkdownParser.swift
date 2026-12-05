import Foundation
import Markdown

/// Block-level Markdown the transcript renders. Inline content stays as
/// Markdown source so the view can hand it to `AttributedString(markdown:)`.
public enum MarkdownBlock: Hashable, Sendable, Identifiable {
    case paragraph(id: Int, inline: String)
    case heading(id: Int, level: Int, inline: String)
    case code(id: Int, language: String?, text: String)
    case quote(id: Int, blocks: [MarkdownBlock])
    case list(id: Int, ordered: Bool, items: [[MarkdownBlock]])
    case table(id: Int, header: [String], rows: [[String]])
    case rule(id: Int)

    public var id: Int {
        switch self {
        case .paragraph(let id, _), .heading(let id, _, _), .code(let id, _, _), .quote(let id, _),
            .list(let id, _, _), .table(let id, _, _), .rule(let id):
            id
        }
    }
}

public enum MarkdownParser {
    public static func blocks(_ text: String) -> [MarkdownBlock] {
        let document = Document(parsing: text, options: [.parseBlockDirectives])
        var counter = 0
        return blocks(of: document.children, counter: &counter)
    }

    private static func blocks(of children: MarkupChildren, counter: inout Int) -> [MarkdownBlock] {
        var result: [MarkdownBlock] = []
        for child in children {
            counter += 1
            let id = counter
            switch child {
            case let paragraph as Paragraph:
                result.append(.paragraph(id: id, inline: inline(paragraph)))
            case let heading as Heading:
                result.append(.heading(id: id, level: heading.level, inline: inline(heading)))
            case let code as CodeBlock:
                var body = code.code
                if body.hasSuffix("\n") { body.removeLast() }
                result.append(.code(id: id, language: code.language, text: body))
            case let html as HTMLBlock:
                result.append(.code(id: id, language: "html", text: html.rawHTML))
            case let quote as BlockQuote:
                result.append(.quote(id: id, blocks: blocks(of: quote.children, counter: &counter)))
            case let list as UnorderedList:
                result.append(.list(id: id, ordered: false, items: items(of: list.children, counter: &counter)))
            case let list as OrderedList:
                result.append(.list(id: id, ordered: true, items: items(of: list.children, counter: &counter)))
            case let table as Table:
                let header: [String] = table.head.cells.map { inline($0) }
                let rows: [[String]] = table.body.rows.map { row in row.cells.map { inline($0) } }
                result.append(.table(id: id, header: header, rows: rows))
            case is ThematicBreak:
                result.append(.rule(id: id))
            default:
                let text = child.format()
                if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    result.append(.paragraph(id: id, inline: text))
                }
            }
        }
        return result
    }

    private static func items(of children: MarkupChildren, counter: inout Int) -> [[MarkdownBlock]] {
        children.compactMap { item in
            guard let item = item as? ListItem else { return nil }
            var blocks = blocks(of: item.children, counter: &counter)
            if let checked = item.checkbox, case .paragraph(let id, let inline) = blocks.first {
                blocks[0] = .paragraph(id: id, inline: (checked == .checked ? "☑ " : "☐ ") + inline)
            }
            return blocks
        }
    }

    /// The inline Markdown of a container, with soft line breaks joined.
    private static func inline(_ markup: Markup) -> String {
        markup.children.map { child -> String in
            switch child {
            case is SoftBreak: return " "
            case is LineBreak: return "\n"
            case let image as Image: return image.plainText.isEmpty ? (image.source ?? "image") : image.plainText
            default: return child.format()
            }
        }.joined()
    }
}
