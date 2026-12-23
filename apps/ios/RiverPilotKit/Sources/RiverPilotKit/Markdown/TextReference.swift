import Foundation

/// Something a message's text points at that the app can open: a file on the
/// thread's computer, another thread, a plan, a brief, a pull request, or a
/// web page.
public enum TextReference: Hashable, Sendable {
    case file(path: String, line: Int?)
    case thread(String)
    case plan(String)
    case brief(String)
    case pullRequest(url: String, number: Int)
    case web(URL)

    /// The scheme of the link a reference is carried in, inside the app only.
    public static let scheme = "river-pilot-ref"

    /// What a link's target, or a word of text, points at. A bare file path
    /// counts only where `bareFile` says the text is known to be code or a link.
    public init?(target: String, bareFile: Bool) {
        let target = target.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !target.isEmpty, !target.contains(where: \.isWhitespace) else { return nil }
        for (prefix, make) in Self.schemes where target.hasPrefix(prefix) {
            let id = String(target.dropFirst(prefix.count))
            guard !id.isEmpty, id.allSatisfy({ $0.isLetter || $0.isNumber || $0 == "-" || $0 == "_" || $0 == "." }) else { return nil }
            self = make(id)
            return
        }
        if target.hasPrefix("https://") || target.hasPrefix("http://") {
            guard let url = URL(string: target), url.host?.isEmpty == false else { return nil }
            if let number = Self.pullRequestNumber(url) {
                self = .pullRequest(url: target, number: number)
            } else {
                self = .web(url)
            }
            return
        }
        guard bareFile, let file = Self.file(target) else { return nil }
        self = .file(path: file.path, line: file.line)
    }

    /// A reference from the link that carries it, or from an ordinary link's own address.
    public init?(url: URL) {
        guard url.scheme == Self.scheme else {
            // A web address is kept as written: decoding it would turn `%20`
            // into a space and `%26` into a new query item. Only a path is decoded.
            let web = url.scheme == "https" || url.scheme == "http"
            self.init(target: web ? url.absoluteString : url.absoluteString.removingPercentEncoding ?? url.absoluteString, bareFile: true)
            return
        }
        let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems ?? []
        func value(_ name: String) -> String? { items.first { $0.name == name }?.value }
        switch url.host {
        case "file":
            guard let path = value("path") else { return nil }
            self = .file(path: path, line: value("line").flatMap(Int.init))
        case "thread": guard let id = value("id") else { return nil }; self = .thread(id)
        case "plan": guard let id = value("id") else { return nil }; self = .plan(id)
        case "brief": guard let id = value("id") else { return nil }; self = .brief(id)
        default: return nil
        }
    }

    /// The link that carries the reference in shown text. A web page and a pull request keep their own address.
    public var url: URL? {
        var parts = URLComponents()
        parts.scheme = Self.scheme
        switch self {
        case .web(let url): return url
        case .pullRequest(let url, _): return URL(string: url)
        case .file(let path, let line):
            parts.host = "file"
            parts.queryItems = [URLQueryItem(name: "path", value: path)] + (line.map { [URLQueryItem(name: "line", value: String($0))] } ?? [])
        case .thread(let id):
            parts.host = "thread"
            parts.queryItems = [URLQueryItem(name: "id", value: id)]
        case .plan(let id):
            parts.host = "plan"
            parts.queryItems = [URLQueryItem(name: "id", value: id)]
        case .brief(let id):
            parts.host = "brief"
            parts.queryItems = [URLQueryItem(name: "id", value: id)]
        }
        return parts.url
    }

    /// The references written bare in plain text: web addresses, `thread:`,
    /// `plan:` and `brief:` names, and file paths with a folder and a known
    /// ending. Punctuation around a word is not part of it.
    public static func scan(_ text: String) -> [(range: Range<String.Index>, reference: TextReference)] {
        guard text.contains(where: { $0 == ":" || $0 == "/" }) else { return [] }
        var found: [(Range<String.Index>, TextReference)] = []
        var index = text.startIndex
        while index < text.endIndex {
            guard !text[index].isWhitespace else {
                index = text.index(after: index)
                continue
            }
            var end = index
            while end < text.endIndex, !text[end].isWhitespace { end = text.index(after: end) }
            var start = index
            var stop = end
            while start < stop, Self.opening.contains(text[start]) { start = text.index(after: start) }
            while stop > start, Self.closing.contains(text[text.index(before: stop)]) { stop = text.index(before: stop) }
            if start < stop {
                let word = String(text[start..<stop])
                if let reference = TextReference(target: word, bareFile: word.contains("/")) { found.append((start..<stop, reference)) }
            }
            index = end
        }
        return found
    }

    /// Plain `text` with the https pages it names as links, and nothing else:
    /// an error also names files and addresses that only its computer can open.
    /// Where `text` is `cut`, an address that runs to its end may be another
    /// page's, and stays text.
    public static func linkingPages(in text: String, cut: Bool = false) -> AttributedString {
        var linked = AttributedString()
        var rest = text.startIndex
        for (range, reference) in scan(text) {
            guard let url = reference.url, url.scheme == "https" else { continue }
            if cut, !text[range.upperBound...].contains(where: \.isWhitespace) { continue }
            linked += AttributedString(text[rest..<range.lowerBound])
            var page = AttributedString(text[range])
            page.link = url
            linked += page
            rest = range.upperBound
        }
        return linked + AttributedString(text[rest...])
    }

    /// A file path, with the line it names as `path:12`, `path:12:3` or `path#L12`.
    public static func file(_ raw: String) -> (path: String, line: Int?)? {
        guard !raw.isEmpty, !raw.contains("://"), !raw.hasPrefix("mailto:"), !raw.contains(where: \.isWhitespace) else { return nil }
        var path = raw
        var line: Int?
        if let mark = raw.range(of: "#L") {
            let digits = raw[mark.upperBound...].prefix(while: \.isNumber)
            guard let number = Int(digits) else { return nil }
            line = number
            path = String(raw[..<mark.lowerBound])
        } else if let colon = raw.firstIndex(of: ":") {
            let digits = raw[raw.index(after: colon)...].prefix(while: \.isNumber)
            guard let number = Int(digits) else { return nil }
            line = number
            path = String(raw[..<colon])
        }
        guard !path.isEmpty, !path.hasSuffix("/") else { return nil }
        let name = path.split(separator: "/").last.map(String.init) ?? path
        let slash = path.contains("/")
        if slash, Self.names.contains(name) { return (path, line) }
        guard let dot = name.lastIndex(of: "."), dot != name.startIndex else { return nil }
        let ending = name[name.index(after: dot)...].lowercased()
        guard Self.endings.contains(ending) else { return nil }
        // A lone `a.b` is as likely a method call or a version as a file.
        guard slash || line != nil || Self.sure.contains(ending) else { return nil }
        return (path, line)
    }

    private static func pullRequestNumber(_ url: URL) -> Int? {
        guard url.host == "github.com" else { return nil }
        let parts = url.path.split(separator: "/")
        guard parts.count >= 4, parts[2] == "pull" else { return nil }
        return Int(parts[3])
    }

    private static let schemes: [(String, @Sendable (String) -> TextReference)] = [
        ("thread:", { .thread($0) }), ("plan:", { .plan($0) }), ("brief:", { .brief($0) }),
    ]
    private static let opening: Set<Character> = ["(", "[", "<", "\"", "'", "`", "*", "_"]
    private static let closing: Set<Character> = [")", "]", ">", "\"", "'", "`", ".", ",", ";", ":", "!", "?", "*", "_"]
    private static let names: Set<String> = ["Makefile", "Dockerfile", "BUILD", "WORKSPACE", "Gemfile", "Fastfile", "Justfile", "LICENSE"]
    private static let endings: Set<String> = [
        "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "swift", "kt", "kts", "java", "c", "cc", "cpp", "cxx", "h", "hh", "hpp",
        "cs", "rb", "php", "sh", "bash", "zsh", "html", "htm", "css", "scss", "vue", "svelte", "dart", "lua", "zig", "scala", "m", "mm",
        "json", "jsonl", "yaml", "yml", "toml", "xml", "plist", "ini", "cfg", "conf", "sql", "proto", "graphql", "tf", "lock", "md", "mdx",
        "txt", "log", "csv", "tsv", "bazel", "bzl", "gradle", "pbxproj", "xcconfig", "entitlements", "png", "jpg", "jpeg", "gif", "svg",
        "pdf",
    ]
    private static let sure: Set<String> = [
        "rs", "ts", "tsx", "jsx", "py", "swift", "kt", "java", "cpp", "hpp", "rb", "json", "yaml", "yml", "toml", "md", "sql", "proto",
    ]
}
